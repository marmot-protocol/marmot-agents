//! Taking over a legacy `wn-agent` connector install (D-089). A synthetic legacy home (created
//! directly via `MarmotAppRuntime` with `wn-agent`'s welcomer allow-list and installer files,
//! since MDK #4329 removed `wn-agent`) joins a person's chat there. The import backs the home up
//! and writes the settings, and the core then runs on the home in place: the same identity, in
//! the same chat, without being invited again.

mod common;
mod old_connector;
mod person;

use common::driver::echo;
use common::{eventually, within};
use marmot_account::AccountHome;
use marmot_agent::PubKey;
use marmot_agent::config::Config;
use marmot_agent::import::{self, Connector, Options};
use marmot_agent::marmot::{self, Marmot};
use marmot_agent::rights::Who;
use marmot_agent::run::{Core, Store};
use old_connector::{Noted, follow, invited, places, write_allowlist};
use person::{Invited, as_the_person, chat_messages, release, service, stand_in, systemd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// What the Codex installer writes around the home besides what `wn-agent` keeps in it: the
/// harness's settings, and the two systemd user units.
fn installed_codex(root: &Path, home: &Path, agent: &str, person: &str, relay: &str) {
    let h = home.display();
    std::fs::write(
        home.join("dev/wn-codex.env"),
        format!(
            "MARMOT_HOME={h}\nMARMOT_AGENT_SOCKET={h}/dev/wn-agent.sock\n\
             WN_CODEX_ACCOUNT_ID_HEX={agent}\nWN_CODEX_ALLOWED_SENDERS_HEX={person}\n\
             WN_CODEX_BIN=codex\nMARMOT_HARNESS_EXECUTION_PROFILE=inherit\n\
             WN_CODEX_TIMEOUT_SECS=3600\n"
        ),
    )
    .unwrap();
    let units = root.join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(
        units.join("wn-agent-codex.service"),
        format!(
            "[Unit]\nDescription=Marmot wn-agent connector\n\n[Service]\n\
             ExecStart=\"/x/bin/wn-agent\" \"--home\" \"{h}\" \"--socket\" \"{h}/dev/wn-agent.sock\" \
             \"--relay\" \"{relay}\" \"--allow-loopback-relays\"\nRestart=always\n\n\
             [Install]\nWantedBy=default.target\n"
        ),
    )
    .unwrap();
    std::fs::write(
        units.join("wn-codex.service"),
        format!(
            "[Unit]\nRequires=wn-agent-codex.service\n\n[Service]\n\
             Environment=\"MARMOT_HOME={h}\"\n\
             Environment=\"WN_CODEX_ALLOWED_SENDERS_HEX={person}\"\n\
             Environment=\"WN_CODEX_TIMEOUT_SECS=3600\"\n\
             ExecStart=\"/x/bin/wn-codex\"\n"
        ),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_codex_install_keeps_its_identity_and_its_chat() {
    imported(false).await;
}

// As above, and then the person writes in the chat again, and the agent answers. Up to MDK
// 0.19.0, MDK delivered nothing sent to that chat once the core had started on the home (7 runs
// of 7, waiting up to 300 s), for MDK #3602. On MDK's fix (#3608), in the revision the core uses
// since 2026-11-22, it passed 15 runs of 15.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_codex_install_answers_in_its_chat() {
    imported(true).await;
}

/// Imports a Codex install of the old connector and runs the core on its home. With `answers`,
/// the person writes in the chat after the move, and the agent answers.
async fn imported(answers: bool) {
    let Invited {
        root,
        home: old,
        url,
        person_runtime,
        person,
        agent,
        group,
        group_hex,
        relay: _relay,
    } = invited(".marmot-agents/codex").await;
    installed_codex(root.path(), &old, &agent, &person, &url);

    // The plan reads the install and changes nothing.
    let work = root.path().join("work");
    let options = Options {
        home: old.clone(),
        harness: None,
        owner: None,
        cwd: Some(work.to_string_lossy().into_owned()),
        settings: None,
        leave_running: Vec::new(),
        places: places(root.path()),
        now: std::time::SystemTime::now(),
    };
    let plan = import::plan(&options, &mut Noted::default()).unwrap();
    assert_eq!(plan.connector, Connector::Codex);
    assert_eq!(plan.owner.as_str(), person, "the one person allowed");
    assert_eq!(plan.prompt, Who::Owner, "the owner was the only sender");
    assert!(plan.invite.is_empty());
    assert!(!plan.backup.exists() && !plan.settings.exists());
    let mut printed = Vec::new();
    plan.print(&mut printed).unwrap();
    let printed = String::from_utf8(printed).unwrap();
    assert!(
        !printed.contains(&person) && !printed.contains(&url),
        "keys and relays are counted, not shown"
    );
    assert!(printed.contains("time limits"), "what did not map is said");

    // Carried out: the services stopped, harness first, the home backed up, the settings written.
    let mut services = Noted::default();
    let mut said = Vec::new();
    import::carry_out(&options, &plan, &mut services, &mut said).unwrap();
    assert_eq!(services.0, ["wn-codex.service", "wn-agent-codex.service"]);
    let units = root.path().join(".config/systemd/user");
    assert!(units.join("wn-agent-codex.service").exists(), "kept");
    // The backup was checked against the home before the settings were written beside it.
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("checked against the home"), "{said}");
    assert!(!plan.backup.join("marmot-agent.toml").exists());
    let accounts = AccountHome::open(&plan.backup).accounts().unwrap();
    assert_eq!(accounts[0].account_id_hex, agent);
    let mode = std::fs::metadata(&plan.backup)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let mode = std::fs::metadata(&plan.settings)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let mut config = Config::read(&plan.settings).unwrap();
    assert_eq!(config.home, old, "the home, in place");
    assert_eq!(config.relays, std::slice::from_ref(&url), "the old relays");
    assert!(config.allow_loopback_relays);
    assert_eq!(config.owner.as_str(), person);
    let codex = config.codex.as_ref().expect("a Codex section");
    assert_eq!(codex.cwd, work.to_string_lossy());
    assert_eq!(codex.program, "codex");
    assert!(
        config.file_folders().is_empty(),
        "the old connector sent no files"
    );
    // A second import of the same home is refused: its settings are there.
    assert!(import::plan(&options, &mut Noted::default()).is_err());

    // The core runs on the home in place, as the same identity, already in the chat. White
    // Noise's own relays are out of reach in a test.
    config.white_noise = false;
    let (home, app, runtime) = marmot::open(&config).unwrap();
    let account = marmot::identity(&home).unwrap();
    assert_eq!(account.account_id_hex, agent, "the same identity");
    let live = marmot::subscribe(&runtime);
    let since = live.since;
    runtime.start().await.unwrap();
    let marmot = Marmot {
        runtime: runtime.clone(),
        app,
        label: account.label,
        agent: PubKey(account.account_id_hex),
        faults: Default::default(),
    };
    assert!(
        marmot
            .groups()
            .unwrap()
            .iter()
            .any(|g| g.as_str() == group_hex),
        "still in the chat"
    );
    let prompts = Arc::new(AtomicUsize::new(0));
    let core = Core::new(
        marmot,
        echo(prompts.clone()),
        &config,
        Store::new(&config.home),
    )
    .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(core.run(live, async {
        let _ = stopped.await;
        tokio::time::Instant::now()
    }));

    // On its first start the core reads nothing already stored as a prompt: it marks where
    // each chat stands. Once it has, nobody invites it again: the person writes in the same
    // chat, and the agent answers.
    let state = config.home.join("marmot-agent-state.json");
    eventually(|| {
        let kept = std::fs::read_to_string(&state).ok()?;
        kept.contains(&group_hex).then_some(())
    })
    .await;
    if answers {
        // MDK gives the time a message arrived in whole seconds: one that arrived in the second
        // the core subscribed in is history.
        within(5, || (marmot::now() > since).then_some(())).await;
        person_runtime
            .send_message(&person, &group, b"after the move".to_vec())
            .await
            .unwrap();
        // MDK can take some seconds to settle a chat after a program first opens it.
        within(90, || {
            let said = chat_messages(&person_runtime, &person, &group_hex);
            said.iter()
                .any(|m| m.sender == agent && m.plaintext == "echo: after the move")
                .then_some(())
        })
        .await;
    } else {
        // MDK can take some seconds to settle a chat after a program first opens it, and
        // announces what it fetched then: history announced late would be read by now.
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    let said = chat_messages(&person_runtime, &person, &group_hex);
    assert!(
        !said.iter().any(|m| m.plaintext == "echo: before the move"),
        "what the old connector read is not a prompt"
    );
    assert_eq!(prompts.load(Ordering::SeqCst), usize::from(answers));

    let _ = stop.send(());
    task.await.unwrap().unwrap();
    runtime.shutdown().await;
    person_runtime.shutdown().await;
}

/// An option where a value belongs is refused before anything is read or changed: once,
/// `--settings --dry-run` wrote the settings to a file called `--dry-run` and carried the import
/// out.
#[test]
fn an_option_given_as_a_value_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    std::fs::create_dir_all(&home).unwrap();
    let owner = AccountHome::open(root.path().join("person"))
        .create_account("person")
        .unwrap()
        .account_id_hex;
    AccountHome::open(&home)
        .create_account("codex-harness-agent")
        .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .args(["import", &home.to_string_lossy(), "--owner", &owner])
        .args(["--settings", "--dry-run"])
        .env("HOME", root.path())
        .env_remove("XDG_CONFIG_HOME")
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("`--settings` needs a value"), "{said}");
    let left: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let mut left = left;
    left.sort();
    assert_eq!(left, ["codex", "person"], "no backup and no settings");
}

