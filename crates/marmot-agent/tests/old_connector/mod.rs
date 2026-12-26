//! What the import tests share (D-089): an account home made as the old `wn-agent` connector
//! leaves one (with its identity, its accepted direct chat, and its `dev/agent-allowlist` file);
//! a person who invites it and talks to it there; the files today's installers write around the
//! home; and the service managers as the tests see them.

#![allow(dead_code)]

use cgka_traits::GroupId;
use marmot_account::AccountHome;
use marmot_agent::import::Places;
use marmot_agent::import::services::{Loaded, Service, Services};
use marmot_app::{
    AccountSetupRequest, AppError, AppMessageQuery, AppMessageRecord, MarmotApp, MarmotAppConfig,
    MarmotAppRuntime,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The service managers, as the tests see them: each service stopped and disabled is noted.
/// There is no systemd to ask, so the units' files are read.
#[derive(Default)]
pub struct Noted(pub Vec<String>);

impl Services for Noted {
    fn stop_and_disable(&mut self, service: &Service) -> Result<(), String> {
        self.0.push(service.name.clone());
        Ok(())
    }

    fn systemd_unit(&mut self, _: &str) -> Option<Result<Loaded, String>> {
        None
    }
}

/// Where the import looks outside the home, all under `root`, which stands for the person's
/// own folder.
pub fn places(root: &Path) -> Places {
    Places {
        user_home: root.to_path_buf(),
        systemd_units: root.join(".config/systemd/user"),
        launch_agents: root.join("Library/LaunchAgents"),
        hermes_home: root.join(".hermes"),
        openclaw_config: root.join(".openclaw/openclaw.json"),
    }
}

/// An app on a home, as `wn-agent` and the test client open one, with only the test relay.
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

/// Writes `wn-agent`'s welcomer allow-list file (`dev/agent-allowlist/<agent>.json`) for `person`.
pub fn write_allowlist(home: &Path, agent: &str, person: &str) {
    let dir = home.join("dev/agent-allowlist");
    std::fs::create_dir_all(&dir).unwrap();
    let body = serde_json::json!({
        "account_id_hex": agent,
        "invite_policy": "allowlist",
        "welcomer_account_ids_hex": [person],
    });
    std::fs::write(
        dir.join(format!("{agent}.json")),
        serde_json::to_string_pretty(&body).unwrap() + "\n",
    )
    .unwrap();
}

/// What the person wrote to the old connector before the move.
pub const BEFORE: &str = "before the move";

/// An install of today's connector that a person has invited and talked to, now stopped.
pub struct Invited {
    /// The person's own folder: the home, the units and the person's own home are in it.
    pub root: tempfile::TempDir,
    /// The old account home.
    pub home: PathBuf,
    /// The test relay's address.
    pub url: String,
    pub person_runtime: MarmotAppRuntime,
    pub person: String,
    /// The agent's key, which the old connector made.
    pub agent: String,
    pub group: GroupId,
    pub group_hex: String,
    /// The test relay, which stops once this is dropped: keep it as long as the test runs.
    pub relay: nostr_relay_builder::LocalRelay,
}

/// Sets up an account home in `folder` under a fresh person's folder as `wn-agent` leaves one:
/// creates the identity, publishes a key package, writes `dev/agent-allowlist` for the person,
/// accepts the person's direct-chat invite, stores what the person writes there ([`BEFORE`]), and
/// closes the runtime cleanly before returning.
pub async fn invited(folder: &str) -> Invited {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = crate::common::relay().await;
    let url = relay.url().await.to_string();
    // For its owner only, whatever the umask: OpenClaw keeps no temporary files below a folder that
    // others can write in.
    let root = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let old = root.path().join(folder);
    std::fs::create_dir_all(&old).unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o700)).unwrap();

    // The person, in a home of their own.
    let person_runtime = MarmotAppRuntime::new(local_app(&root.path().join("person"), &url));
    let person = person_runtime
        .create_identity(setup(&url))
        .await
        .unwrap()
        .account
        .account_id_hex;
    person_runtime.start().await.unwrap();

    // The agent's home, opened directly via MDK and given wn-agent's welcomer allow-list.
    let agent_app = local_app(&old, &url);
    let agent_runtime = MarmotAppRuntime::new(agent_app.clone());
    let agent = agent_runtime
        .create_identity(setup(&url))
        .await
        .unwrap()
        .account
        .account_id_hex;
    agent_runtime.start().await.unwrap();
    write_allowlist(&old, &agent, &person);

    // The person starts a chat with it; the agent accepts and stores what the person writes there.
    let group = person_runtime
        .start_direct_conversation(&person, &agent)
        .await
        .unwrap();
    let group_hex = hex::encode(group.as_slice());
    let mut joined = false;
    for _ in 0..120 {
        let invited = agent_app
            .pending_group_invites(&agent)
            .unwrap_or_default()
            .iter()
            .any(|invite| invite.group_id == group);
        if invited {
            match agent_runtime.accept_group_invite(&agent, &group).await {
                Ok(_) => {
                    joined = true;
                    break;
                }
                Err(AppError::AccountWorkerBusy) => {}
                Err(err) => panic!("accepting the invite failed: {err}"),
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(joined, "the old connector joined the chat");

    let copies = || {
        chat_messages(&agent_runtime, &agent, &group_hex)
            .into_iter()
            .filter(|m| m.plaintext == BEFORE)
            .count()
    };
    let (mut sent, mut stored) = (0, 0);
    for _ in 0..20 {
        person_runtime
            .send_message(&person, &group, BEFORE.as_bytes().to_vec())
            .await
            .unwrap();
        sent += 1;
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stored = copies();
            if stored > 0 {
                break;
            }
        }
        if stored > 0 {
            break;
        }
    }
    assert!(stored > 0, "the old connector stored the person's message");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while stored != sent && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(500)).await;
        stored = copies();
    }
    assert_eq!(
        stored, sent,
        "the old connector stored every copy of the person's message it was sent"
    );
    agent_runtime.shutdown_and_close().await.unwrap();
    drop(agent_app);
    Invited {
        root,
        home: old,
        url,
        person_runtime,
        person,
        agent,
        group,
        group_hex,
        relay,
    }
}

