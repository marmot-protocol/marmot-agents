//! A core that ends though nobody asked it to says why, in one line, and ends with a failure
//! (D-228). These run the program itself, as its service does, and read all that it logs. Every
//! mistake in a settings file that it tells apart is in `config.rs`.

mod common;

use common::{acp_agent, relay, within};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

/// An ACP agent, in Python, that answers its greeting and then does what `then` says.
fn greeted_then(then: &str) -> String {
    format!(
        "#!/usr/bin/env python3\n\
         import json, os, signal, sys\n\
         def say(message):\n    print(json.dumps({{'jsonrpc': '2.0', **message}}), flush=True)\n\
         asked = json.loads(sys.stdin.readline())\n\
         say({{'id': asked['id'], 'result': {{'protocolVersion': 1, 'agentCapabilities': {{}}}}}})\n\
         {then}\n"
    )
}

/// `marmot-agent run` on `settings`, in a process group of its own, as a service has one.
fn run(settings: &Path) -> tokio::process::Child {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("run")
        .arg(settings)
        .process_group(0)
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn ended(core: tokio::process::Child) -> Output {
    let ended = tokio::time::timeout(Duration::from_secs(60), core.wait_with_output()).await;
    ended.expect("the core ends").unwrap()
}

/// What the core logged, line by line.
fn said(ended: &Output) -> Vec<&str> {
    std::str::from_utf8(&ended.stderr)
        .unwrap()
        .lines()
        .collect()
}

// A mistake in the settings, and an account home that cannot be opened though no other core runs
// on it.
#[tokio::test]
async fn a_core_with_wrong_settings_or_no_home_says_why_once_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), "").unwrap();
    let home = dir.path().join("file/home");
    let owner = "ab".repeat(32);
    let good = format!("home = {home:?}\nrelays = []\nowner = \"{owner}\"\n[connector]\n");
    let settings = dir.path().join("settings.toml");
    for (text, expected) in [
        (
            good.replace("relays", "relay"),
            "marmot-agent: the settings file is not valid: line 2 has a key the core does not know",
        ),
        (
            good,
            "marmot-agent: the account home could not be opened (not a directory)",
        ),
    ] {
        std::fs::write(&settings, text).unwrap();
        let ended = ended(run(&settings)).await;
        assert_eq!(said(&ended), [expected]);
        assert_eq!(ended.status.code(), Some(1), "{expected}");
    }
}

// Every harness that the core starts itself is named when its program is not there.
#[tokio::test(flavor = "multi_thread")]
async fn a_core_whose_harness_is_not_there_says_why_once_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay().await;
    let missing = dir.path().join("missing").display().to_string();
    let url = relay.url().await.to_string();
    let (settings, _) = acp_agent(dir.path(), &url, std::slice::from_ref(&missing));
    let acp = std::fs::read_to_string(&settings).unwrap();
    let top = acp.split("[acp]").next().unwrap();
    let other = |section| format!("{top}[{section}]\nprogram = {missing:?}\ncwd = \"/\"\n");
    for (text, harness) in [
        (acp.clone(), "the ACP agent"),
        (other("codex"), "Codex"),
        (other("pi"), "Pi"),
    ] {
        std::fs::write(&settings, text).unwrap();
        let ended = ended(run(&settings)).await;
        let why = "could not be started: its program was not found";
        assert_eq!(said(&ended), [format!("marmot-agent: {harness} {why}")]);
        assert_eq!(ended.status.code(), Some(1), "{harness}");
    }
}

// A harness that ends while it starts, and one that ends by itself later, by an exit code or by a
// signal. Each kind of message this version does not know is said once, by its name.
#[tokio::test(flavor = "multi_thread")]
async fn a_core_whose_harness_ends_says_why_once_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay().await;
    let harness = dir.path().join("harness");
    let command = [harness.display().to_string()];
    let (settings, _) = acp_agent(dir.path(), &relay.url().await.to_string(), &command);

    let unheard = "for kind in ['stand_in/new', 'stand_in/new', 'what alice wrote']:\n    \
                   say({'method': kind, 'params': {}})\n";
    let cases = [
        (
            "#!/bin/sh\nexit 4\n".to_string(),
            vec![
                "the ACP agent could not be started: it ended before it answered (exit status: 4)",
            ],
        ),
        (
            greeted_then(&format!("{unheard}sys.exit(3)")),
            vec![
                "the harness sent a kind of message this version does not know: stand_in/new",
                "the harness sent a kind of message this version does not know, which is not named here",
                "the harness ended (exit status: 3), so the core stopped",
            ],
        ),
        (
            greeted_then("os.kill(os.getpid(), signal.SIGKILL)"),
            vec!["the harness ended (signal: 9 (SIGKILL)), so the core stopped"],
        ),
    ];
    for (program, expected) in cases {
        std::fs::write(&harness, program).unwrap();
        std::fs::set_permissions(&harness, PermissionsExt::from_mode(0o755)).unwrap();
        let ended = ended(run(&settings)).await;
        let expected: Vec<String> = (expected.iter())
            .map(|line| format!("marmot-agent: {line}"))
            .collect();
        assert_eq!(said(&ended), expected);
        assert_eq!(ended.status.code(), Some(1), "{expected:?}");
    }
}

// systemd signals every program of a service at once, and a terminal every program in it. The
// harness is gone as soon as the core hears of the stop, or sooner: that is no failure.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_that_ends_the_harness_too_is_no_failure() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay().await;
    let harness = dir.path().join("harness.py");
    let running = dir.path().join("running");
    let then = format!(
        "open({:?}, 'w')\nsys.stdin.read()",
        running.display().to_string()
    );
    std::fs::write(&harness, greeted_then(&then)).unwrap();
    let command = ["python3".into(), harness.display().to_string()];
    let (settings, _) = acp_agent(dir.path(), &relay.url().await.to_string(), &command);

    let core = run(&settings);
    within(60, || running.exists().then_some(())).await;
    let group = format!("-{}", core.id().unwrap());
    let asked = std::process::Command::new("kill")
        .args(["-TERM", "--", &group])
        .status()
        .unwrap();
    assert!(asked.success());
    let ended = ended(core).await;
    assert_eq!(said(&ended), Vec::<&str>::new());
    assert!(ended.status.success(), "{}", ended.status);
}