/// A person's own folder with a Codex install of the old connector in it, which never ran, for
/// running the program on as that person does. What it calls to stop services are stand-ins
/// ([`stand_in`](Self::stand_in)) that come first on its `PATH`.
struct OldInstall {
    root: tempfile::TempDir,
    home: PathBuf,
    agent: String,
    person: String,
}

impl OldInstall {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let account = |home: &Path, label: &str| {
            std::fs::create_dir_all(home).unwrap();
            let made = AccountHome::open(home).create_account(label).unwrap();
            made.account_id_hex
        };
        let home = root.path().join(".marmot-agents/codex");
        let agent = account(&home, "codex-harness-agent");
        let person = account(&root.path().join("person"), "person");
        write_allowlist(&home, &agent, &person);
        Self {
            root,
            home,
            agent,
            person,
        }
    }

    /// An install with the two systemd services the installer sets up. There is no systemd to ask
    /// how they ran; `systemctl` finds each stopped, and notes in `$HOME/calls` how it is called.
    fn with_systemd() -> Self {
        let old = Self::new();
        installed_codex(
            old.root.path(),
            &old.home,
            &old.agent,
            &old.person,
            "wss://a",
        );
        old.stand_in("busctl", "exit 1");
        systemd(old.root.path());
        old
    }

    /// An install on a Mac, whose `wn-agent` LaunchAgent launchd still has loaded while the shell
    /// command `loaded` succeeds. When it was asked to unload it is in `$HOME/unloading`, in
    /// seconds.
    fn on_a_mac(loaded: &str) -> Self {
        let old = Self::new();
        installed_codex(
            old.root.path(),
            &old.home,
            &old.agent,
            &old.person,
            "wss://a",
        );
        std::fs::remove_dir_all(old.root.path().join(".config")).unwrap();
        let agents = old.root.path().join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        let home = old.home.display();
        std::fs::write(
            agents.join("org.marmot.wn-agent.codex.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\
                 <key>Label</key>\n<string>org.marmot.wn-agent.codex</string>\n\
                 <key>ProgramArguments</key>\n<array>\n<string>/x/bin/wn-agent</string>\n\
                 <string>--home</string>\n<string>{home}</string>\n\
                 <string>--relay</string>\n<string>wss://a</string>\n</array>\n\
                 <key>KeepAlive</key>\n<true/>\n</dict>\n</plist>\n"
            ),
        )
        .unwrap();
        old.stand_in(
            "launchctl",
            &format!(
                "case \"$1\" in\n\
                 bootout) date +%s >\"$HOME/unloading\" ;;\n\
                 print) {loaded} ;;\n\
                 esac"
            ),
        );
        old
    }

    /// Puts a shell script in the place of `program`.
    fn stand_in(&self, program: &str, body: &str) {
        stand_in(self.root.path(), program, body);
    }

    /// What `systemctl` was called with, a line for each call.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.root.path().join("calls")).unwrap_or_default()
    }

    /// Runs `marmot-agent import` on `home`, as the person.
    fn import(&self, home: &Path, args: &[&str]) -> Output {
        as_the_person(self.root.path(), env!("CARGO_BIN_EXE_marmot-agent"))
            .arg("import")
            .arg(home)
            .args(args)
            .output()
            .unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// `launchctl bootout` returns before launchd is done with the service, so the import gives it
/// time: once, it looked a single time and stopped there, with the old agent off (#486).
#[test]
fn a_service_launchd_takes_seconds_to_unload_is_waited_for() {
    let old = OldInstall::on_a_mac("[ $(($(date +%s) - $(cat \"$HOME/unloading\"))) -lt 3 ]");
    let out = old.import(&old.home, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(old.home.join("marmot-agent.toml").is_file());
}

/// One launchd never lets go of stops the import within the limit, before anything is copied, and
/// it says how to start the service again.
#[test]
fn a_service_launchd_never_unloads_stops_the_import_in_time() {
    let old = OldInstall::on_a_mac("true");
    let began = Instant::now();
    let out = old.import(&old.home, &[]);
    let took = began.elapsed().as_secs();
    assert!(!out.status.success());
    let said = stderr(&out);
    assert!(said.contains("launchd still has it loaded"), "{said}");
    assert!(
        said.contains("`launchctl enable gui/$(id -u)/org.marmot.wn-agent.codex`"),
        "{said}"
    );
    assert!((10..30).contains(&took), "it gave up after {took} seconds");
    assert!(!old.home.join("marmot-agent.toml").exists());
    let beside = std::fs::read_dir(old.home.parent().unwrap()).unwrap();
    assert_eq!(beside.count(), 1, "no backup");
}

/// Every file, folder and link under `folder` but the calls noted there, with its permissions and
/// what it holds.
fn tree(folder: &Path) -> Vec<(PathBuf, u32, Vec<u8>)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let there = std::fs::symlink_metadata(&path).unwrap();
            let holds = if there.is_dir() {
                folders.push(path.clone());
                Vec::new()
            } else if there.is_symlink() {
                let to = std::fs::read_link(&path).unwrap();
                to.into_os_string().into_encoded_bytes()
            } else {
                std::fs::read(&path).unwrap()
            };
            if path.file_name() != Some("calls".as_ref()) {
                found.push((path, there.permissions().mode(), holds));
            }
        }
    }
    found.sort();
    found
}

