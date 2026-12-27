//! Moving legacy coding connector installs over without being invited again (D-089, M4): Claude
//! Code, OpenCode, Pi and Goose, each laid out as `install-terminal-harness-marmot.sh` sets it
//! up. A synthetic legacy home (created directly via `MarmotAppRuntime` with `wn-agent`'s
//! welcomer allow-list and installer files, since MDK #4329 removed `wn-agent`) joins a person's
//! chat and stores what they write there. The import backs the home up and writes the settings.
//! Then the person does what it says is next, as it stands, which ends with the harness's own
//! installer. The core, started as the installer's service starts it, takes the home over in place:
//! the person's next message reaches the harness and is answered in the same chat, by the same
//! agent key, and nothing stored before the move is read as a prompt.
//!
//! The core runs with the harness's own driver, from the settings the import wrote, on a
//! stand-in for the harness, since each real one needs a model or an account:
//!
//! - OpenCode and Goose: the ACP driver, on `stand_in_acp.py`, an agent over ACP that answers
//!   "ok: " and the prompt;
//! - Pi: the Pi driver, on its own tests' `fake_pi.py`, which answers the same way;
//! - Claude Code: the core serves its socket, and a stand-in for the Claude Code driver
//!   (`packages/claude-code`) connects to it as that driver does, with its hello, and answers
//!   "echo: " and the prompt, as the socket tests' scripted connector does. The real driver
//!   needs Node, its packages and a signed-in Claude Code, and runs in `claude.rs`.
//!
//! Each stand-in sits where the old installer found the harness's program, which is what the
//! import carries over. There is no systemd either: `systemctl` notes what it is asked, and the
//! test starts what the service runs. For Claude Code, `node` and `npm` stand in too.

mod common;
mod old_connector;
mod person;

