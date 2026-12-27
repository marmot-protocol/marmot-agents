//! What the tests that run our installers share: a person, their machine, and the agent they
//! invited. The machine is a folder that stands for the person's home. In it are their app, which
//! uses the test relay, an unpacked release ([`release`]) and what stands in for programs of the
//! system, such as systemd ([`systemd`]). What the person types runs as it would there
//! ([`as_the_person`]).

#![allow(dead_code)]

use cgka_traits::GroupId;
use marmot_account::AccountHome;
use marmot_app::{
    AccountSetupRequest, AppMessageQuery, AppMessageRecord, MarmotApp, MarmotAppConfig,
    MarmotAppRuntime,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;

/// A person with an app and a machine of their own.
pub struct Person {
    /// Their own folder, which everything on their machine is in. It goes away with the last thing
    /// that holds it.
    pub root: Arc<TempDir>,
    /// The test relay, which stops once this is dropped: keep it as long as the test runs.
    pub relay: nostr_relay_builder::LocalRelay,
    /// The test relay's address.
    pub url: String,
    pub runtime: MarmotAppRuntime,
    /// Their public key.
    pub key: String,
}

impl Person {
    /// A person with a new identity, in a new folder, on a relay that is theirs alone.
    pub async fn new() -> Self {
        storage_sqlite::relax_storage_for_test_process();
        let relay = crate::common::relay().await;
        let url = relay.url().await.to_string();
        // For its owner only, whatever the umask: OpenClaw keeps no temporary files below a folder that
        // others can write in.
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let (runtime, key) = app(&root.path().join("person"), &url).await;
        Self {
            root: Arc::new(root),
            relay,
            url,
            runtime,
            key,
        }
    }
}

/// An agent on the person's machine that they have invited, and their own two-person chat with it.
pub struct Invited {
    /// The person's own folder: the agent's account home and the person's own are in it.
    pub root: Arc<TempDir>,
    /// The agent's account home.
    pub home: PathBuf,
    /// The test relay's address.
    pub url: String,
    pub person_runtime: MarmotAppRuntime,
    pub person: String,
    /// The agent's key.
    pub agent: String,
    pub group: GroupId,
    pub group_hex: String,
    /// The test relay, which stops once this is dropped: keep it as long as the test runs.
    pub relay: nostr_relay_builder::LocalRelay,
}

/// Somebody's app, running, in an account home of its own with a new identity, and their key.
pub async fn app(home: &Path, relay: &str) -> (MarmotAppRuntime, String) {
    let runtime = MarmotAppRuntime::new(local_app(home, relay));
    let made = runtime.create_identity(setup(relay)).await.unwrap();
    runtime.start().await.unwrap();
    (runtime, made.account.account_id_hex)
}

/// An app on an account home, with only the test relay.
pub fn local_app(home: &Path, relay: &str) -> MarmotApp {
    marmot_agent::marmot::start_sqlite();
    MarmotApp::try_with_relays_and_account_home_and_config(
        home,
        vec![relay.to_string()],
        AccountHome::open(home),
        MarmotAppConfig::default().with_allow_loopback_relay_endpoints(true),
    )
    .unwrap()
}

pub fn setup(relay: &str) -> AccountSetupRequest {
    let endpoint = cgka_traits::TransportEndpoint(relay.to_string());
    AccountSetupRequest {
        default_relays: vec![endpoint.clone()],
        bootstrap_relays: vec![endpoint],
        publish_initial_key_package: true,
        ..AccountSetupRequest::default()
    }
}

/// The chat's text messages, as `account` has them.
pub fn chat_messages(
    runtime: &MarmotAppRuntime,
    account: &str,
    group: &str,
) -> Vec<AppMessageRecord> {
    let query = AppMessageQuery {
        group_id_hex: Some(group.to_string()),
        kinds: Some(vec![9]),
        limit: None,
    };
    runtime
        .messages_with_query(account, query)
        .unwrap_or_default()
}

/// Puts a shell script in the place of `program`, in the person's `~/bin`, which comes first on
/// their `PATH`.
pub fn stand_in(root: &Path, program: &str, body: &str) {
    script(&root.join("bin").join(program), body);
}

/// A stand-in for systemd: `systemctl` notes in `~/calls` what it is asked, and finds every service
/// inactive. Claude Code's connector is ready as soon as it is started, which its installer waits for.
pub fn systemd(root: &Path) {
    stand_in(
        root,
        "systemctl",
        "echo \"$*\" >>\"$HOME/calls\"\n\
         case \"$*\" in *restart*marmot-agent-claude-code-connector.service)\n\
         touch \"$HOME/.local/share/marmot-agent/agents/claude-code/connector.ready\" ;; esac\n\
         echo inactive",
    );
}

/// The program that the installer's service for the agent `name` runs.
pub fn service(root: &Path, name: &str) -> PathBuf {
    let units = root.join(".config/systemd/user");
    let unit = std::fs::read_to_string(units.join(format!("marmot-agent-{name}.service"))).unwrap();
    unit.lines()
        .find_map(|line| line.strip_prefix("ExecStart=\"")?.strip_suffix('"'))
        .expect("the service runs a program")
        .into()
}

/// A program that is a shell script.
pub fn script(file: &Path, body: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Unpacks a release in the person's folder, with the files `tools/release/package.sh` puts in one,
/// and gives its folder. In the place of its program is a script that runs this build's, which is
/// too big to copy for each test.
pub fn release(root: &Path) -> PathBuf {
    let release = root.join("release");
    let copied = Command::new("bash")
        .args([
            "-euc",
            ". \"$0/install/lib.sh\"; copy_support \"$0\" \"$1\"",
        ])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .arg(&release)
        .status()
        .unwrap();
    assert!(copied.success(), "the release's files are copied");
    let program = env!("CARGO_BIN_EXE_marmot-agent").replace('\'', r"'\''");
    script(
        &release.join("bin/marmot-agent"),
        &format!("exec '{program}' \"$@\""),
    );
    release
}

/// A command as the person runs it: at home in `root`, with `~/bin` first on their `PATH`, and none
/// of the settings of whoever runs the tests.
pub fn as_the_person(root: &Path, program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    let path = std::env::var("PATH").unwrap();
    command
        .env("HOME", root)
        .env("PATH", format!("{}/bin:{path}", root.display()))
        // The installers then use systemd, and so `~/bin/systemctl`, wherever the tests run.
        .env("MARMOT_AGENT_OS", "Linux");
    for name in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "HERMES_HOME",
        "OPENCLAW_HOME",
        "OPENCLAW_STATE_DIR",
    ] {
        command.env_remove(name);
    }
    command
}