/// One of today's terminal harnesses, as `install-terminal-harness-marmot.sh` names what it sets
/// up for it (`MARMOT_TERMINAL_HARNESS`).
#[derive(Clone, Copy, Debug)]
pub struct Terminal {
    /// The installer's harness kind: `wn-<kind>` is the harness program and its service.
    pub kind: &'static str,
    /// The prefix of the harness's own settings, such as `WN_CLAUDE`.
    pub prefix: &'static str,
    /// The home's folder under the person's own, by default.
    pub folder: &'static str,
    /// The `wn-agent` service, by default.
    pub agent_service: &'static str,
}

pub const CLAUDE: Terminal = Terminal {
    kind: "claude",
    prefix: "WN_CLAUDE",
    folder: ".marmot-agents/claude",
    agent_service: "wn-agent-claude",
};

pub const OPENCODE: Terminal = Terminal {
    kind: "opencode",
    prefix: "WN_OPENCODE",
    folder: ".marmot-agents/harnesses",
    agent_service: "wn-agent-harnesses",
};

pub const PI: Terminal = Terminal {
    kind: "pi",
    prefix: "WN_PI",
    folder: ".marmot-agents/pi",
    agent_service: "wn-agent-pi",
};

pub const GOOSE: Terminal = Terminal {
    kind: "goose",
    prefix: "WN_GOOSE",
    folder: ".marmot-agents/goose",
    agent_service: "wn-agent-goose",
};

/// What `install-terminal-harness-marmot.sh` writes around the home besides what `wn-agent` keeps
/// in it, with its defaults, as MDK has it at the revision the core uses: the harness's settings
/// in `dev/wn-<kind>.env`, and the two systemd user units, `wn-agent` with the relay, and the
/// harness with the same settings in `Environment=` lines. `bin` is the harness's program, which
/// the installer writes as the whole path it found. The `wn-agent` unit also lets relays on this
/// machine be used, which the test relay needs.
pub fn installed(
    terminal: Terminal,
    root: &Path,
    home: &Path,
    agent: &str,
    person: &str,
    relay: &str,
    bin: &Path,
) {
    let h = home.display();
    let p = terminal.prefix;
    let bin = bin.display();
    let settings = [
        format!("MARMOT_HOME={h}"),
        format!("MARMOT_AGENT_SOCKET={h}/dev/wn-agent.sock"),
        format!("{p}_ACCOUNT_ID_HEX={agent}"),
        format!("{p}_ALLOWED_SENDERS_HEX={person}"),
        format!("{p}_BIN={bin}"),
        "MARMOT_HARNESS_EXECUTION_PROFILE=inherit".into(),
        format!("{p}_TIMEOUT_SECS=3600"),
        format!("{p}_IDLE_TIMEOUT_SECS=120"),
        format!("{p}_REQUEST_TIMEOUT_SECS=30"),
        format!("{p}_MAX_REPLY_BYTES=30000"),
        format!("{p}_MAX_PENDING_PER_GROUP=4"),
    ];
    let env_file = home.join(format!("dev/wn-{}.env", terminal.kind));
    std::fs::write(&env_file, settings.join("\n") + "\n").unwrap();
    std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let units = root.join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(
        units.join(format!("{}.service", terminal.agent_service)),
        format!(
            "[Unit]\nDescription=Marmot wn-agent connector\nAfter=network-online.target\n\n\
             [Service]\n\
             ExecStart=\"{r}/.local/bin/wn-agent\" \"--home\" \"{h}\" \"--socket\" \
             \"{h}/dev/wn-agent.sock\" \"--relay\" \"{relay}\" \"--allow-loopback-relays\"\n\
             Restart=always\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
            r = root.display(),
        ),
    )
    .unwrap();
    let environment: String = settings
        .iter()
        .map(|s| format!("Environment=\"{s}\"\n"))
        .collect();
    std::fs::write(
        units.join(format!("wn-{}.service", terminal.kind)),
        format!(
            "[Unit]\nDescription=Marmot wn-{k} harness\nAfter={a}.service\nRequires={a}.service\n\n\
             [Service]\n{environment}ExecStart=\"{r}/.local/bin/wn-{k}\"\n\
             Restart=always\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
            k = terminal.kind,
            a = terminal.agent_service,
            r = root.display(),
        ),
    )
    .unwrap();
}