/// What can be known to stop the import part way stops it before it touches anything, in a dry run
/// and in a real one alike (#485). Once, the dry run passed, and the real one found out with the
/// old agent already off.
#[test]
fn an_import_that_could_not_finish_does_not_begin() {
    // Each sets its stage, and gives the home to name, the other arguments, and what must be said.
    type Stage = fn(&OldInstall) -> (PathBuf, Vec<String>, String);
    let stages: [(&str, Stage); 5] = [
        ("settings in a folder that is not there", |old| {
            let folder = old.root.path().join("not/there");
            let settings = folder.join("settings.toml").display().to_string();
            let args = vec!["--settings".into(), settings];
            (old.home.clone(), args, folder.display().to_string())
        }),
        ("the home through a link", |old| {
            let link = old.root.path().join("my-agent");
            std::os::unix::fs::symlink(&old.home, &link).unwrap();
            (link, Vec::new(), old.home.display().to_string())
        }),
        ("the home by a path with `..` in it", |old| {
            let name = old.home.file_name().unwrap();
            let around = old.home.join("..").join(name);
            (around, Vec::new(), format!("{}, not", old.home.display()))
        }),
        ("systemd out of reach, as through `su`", |old| {
            old.stand_in("systemctl", "echo \"$*\" >>\"$HOME/calls\"; exit 1");
            let said = "systemd services cannot be reached".into();
            (old.home.clone(), Vec::new(), said)
        }),
        ("a service's file that is a link", |old| {
            let units = old.root.path().join(".config/systemd/user");
            let (unit, kept) = (units.join("wn-codex.service"), units.join("kept"));
            std::fs::rename(&unit, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, &unit).unwrap();
            let said = format!("{} is a link", unit.display());
            (old.home.clone(), Vec::new(), said)
        }),
    ];
    for (name, stage) in stages {
        for dry_run in [true, false] {
            let old = OldInstall::with_systemd();
            let (home, mut args, expected) = stage(&old);
            if dry_run {
                args.push("--dry-run".into());
            }
            let before = tree(old.root.path());
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = old.import(&home, &args);
            let (said, calls) = (stderr(&out), old.calls());
            let name = format!("{name}, dry run {dry_run}: {said}");
            assert!(!out.status.success(), "{name}");
            assert!(said.contains(&expected), "{name}");
            assert!(said.contains("Nothing was changed"), "{name}");
            assert!(!calls.contains("disable"), "{name}{calls}");
            assert!(tree(old.root.path()) == before, "{name}");
        }
    }

    // With nothing in its way it goes ahead, on the same stand-ins.
    let old = OldInstall::with_systemd();
    let out = old.import(&old.home, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(old.calls().matches("disable --now").count(), 2);
    assert!(old.home.join("marmot-agent.toml").is_file());
}

/// What the import says to do next takes a person to a running service and leaves the agent the one
/// identity it had (#484). Once it named no installer, and one run after it found no settings and
/// made the agent a second identity. The import is given nothing but the home, and each step is done
/// as it stands: with the installer's data folder where it is by default, and moved.
#[test]
fn the_steps_it_prints_end_in_a_service_with_the_same_identity() {
    for moved in [None, Some("my data")] {
        let old = OldInstall::with_systemd();
        // The installer looks only whether Codex is there.
        old.stand_in("codex", "exit 1");
        let root = old.root.path();
        let data = root.join(moved.unwrap_or(".local/share"));
        let run = |program: &Path| {
            let mut command = as_the_person(root, program);
            if moved.is_some() {
                command.env("XDG_DATA_HOME", &data);
            }
            command
        };

        // The import is the release's own program, which is how it finds the installer.
        let program = release(root).join("bin/marmot-agent");
        let kept = program.with_extension("kept");
        std::fs::rename(&program, &kept).unwrap();
        let build = env!("CARGO_BIN_EXE_marmot-agent");
        if std::fs::hard_link(build, &program).is_err() {
            std::fs::copy(build, &program).unwrap();
        }
        let out = run(&program).arg("import").arg(&old.home).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        std::fs::rename(&kept, &program).unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let heard = follow(&said, || run(Path::new("sh")));

        // One agent, on the settings the import wrote, with the identity in the old home.
        let agents = data.join("marmot-agent/agents");
        let made: Vec<_> = std::fs::read_dir(&agents)
            .unwrap()
            .map(|agent| agent.unwrap().file_name())
            .collect();
        assert_eq!(made, ["codex"], "{heard}");
        let agent = agents.join("codex");
        assert!(!agent.join("home").exists(), "{heard}");
        let settings = agent.join("settings.toml");
        let config = Config::read(&settings).unwrap();
        assert_eq!(config.home, old.home);
        // Whoever goes back instead deletes them, and is told where they are by then.
        let (_, back) = said.split_once("To go back").unwrap();
        let there = format!(", which is {} after step 1,", settings.display());
        assert!(back.contains(&there), "{back}");
        let accounts = AccountHome::open(&config.home).accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].account_id_hex, old.agent);
        // It runs as the installer's service.
        assert_eq!(service(root, "codex"), agent.join("start"));
        for called in ["enable", "restart"] {
            let called = format!("--user {called} marmot-agent-codex.service\n");
            assert!(old.calls().contains(&called), "{}", old.calls());
        }
    }
}

/// The folder is written whole, as the agent's service starts elsewhere (#484).
#[test]
fn a_relative_work_folder_is_taken_from_where_the_import_runs() {
    let old = OldInstall::with_systemd();
    let out = old.import(&old.home, &["--cwd", "work"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let config = Config::read(&old.home.join("marmot-agent.toml")).unwrap();
    let work = std::env::current_dir().unwrap().join("work");
    assert_eq!(config.codex.unwrap().cwd, work.to_string_lossy());
}