use common::connector::{self, Heard, Script};
use common::within;
use marmot_account::AccountHome;
use marmot_agent::config::Config;
use marmot_agent::import::{self, Connector, Options};
use marmot_agent::rights::Who;
use marmot_agent::socket::PROTOCOL;
use old_connector::{
    BEFORE, CLAUDE, GOOSE, Noted, OPENCODE, PI, Terminal, follow, installed, invited, places,
};
use person::{Invited, as_the_person, chat_messages, release, script, service, systemd};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_claude_code_install_answers_in_its_chat() {
    moved(CLAUDE, Connector::Claude).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_opencode_install_answers_in_its_chat() {
    moved(OPENCODE, Connector::OpenCode).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_pi_install_answers_in_its_chat() {
    moved(PI, Connector::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_imported_goose_install_answers_in_its_chat() {
    moved(GOOSE, Connector::Goose).await;
}

/// What the person writes after the move.
const AFTER: &str = "after the move";

/// The harness's program where the installer found it, in the person's own `~/.local/bin`: a
/// stand-in for the harness.
fn stand_in(root: &Path, connector: Connector) -> PathBuf {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let acp = tests.join("stand_in_acp.py");
    let pi = tests.join("../../marmot-agent-pi/tests/fake_pi.py");
    let quoted = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    let (name, body) = match connector {
        Connector::OpenCode => (
            "opencode",
            format!("exec python3 {} opencode \"$@\"", quoted(&acp)),
        ),
        Connector::Goose => (
            "goose",
            format!("exec python3 {} goose \"$@\"", quoted(&acp)),
        ),
        Connector::Pi => ("pi", format!("exec python3 {} \"$@\"", quoted(&pi))),
        // After the move the Claude Code driver runs Claude Code, never the core.
        Connector::Claude => ("claude", "exit 1".into()),
        other => panic!("{other:?} is not a coding connector"),
    };
    let program = root.join(".local/bin").join(name);
    // Our installer asks some for their version.
    let version = "[ \"$1\" = --version ] && exec echo 99.0.0";
    script(&program, &format!("{version}\n{body}"));
    program
}

/// What our installers need to find on the person's machine besides the harness's program: systemd,
/// and for Claude Code also Node, npm and its sign-in.
fn machine(root: &Path) {
    systemd(root);
    person::stand_in(root, "node", "echo 24");
    person::stand_in(root, "npm", "exit 0");
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    std::fs::write(root.join(".claude/.credentials.json"), "{}").unwrap();
}

/// The prompts the stand-in harness heard, in the working folder, oldest first.
fn heard(work: &Path, connector: Connector) -> Vec<String> {
    let file = match connector {
        Connector::Pi => ".fake-prompts",
        _ => ".stand-in-prompts",
    };
    let text = std::fs::read_to_string(work.join(file)).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// A stand-in for the Claude Code driver: it finds the core's socket and token in the agent's
/// home, as `node src/main.ts --home <home> --cwd <work>` does, gives the hello that driver gives,
/// and is then the socket tests' scripted connector, which answers each prompt "echo: " and its
/// text, in one turn, and adds the text to `heard`.
async fn claude_code_stand_in(home: PathBuf, work: PathBuf, heard: Heard) {
    let socket = home.join("socket/marmot-agent.sock");
    let token = within(60, || {
        let token = std::fs::read_to_string(home.join("connector.token")).ok()?;
        socket.exists().then_some(token)
    })
    .await;
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {
        "protocol": PROTOCOL,
        "connector": {"name": "marmot-agent-claude-code", "version": "0.0.0-stand-in"},
        "harness": {"name": "claude-code"},
        "token": token.trim(),
        // The Claude Code driver's own (`CAPABILITIES` in `src/connector.ts`).
        "capabilities": {
            "interrupt": true, "mid_turn": "restart", "sessions": "core", "resume": true,
            "approvals": true, "files_in": "none", "approval_commands": [],
        },
        "folder": work,
    }});
    let (welcome, stream) = connector::connect(&socket, hello).await;
    assert!(welcome.get("error").is_none(), "the core took the hello");
    connector::run(stream, Script::Echo, "claude", heard).await;
}

/// Moves an install of `terminal` over, and checks the agent answers in its chat afterwards.
async fn moved(terminal: Terminal, connector: Connector) {
    let Invited {
        root,
        home,
        url,
        person_runtime,
        person,
        agent,
        group,
        group_hex,
        relay: _relay,
    } = invited(terminal.folder).await;
    let program = stand_in(root.path(), connector);
    installed(
        terminal,
        root.path(),
        &home,
        &agent,
        &person,
        &url,
        &program,
    );

    machine(root.path());
    release(root.path());

    // The plan reads the install and changes nothing.
    let options = Options {
        home: home.clone(),
        harness: None,
        owner: None,
        cwd: None,
        settings: None,
        leave_running: Vec::new(),
        places: places(root.path()),
        now: std::time::SystemTime::now(),
    };
    let plan = import::plan(&options, &mut Noted::default()).unwrap();
    assert_eq!(plan.connector, connector);
    assert_eq!(plan.found_by, "the harness's settings in the home");
    assert_eq!(plan.agent.as_str(), agent);
    assert_eq!(plan.owner.as_str(), person, "the one person allowed");
    assert_eq!(plan.prompt, Who::Owner, "the owner was the only sender");
    assert_eq!(plan.approve, Who::Owner);
    assert!(plan.invite.is_empty());
    assert_eq!(plan.relays, std::slice::from_ref(&url), "the old relays");
    assert!(!plan.backup.exists() && !plan.settings.exists());
    let mut printed = Vec::new();
    plan.print(&mut printed).unwrap();
    let printed = String::from_utf8(printed).unwrap();
    assert!(
        printed.contains(&format!("A {} install", connector.title())),
        "{printed}"
    );
    assert!(
        !printed.contains(&person) && !printed.contains(&agent) && !printed.contains(&url),
        "keys and relays are counted, not shown"
    );
    // What did not map is said.
    assert!(printed.contains("time limits"), "{printed}");
    assert!(printed.contains("`/<path>`"), "{printed}");
    // The program the installer found is carried over where the harness's section takes one.
    let (carried, not_carried) = printed.split_once("Not carried over").unwrap();
    if connector == Connector::Claude {
        assert!(not_carried.contains("`WN_CLAUDE_BIN`"), "{printed}");
    } else {
        assert!(carried.contains("the harness's program"), "{printed}");
    }

    // Carried out: the services stopped, harness first, the home backed up, the settings written.
    let mut services = Noted::default();
    let mut said = Vec::new();
    import::carry_out(&options, &plan, &mut services, &mut said).unwrap();
    let harness_service = format!("wn-{}.service", terminal.kind);
    let agent_service = format!("{}.service", terminal.agent_service);
    assert_eq!(services.0, [harness_service.as_str(), &agent_service]);
    let units = root.path().join(".config/systemd/user");
    assert!(units.join(&harness_service).exists(), "kept");
    assert!(units.join(&agent_service).exists(), "kept");
    let said = String::from_utf8(said).unwrap();
    assert!(said.contains("checked against the home"), "{said}");
    assert!(!plan.backup.join("marmot-agent.toml").exists());
    let accounts = AccountHome::open(&plan.backup).accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].account_id_hex, agent);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&plan.backup), 0o700);
    assert_eq!(mode(&plan.settings), 0o600);
    assert_eq!(plan.settings, home.join("marmot-agent.toml"));
    // A second import of the same home is refused: its settings are there.
    assert!(import::plan(&options, &mut Noted::default()).is_err());

    // The person does what the import says is next. White Noise's own relays are out of reach in a
    // test, and are never used from one.
    let text = std::fs::read_to_string(&plan.settings).unwrap();
    let loopback = "allow_loopback_relays = true\n";
    let text = text.replacen(loopback, &format!("{loopback}white_noise = false\n"), 1);
    std::fs::write(&plan.settings, text).unwrap();
    let heard_from_it = follow(&said, || as_the_person(root.path(), "sh"));
    let name = match connector {
        Connector::Claude => "claude-code",
        _ => connector.name(),
    };
    let agent_folder = root
        .path()
        .join(".local/share/marmot-agent/agents")
        .join(name);
    assert!(
        !agent_folder.join("home").exists(),
        "no new identity: the agent keeps the one in its old home: {heard_from_it}"
    );
    let work = root.path().join("marmot-agent").join(name);
    let config = Config::read(&agent_folder.join("settings.toml")).unwrap();
    assert_eq!(config.home, home, "the home, in place");
    assert!(!config.white_noise);
    assert_eq!(config.relays, std::slice::from_ref(&url));
    assert!(config.allow_loopback_relays);
    assert_eq!(config.owner.as_str(), person);
    assert!(
        config.file_folders().is_empty(),
        "the old connector sent no files"
    );
    assert!(config.codex.is_none());
    let program = program.to_string_lossy().into_owned();
    let cwd = work.to_string_lossy().into_owned();
    match connector {
        Connector::OpenCode | Connector::Goose => {
            let acp = config.acp.as_ref().expect("an [acp] section");
            assert_eq!(acp.name, connector.name());
            assert_eq!(acp.command, [program.clone(), "acp".into()]);
            assert_eq!(acp.cwd, cwd);
            assert!(config.pi.is_none() && config.connector.is_none());
        }
        Connector::Pi => {
            let pi = config.pi.as_ref().expect("a [pi] section");
            assert_eq!(pi.program, program);
            assert!(pi.args.is_empty());
            assert_eq!(pi.cwd, cwd);
            assert!(config.acp.is_none() && config.connector.is_none());
        }
        _ => {
            assert!(config.connector.is_some(), "a [connector] section");
            assert!(config.acp.is_none() && config.pi.is_none());
        }
    }
    // The core, as the installer's service starts it.
    let mut core = tokio::process::Command::new(service(root.path(), name))
        .env("HOME", root.path())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let claude_heard = Heard::default();
    let driver = (connector == Connector::Claude).then(|| {
        tokio::spawn(claude_code_stand_in(
            home.clone(),
            work.clone(),
            claude_heard.clone(),
        ))
    });
    let heard_now = || match connector {
        Connector::Claude => claude_heard.lock().unwrap().clone(),
        _ => heard(&work, connector),
    };

    // On its first start the core reads nothing already stored as a prompt: it marks where each
    // chat stands. Once it has, nobody invites it again: the person writes in the same chat, and
    // the agent answers, from the same key.
    let state = home.join("marmot-agent-state.json");
    within(60, || {
        let kept = std::fs::read_to_string(&state).ok()?;
        kept.contains(&group_hex).then_some(())
    })
    .await;
    // MDK gives the time a message arrived in whole seconds: one that arrived in the second the
    // core subscribed in is history.
    tokio::time::sleep(Duration::from_secs(2)).await;
    person_runtime
        .send_message(&person, &group, AFTER.as_bytes().to_vec())
        .await
        .unwrap();
    // The stand-ins for the harnesses answer "ok: ", the scripted connector "echo: ".
    let answer = match connector {
        Connector::Claude => format!("echo: {AFTER}"),
        _ => format!("ok: {AFTER}"),
    };
    // MDK can take some seconds to settle a chat after a program first opens it.
    let mut answered = false;
    for _ in 0..900 {
        let said = chat_messages(&person_runtime, &person, &group_hex);
        answered = said
            .iter()
            .any(|m| m.sender == agent && m.plaintext == answer);
        if answered {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        answered,
        "no answer within 90 seconds; the harness heard {} prompts, the core {}, and the \
         person has {} messages from the agent",
        heard_now().len(),
        match core.try_wait() {
            Ok(Some(status)) => format!("ended: {status}"),
            _ => "runs".into(),
        },
        chat_messages(&person_runtime, &person, &group_hex)
            .iter()
            .filter(|m| m.sender == agent)
            .count(),
    );
    // History announced late would be read by now.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        heard_now(),
        [AFTER],
        "the harness heard the one message after the move, and nothing from before"
    );
    let said = chat_messages(&person_runtime, &person, &group_hex);
    assert!(
        said.iter()
            .filter(|m| m.sender != person)
            .all(|m| m.sender == agent && !m.plaintext.contains(BEFORE)),
        "only the agent answers, and never to what the old connector read"
    );

    // Stopped as systemd stops it.
    let pid = core.id().unwrap().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = within(30, || core.try_wait().ok().flatten()).await;
    assert!(status.success(), "the core stops cleanly: {status}");
    if let Some(driver) = driver {
        // The core closed the socket as it stopped, which ends the stand-in.
        tokio::time::timeout(Duration::from_secs(10), driver)
            .await
            .expect("the stand-in driver ends with the core")
            .unwrap();
    }
    person_runtime.shutdown().await;
}
