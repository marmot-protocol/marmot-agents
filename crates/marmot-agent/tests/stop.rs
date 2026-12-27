//! The core program stops when its service manager stops it, even while its harness is still
//! starting: a stop during start-up is not left waiting for the harness to answer. It also stops
//! in time while its relay is silent, and sends what is left when it is started again. A core
//! stopped after a message arrives hears the chat again when it is started on the same home;
//! stopped just after one, or just after one, does too, since MDK's fix for its #3602. What arrives
//! while a start ends before its core runs is answered by a later start. An agent that has no core
//! when it is stopped says "Stopped" all the same.

mod common;

use common::connector::send;
use common::driver::plain;
use common::{relay, within};
use marmot_account::AccountHome;
use marmot_agent::carrier::{EDIT_KIND, ITEM_KIND, read_item};
use marmot_agent::config::Config;
use marmot_agent::marmot::{self, Marmot};
use marmot_agent::run::Store;
use marmot_agent::socket::{Endpoint, PROTOCOL};
use marmot_agent::stop::{LIMIT, Stop, leave};
use marmot_agent::{Conversation, GroupKey, PubKey};
use marmot_agent_events::State;
use marmot_agent_events::body::{Body, LivenessStatus};
use marmot_app::{
    AccountSetupRequest, AppMessageQuery, MarmotApp, MarmotAppConfig, MarmotAppRuntime,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_start_up_ends_the_core() {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let relay = relay().await;
    let url = relay.url().await.to_string();
    // The agent's identity, made as `marmot-agent init` makes it.
    let settings = MarmotAppConfig::default().with_allow_loopback_relay_endpoints(true);
    let app = MarmotApp::with_relay_and_config(&home, url.clone(), settings);
    let runtime = MarmotAppRuntime::new(app);
    let endpoint = cgka_traits::TransportEndpoint(url.clone());
    let setup = AccountSetupRequest {
        default_relays: vec![endpoint.clone()],
        bootstrap_relays: vec![endpoint],
        publish_initial_key_package: true,
        ..AccountSetupRequest::default()
    };
    runtime
        .create_identity(setup.relay_options_only())
        .await
        .unwrap();
    runtime.shutdown().await;

    // An ACP agent that never answers its greeting: it says it has started, then waits.
    let started = dir.path().join("started");
    let agent = dir.path().join("agent.sh");
    std::fs::write(&agent, "#!/bin/sh\ntouch \"$1\"\nexec sleep 300\n").unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let config = dir.path().join("settings.toml");
    std::fs::write(
        &config,
        format!(
            "home = {home:?}\nrelays = [{url:?}]\nowner = \"{}\"\nwhite_noise = false\n\
             allow_loopback_relays = true\n\n[acp]\nname = \"silent\"\n\
             command = [\"sh\", {agent:?}, {started:?}]\ncwd = {work:?}\n",
            "ab".repeat(32),
            home = home.display().to_string(),
            agent = agent.display().to_string(),
            started = started.display().to_string(),
            work = work.display().to_string(),
        ),
    )
    .unwrap();

    let mut core = tokio::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("run")
        .arg(&config)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "the core never started its harness"
        );
        if let Some(status) = core.try_wait().unwrap() {
            panic!("the core ended before starting its harness: {status}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    terminate(core.id().unwrap());
    let status = tokio::time::timeout(STOPS_WITHIN, core.wait())
        .await
        .expect("the core went on waiting for its harness after it was stopped")
        .unwrap();
    assert!(status.success(), "the core stops cleanly: {status}");
}

// A stop that ran out of time ends the program while MDK's threads are still at work in its store.
// An exit in the usual way frees what SQLCipher is using there, and the program crashed.
#[test]
fn a_program_ends_cleanly_while_threads_are_at_work_in_a_store() {
    const STORES: &str = "MARMOT_AGENT_TEST_STORES";
    if let Some(dir) = std::env::var_os(STORES) {
        // This is the program. Its threads encrypt and decrypt all the time.
        marmot::start_sqlite();
        let (ready, at_work) = std::sync::mpsc::channel();
        for n in 0..4 {
            let (file, ready) = (Path::new(&dir).join(n.to_string()), ready.clone());
            std::thread::spawn(move || {
                let store = rusqlite::Connection::open(&file).unwrap();
                let key = "ab".repeat(32);
                let begin = format!(
                    "PRAGMA key = \"x'{key}'\"; PRAGMA cache_size = 1; PRAGMA synchronous = OFF;
                     CREATE TABLE t (b); INSERT INTO t VALUES (randomblob(100000));"
                );
                store.execute_batch(&begin).unwrap();
                ready.send(()).unwrap();
                loop {
                    store
                        .execute_batch("UPDATE t SET b = randomblob(100000);")
                        .unwrap();
                }
            });
        }
        for _ in 0..4 {
            at_work.recv_timeout(Duration::from_secs(30)).unwrap();
        }
        leave(0);
    }
    // An exit in the usual way crashed one in four of them.
    for _ in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("a_program_ends_cleanly_while_threads_are_at_work_in_a_store")
            .env(STORES, dir.path())
            .output()
            .unwrap();
        assert!(ended.status.success(), "{}", ended.status);
    }
}

// A thread that does not come to an end, as one that reads from a disk that is gone, does not keep
// the program alive past the stop's deadline, which counts from the signal. The program says so, and
// ends with the status it had.
#[test]
fn a_program_ends_in_time_though_one_of_its_threads_does_not() {
    const PROGRAM: &str = "MARMOT_AGENT_TEST_THREAD_STAYS";
    if std::env::var_os(PROGRAM).is_some() {
        // This is the program.
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let stop = {
            let _context = runtime.enter();
            Stop::listen()
        };
        runtime.spawn_blocking(|| {
            loop {
                std::thread::park();
            }
        });
        terminate(std::process::id());
        runtime.block_on(stop.asked());
        stop.end(runtime, 3);
        panic!("the program went on with a thread still at work");
    }
    let began = Instant::now();
    let ended = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg("a_program_ends_in_time_though_one_of_its_threads_does_not")
        .env(PROGRAM, "yes")
        .output()
        .unwrap();
    let took = began.elapsed();
    let said = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(3), "{said}");
    assert!((LIMIT..STOPS_WITHIN).contains(&took), "it took {took:?}");
    assert_eq!(
        said,
        "marmot-agent: the stop ran out of time while threads ended\n"
    );
}

/// The core's program, `marmot-agent run`, on the settings in `dir`, driving a connector on its
/// socket.
fn start_core(dir: &Path) -> tokio::process::Child {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("run")
        .arg(dir.join("settings.toml"))
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

/// Longer than the program takes to stop, on a busy machine too: its own limit is
/// [`marmot_agent::stop::LIMIT`], and without one a stop took over a minute (#472).
const STOPS_WITHIN: Duration = Duration::from_secs(10);

/// Asks a program to stop, as systemd and launchd do.
fn terminate(program: u32) {
    let asked = std::process::Command::new("kill")
        .args(["-TERM", &program.to_string()])
        .status()
        .unwrap();
    assert!(asked.success());
}

/// Stops the core's program as systemd stops a service, waits for it to end cleanly, and gives what
/// it said while it ran.
async fn stop_core(core: tokio::process::Child) -> String {
    terminate(core.id().unwrap());
    let ended = tokio::time::timeout(STOPS_WITHIN, core.wait_with_output())
        .await
        .expect("the core stops in time")
        .unwrap();
    let said = String::from_utf8_lossy(&ended.stderr).into_owned();
    eprint!("{said}");
    let status = ended.status;
    assert!(status.success(), "the core stops cleanly: {status}");
    said
}

/// The prompts a connector was given, in order.
type Prompts = Arc<Mutex<Vec<String>>>;

/// Connects to the socket of the core whose home is `home`, once the core listens there, which it
/// does once MDK has started, and greets it.
async fn greet(home: &Path) -> (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf) {
    let endpoint = Endpoint::in_home(home);
    let stream = within(60, || {
        std::os::unix::net::UnixStream::connect(&endpoint.socket).ok()
    })
    .await;
    stream.set_nonblocking(true).unwrap();
    let token = std::fs::read_to_string(&endpoint.token_file).unwrap();
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {
        "protocol": PROTOCOL,
        "connector": {"name": "script", "version": "0.0.1"},
        "harness": {"name": "script", "version": "1"},
        "token": token.trim(),
        "capabilities": {
            "interrupt": false, "mid_turn": "queue", "sessions": "core", "resume": false,
            "approvals": false, "files_in": "none", "approval_commands": [],
        },
    }});
    let (read, mut write) = UnixStream::from_std(stream).unwrap().into_split();
    write
        .write_all(format!("{hello}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(read).lines();
    let welcome: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(
        welcome.get("result").is_some(),
        "the core takes the connector"
    );
    (lines, write)
}

/// A scripted connector on the socket of the core whose home is `home`. It answers every request
/// and notes each prompt's text, and emits nothing; it ends when the core closes the connection.
async fn connect(home: &Path, prompts: Prompts) -> JoinHandle<()> {
    let (mut lines, mut write) = greet(home).await;
    tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": {}});
            if write
                .write_all(format!("{answer}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
            if request["method"] == "prompt" {
                let text = request["params"]["text"].as_str().unwrap_or_default();
                prompts.lock().unwrap().push(text.to_string());
            }
        }
    })
}

/// Writes the settings of the agent whose home is in `dir`, with `harness`, the section that names
/// its harness.
fn settings(dir: &Path, url: &str, owner: &str, harness: &str) {
    let home = dir.join("agent").display().to_string();
    let settings = format!(
        "home = {home:?}\nrelays = [{url:?}]\nowner = \"{owner}\"\nwhite_noise = false\n\
         allow_loopback_relays = true\n\n{harness}"
    );
    std::fs::write(dir.join("settings.toml"), settings).unwrap();
}

/// A person on the relay at `url`, and an agent of theirs, made as `marmot-agent init` makes it,
/// with its settings and its home in `dir`, for a connector on its socket: the person's MDK,
/// started, and the ids of both.
async fn person_and_agent(dir: &Path, url: &str) -> (MarmotAppRuntime, String, String) {
    // The person, in a home of their own.
    let person_home = dir.join("person");
    let person_app = MarmotApp::try_with_relays_and_account_home_and_config(
        &person_home,
        vec![url.to_string()],
        AccountHome::open(&person_home),
        MarmotAppConfig::default().with_allow_loopback_relay_endpoints(true),
    )
    .unwrap();
    let person_runtime = MarmotAppRuntime::new(person_app);
    let endpoint = cgka_traits::TransportEndpoint(url.to_string());
    let setup = AccountSetupRequest {
        default_relays: vec![endpoint.clone()],
        bootstrap_relays: vec![endpoint],
        publish_initial_key_package: true,
        ..AccountSetupRequest::default()
    };
    let person = person_runtime
        .create_identity(setup)
        .await
        .unwrap()
        .account
        .account_id_hex;
    person_runtime.start().await.unwrap();

    settings(dir, url, &person, "[connector]\n");
    let init = std::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("init")
        .arg(dir.join("settings.toml"))
        .output()
        .unwrap();
    assert!(init.status.success(), "the agent's identity is made");
    let agent = String::from_utf8(init.stdout).unwrap().trim().to_string();
    (person_runtime, person, agent)
}

/// A person writes in a chat with the agent; the core's program is stopped `pause` after its
/// harness has the message, and started again on the same home; the person writes again.
async fn restarted_after(pause: Duration) {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = relay().await;
    let url = relay.url().await.to_string();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();

    let (person_runtime, person, agent) = person_and_agent(dir, &url).await;
    let home = dir.join("agent");

    // The core runs; the person starts a chat with the agent, and it joins and marks where the
    // chat stands.
    let prompts = Prompts::default();
    let core = start_core(dir);
    let connector = connect(&home, prompts.clone()).await;
    let group = person_runtime
        .start_direct_conversation(&person, &agent)
        .await
        .unwrap();
    let group_hex = hex::encode(group.as_slice());
    let state = home.join("marmot-agent-state.json");
    within(60, || {
        let kept = std::fs::read_to_string(&state).ok()?;
        kept.contains(&group_hex).then_some(())
    })
    .await;

    // The person writes; the moment the harness has it, the core is stopped as a service is.
    person_runtime
        .send_message(&person, &group, b"first".to_vec())
        .await
        .unwrap();
    within(60, || (*prompts.lock().unwrap() == ["first"]).then_some(())).await;
    tokio::time::sleep(pause).await;
    stop_core(core).await;
    connector.await.unwrap();

    // Started again on the same home, it hears the person's next message.
    let core = start_core(dir);
    let connector = connect(&home, prompts.clone()).await;
    person_runtime
        .send_message(&person, &group, b"second".to_vec())
        .await
        .unwrap();
    let second = |p: &[String]| p.iter().any(|p| p == "second");
    let mut heard = false;
    for _ in 0..600 {
        heard = second(&prompts.lock().unwrap());
        if heard {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    stop_core(core).await;
    connector.await.unwrap();
    person_runtime.shutdown().await;
    assert!(
        heard,
        "the harness never had \"second\" within 60 seconds; the agent's home stored {:?}",
        stored(dir, &group_hex)
    );
    // Anything handed over twice would have come by the time the core stopped.
    assert_eq!(
        *prompts.lock().unwrap(),
        ["first", "second"],
        "each message once"
    );
}

/// The texts of the messages the agent's home stored in a group, opened once the core is stopped,
/// without starting MDK, which would fetch what it missed: where a message the harness never had
/// was lost.
fn stored(dir: &Path, group_hex: &str) -> Vec<String> {
    let config = Config::read(&dir.join("settings.toml")).unwrap();
    let (home, app, runtime) = marmot::open(&config).unwrap();
    let account = marmot::identity(&home).unwrap();
    let marmot = Marmot {
        runtime,
        app,
        label: account.label,
        agent: PubKey(account.account_id_hex),
        faults: Default::default(),
    };
    let group = marmot_agent::GroupKey(group_hex.to_string());
    let page = marmot.stored(&group, 0, 1000).unwrap();
    page.messages.into_iter().map(|m| m.content).collect()
}

// MDK's #3602: a home stopped just after a message arrives was deaf to that chat for the next
// program that opened it, as seen with `wn-agent`. The core, stopped by SIGTERM the moment its
// harness has a message, must hear the next one after it starts again. Up to MDK 0.19.0 it did
// not, in a third to a half of the runs (5 of 12 on MDK 0.19.0): the restarted home never stored
// the person's next message. MDK's fix (#3608) is in the revision the core uses since 2026-11-22,
// and the test passed 15 runs of 15 on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_stopped_just_after_a_message_hears_the_next() {
    restarted_after(Duration::ZERO).await;
}

// As above, stopped five seconds after the message, which `wn-agent` survived. Up to MDK 0.19.0
// the core missed the next message on CI twice all the same (#96); on MDK's fix it passed 15 runs
// of 15.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_stopped_a_while_after_a_message_hears_the_next() {
    restarted_after(Duration::from_secs(5)).await;
}

/// A door in front of MDK's test relay. Shut, it passes nothing on in either direction, and closes
/// no connection, as a relay that hangs does. Opened again, it passes on what it held.
struct Door {
    url: String,
    open: watch::Sender<bool>,
}

impl Door {
    /// An open door in front of the relay at `relay`.
    async fn before(relay: &str) -> Self {
        let relay = relay.trim_start_matches("ws://").trim_end_matches('/');
        let relay: std::net::SocketAddr = relay.parse().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (open, is_open) = watch::channel(true);
        tokio::spawn(async move {
            while let Ok((near, _)) = listener.accept().await {
                let Ok(far) = tokio::net::TcpStream::connect(relay).await else {
                    continue;
                };
                let ((from_near, to_near), (from_far, to_far)) =
                    (near.into_split(), far.into_split());
                tokio::spawn(pass(from_near, to_far, is_open.clone()));
                tokio::spawn(pass(from_far, to_near, is_open.clone()));
            }
        });
        Self { url, open }
    }
}

/// Passes on what `from` gives to `to`, while the door is open.
async fn pass(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut open: watch::Receiver<bool>,
) {
    let mut held = vec![0; 1 << 16];
    while let Ok(read @ 1..) = from.read(&mut held).await {
        if open.wait_for(|open| *open).await.is_err() || to.write_all(&held[..read]).await.is_err()
        {
            return;
        }
    }
}

/// The next message the core sends a connector.
async fn next(lines: &mut Lines<BufReader<OwnedReadHalf>>) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line());
    let line = line.await.expect("the core says something").unwrap();
    serde_json::from_str(&line.expect("the core is there")).unwrap()
}

/// What a scripted connector says in `chat`: an item of `kind`.
fn says(chat: &Value, item: &str, kind: &str, state: &str, text: &str, body: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "event", "params": {
        "chat": chat, "session": "s1", "item": item, "type": kind, "state": state, "title": kind,
        "text": text, "body": body,
    }})
}

// #472. While its relay is silent, MDK keeps what it is given to send, and the core asked after it
// for a minute, so its service manager killed it. Now the program ends by itself in time, with a
// turn open and words unsent in several chats. Started again, it sends all that was left, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_whose_relay_is_silent_stops_in_time_and_sends_the_rest_later() {
    const CHATS: usize = 3;
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = relay().await;
    let door = Door::before(relay.url().await.as_str()).await;
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (person_runtime, person, agent) = person_and_agent(dir, &door.url).await;
    let home = dir.join("agent");
    let core = start_core(dir);
    let (mut lines, mut write) = greet(&home).await;

    // The person makes the groups, and asks for something in each once the agent has joined.
    let mut groups = Vec::new();
    for n in 0..CHATS {
        let members = std::slice::from_ref(&agent);
        let made = person_runtime
            .create_group(&person, &format!("Team {n}"), members, None)
            .await
            .unwrap();
        groups.push(made.operation.unwrap());
    }
    let hexes: Vec<String> = (groups.iter()).map(|g| hex::encode(g.as_slice())).collect();
    let state = home.join("marmot-agent-state.json");
    within(60, || {
        let kept = std::fs::read_to_string(&state).ok()?;
        hexes.iter().all(|hex| kept.contains(hex)).then_some(())
    })
    .await;
    for (n, group) in groups.iter().enumerate() {
        let mention = vec![vec!["p".to_string(), agent.clone()]];
        person_runtime
            .send_tagged_text(&person, group, format!("go {n}"), mention)
            .await
            .unwrap();
    }

    // The agent is at work in every chat, and the person sees it.
    let mut chats = Vec::new();
    while chats.len() < CHATS {
        let request = next(&mut lines).await;
        let taken = json!({"jsonrpc": "2.0", "id": request["id"], "result": {}});
        send(&mut write, taken).await;
        if request["method"] == "prompt" {
            let chat = request["params"]["chat"]["id"].clone();
            let (turn, body) = (
                format!("turn {}", chats.len()),
                json!({"started_by": "user"}),
            );
            let begun = says(&chat, &turn, "turn", "running", "at work", body);
            send(&mut write, begun).await;
            chats.push(chat);
        }
    }
    let from_agent = |hex: &str, kinds: Vec<u64>| {
        let query = AppMessageQuery {
            group_id_hex: Some(hex.to_string()),
            kinds: Some(kinds),
            limit: Some(500),
        };
        let mut rows = person_runtime.messages_with_query(&person, query).unwrap();
        rows.retain(|m| m.sender == agent);
        rows
    };
    let turn = |hex: &str| -> Vec<State> {
        (from_agent(hex, vec![ITEM_KIND, EDIT_KIND]).iter())
            .filter_map(|m| read_item(m.kind, &m.plaintext, &m.tags))
            .filter(|read| read.item.event.header().title == "turn")
            .map(|read| read.item.event.header().state)
            .collect()
    };
    let words = |hex: &str| -> Vec<String> {
        let mut words: Vec<String> = (from_agent(hex, vec![9]).into_iter())
            .map(|m| m.plaintext)
            .collect();
        words.sort();
        words
    };
    within(60, || {
        let working = |hex: &String| turn(hex) == [State::Running];
        hexes.iter().all(working).then_some(())
    })
    .await;

    // The relay goes silent, the agent says something in every chat, and the core is stopped.
    door.open.send_replace(false);
    for (n, chat) in chats.iter().enumerate() {
        for word in ["one", "two"] {
            let said = says(
                chat,
                &format!("{word} {n}"),
                "message",
                "done",
                word,
                json!({}),
            );
            send(&mut write, said).await;
        }
    }
    // The core takes what a connector says in order, so once it has refused this file, for a chat
    // that is not there, it has taken every word.
    let file = json!({"jsonrpc": "2.0", "id": 1, "method": "send_file",
        "params": {"chat": "nowhere", "path": "/nowhere"}});
    send(&mut write, file).await;
    assert!(next(&mut lines).await.get("error").is_some());
    let said = stop_core(core).await;
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    let left = kept["conversation"]["outbox"].as_array().unwrap().len();
    assert!(left > 1, "the relay held the core up");
    // It says so once, and nothing of what is left or for whom.
    let late: Vec<&str> = (said.lines())
        .filter(|line| line.contains("ran out of time"))
        .collect();
    let line = "marmot-agent: the stop ran out of time while sending";
    assert_eq!(
        late,
        [format!("{line}; {left} sends wait for the next start")]
    );

    // The relay answers again, and the core is started again.
    door.open.send_replace(true);
    let core = start_core(dir);
    let _connector = greet(&home).await;
    within(120, || {
        let all = |hex: &String| turn(hex).len() >= 2 && words(hex).len() >= 2;
        hexes.iter().all(all).then_some(())
    })
    .await;
    // Anything sent twice would have come by the time the core stopped.
    tokio::time::sleep(Duration::from_secs(2)).await;
    stop_core(core).await;
    for hex in &hexes {
        assert_eq!(turn(hex), [State::Running, State::Cancelled], "each once");
        assert_eq!(words(hex), ["one", "two"], "each once");
    }
    person_runtime.shutdown().await;
}

/// How the first start of an agent moved over ends before its core runs.
#[derive(Clone, Copy, PartialEq)]
enum Ends {
    /// The harness the core starts gives up, and the program with it.
    HarnessFails,
    /// It is stopped before its connector has come.
    NoConnector,
}

/// An agent moved over is in its chats before its core ever starts. Its first start ends as `ends`
/// says, after a message arrived; then it is started again, and now its harness comes up.
async fn moved_over_and_first_start(ends: Ends) {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = relay().await;
    let url = relay.url().await.to_string();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (person_runtime, person, agent) = person_and_agent(dir, &url).await;
    let home = dir.join("agent");

    // Before the move the agent is in a chat with the person and has read what they wrote. The
    // connector it is moved over from keeps no state file of the core's.
    let group = person_runtime
        .start_direct_conversation(&person, &agent)
        .await
        .unwrap();
    let group_hex = hex::encode(group.as_slice());
    let say = async |text: &str| {
        let text = text.as_bytes().to_vec();
        let sent = person_runtime.send_message(&person, &group, text).await;
        sent.unwrap();
    };
    say("old").await;
    let prompts = Prompts::default();
    let core = start_core(dir);
    let connector = connect(&home, prompts.clone()).await;
    within(60, || (*prompts.lock().unwrap() == ["old"]).then_some(())).await;
    stop_core(core).await;
    connector.await.unwrap();
    prompts.lock().unwrap().clear();
    std::fs::remove_file(home.join("marmot-agent-state.json")).unwrap();

    // A harness the core starts says that it does, and waits to be told how that goes.
    let work = dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let script = "touch starts\nwhile sleep 0.1; do\n[ ! -e fails ] || exit 1\n\
                  [ ! -e works ] || exec python3 \"$1\" stand-in acp\ndone\n";
    let harness = dir.join("harness.sh");
    std::fs::write(&harness, script).unwrap();
    let stand_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stand_in_acp.py");
    let begun = if ends == Ends::HarnessFails {
        let command = format!("[\"sh\", {harness:?}, {stand_in:?}]");
        let acp = format!("[acp]\nname = \"stand-in\"\ncommand = {command}\ncwd = {work:?}\n");
        settings(dir, &url, &person, &acp);
        work.join("starts")
    } else {
        Endpoint::in_home(&home).socket
    };

    // The first start: a message arrives, and it ends. MDK can take some seconds to fetch one, so
    // the program is started again until it has, as its service would.
    let mut pause = Duration::from_secs(5);
    let mut said = false;
    while !stored(dir, &group_hex).iter().any(|text| text == "new") {
        assert!(pause < Duration::from_secs(60), "the message never arrived");
        // An earlier run can have left it.
        let _ = std::fs::remove_file(&begun);
        let core = start_core(dir);
        within(60, || begun.exists().then_some(())).await;
        if !std::mem::replace(&mut said, true) {
            // What arrives in the very second of the first start is history.
            tokio::time::sleep(Duration::from_secs(1)).await;
            say("new").await;
        }
        tokio::time::sleep(pause).await;
        pause *= 2;
        if ends == Ends::HarnessFails {
            std::fs::write(work.join("fails"), "").unwrap();
            let ended = core.wait_with_output().await.unwrap();
            assert!(!ended.status.success(), "the start fails");
            std::fs::remove_file(work.join("fails")).unwrap();
        } else {
            stop_core(core).await;
        }
    }

    // From now on its harness comes up. It is handed what came in, and after each more start only
    // what came since.
    std::fs::write(work.join("works"), "").unwrap();
    let holds = work.join(".stand-in-holds");
    let handed = || -> Vec<String> {
        match std::fs::read_to_string(work.join(".stand-in-prompts")) {
            Ok(lines) => (lines.lines())
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            Err(_) => prompts.lock().unwrap().clone(),
        }
    };
    // How many turns the person has seen the agent finish. One that a stop cuts short is not.
    let finished = || {
        let query = AppMessageQuery {
            group_id_hex: Some(group_hex.clone()),
            kinds: Some(vec![ITEM_KIND, EDIT_KIND]),
            limit: Some(500),
        };
        let said = person_runtime.messages_with_query(&person, query).unwrap();
        let done: HashSet<_> = (said.iter())
            .filter(|m| m.sender == agent)
            .filter_map(|m| read_item(m.kind, &m.plaintext, &m.tags))
            .filter(|read| matches!(read.item.event.body(), Body::Turn(_)))
            .filter(|read| read.item.event.header().state == State::Done)
            .map(|read| read.item.event.header().item.clone())
            .collect();
        done.len()
    };
    let run_until_handed = async |text: &str| {
        let before = finished();
        let core = start_core(dir);
        let connector = match ends {
            Ends::HarnessFails => None,
            Ends::NoConnector => Some(connect(&home, prompts.clone()).await),
        };
        within(60, || handed().iter().any(|t| t == text).then_some(())).await;
        // The scripted connector finishes no turn.
        if ends == Ends::HarnessFails && !holds.exists() {
            within(60, || (finished() > before).then_some(())).await;
        }
        stop_core(core).await;
        if let Some(connector) = connector {
            connector.await.unwrap();
        }
    };
    // The first stop comes in the middle of a turn, the second after the end of one. The chat goes
    // on after both, by the second one in a session that the harness takes up again.
    std::fs::write(&holds, "").unwrap();
    run_until_handed("new").await;
    std::fs::remove_file(&holds).unwrap();
    say("later").await;
    run_until_handed("later").await;
    say("last").await;
    run_until_handed("last").await;
    assert_eq!(handed(), ["new", "later", "last"]);
    if ends == Ends::HarnessFails {
        assert_eq!(
            finished(),
            2,
            "all but the turn on \"new\", which was cut short"
        );
    }
    person_runtime.shutdown().await;
}

// #543. The next start took what had arrived for history, and nobody was told (D-231).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_arrived_before_the_harness_failed_is_handed_over_once_it_works() {
    moved_over_and_first_start(Ends::HarnessFails).await;
}

// As above, for an agent on a connector, stopped while none had come.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_arrived_before_any_connector_came_is_handed_to_the_first() {
    moved_over_and_first_start(Ends::NoConnector).await;
}

/// Leaves the home of the agent in `dir` as a core does that was killed when it had just queued
/// "Running" for `person` in `group`. A core says so once it has run for a minute, which a test
/// does not wait for.
fn killed_as_it_said_running(dir: &Path, agent: &str, person: &str, group: &str) {
    let config = Config::read(&dir.join("settings.toml")).unwrap();
    let store = Store::new(&config.home);
    let mut kept = store.load().unwrap();
    let group = GroupKey(group.to_string());
    let both = [PubKey(agent.to_string()), PubKey(person.to_string())];
    let (rights, saved) = (config.rights(), kept.conversation);
    let mut talk = Conversation::new(both[0].clone(), "script", rights, plain(), saved);
    talk.members_now(&group, Some(&both));
    talk.liveness(&group, LivenessStatus::Running, 1000, false);
    kept.conversation = talk.saved().clone();
    store.save(&kept).unwrap();
}

// #542. An agent can be stopped while it has no core to say "Stopped": systemd stops its connector
// first, and its harness may still be starting. Its owner's chat went on saying "Running" until
// that was over 15 minutes old.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_that_has_no_core_when_it_is_stopped_says_stopped_too() {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = relay().await;
    let url = relay.url().await.to_string();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (person_runtime, person, agent) = person_and_agent(dir, &url).await;
    let home = dir.join("agent");
    let group = person_runtime
        .start_direct_conversation(&person, &agent)
        .await
        .unwrap();
    let group_hex = hex::encode(group.as_slice());
    let from_agent = || {
        let query = AppMessageQuery {
            group_id_hex: Some(group_hex.clone()),
            kinds: Some(vec![ITEM_KIND, EDIT_KIND]),
            limit: Some(500),
        };
        let mut rows = person_runtime.messages_with_query(&person, query).unwrap();
        rows.retain(|m| m.sender == agent);
        rows
    };
    // What the chat was told of the agent, and of which harness, version by version, as an app
    // goes by them: MDK lists those of one second in any order.
    let said = || -> Vec<(String, String)> {
        let mut said: Vec<_> = (from_agent().iter())
            .filter_map(|m| read_item(m.kind, &m.plaintext, &m.tags))
            .map(|read| read.item)
            .filter(|item| matches!(item.event.body(), Body::Notice(n) if n.liveness.is_some()))
            .collect();
        said.sort_by_key(|item| item.version);
        (said.iter().map(|item| item.event.header()))
            .map(|header| (header.harness.clone(), header.text.clone()))
            .collect()
    };
    let is_said = async |texts: &[&str]| {
        let texts: Vec<_> = (texts.iter())
            .map(|text| ("script".to_string(), text.to_string()))
            .collect();
        within(60, || (said() == texts).then_some(())).await;
    };

    // The agent has joined the chat once it shows its session there.
    let core = start_core(dir);
    let connector = connect(&home, Prompts::default()).await;
    within(60, || (!from_agent().is_empty()).then_some(())).await;
    stop_core(core).await;
    connector.await.unwrap();

    // Its connector goes first. The core hears the next one out only when the last one's is done.
    killed_as_it_said_running(dir, &agent, &person, &group_hex);
    let core = start_core(dir);
    let connector = greet(&home).await;
    is_said(&["Running"]).await;
    drop(connector);
    let socket = Endpoint::in_home(&home).socket;
    let mut next = UnixStream::connect(socket).await.unwrap();
    next.write_all(b"{}\n").await.unwrap();
    let mut refused = String::new();
    next.read_to_string(&mut refused).await.unwrap();
    assert!(refused.contains("open with a hello"), "{refused}");
    stop_core(core).await;
    is_said(&["Running", "Stopped"]).await;

    // Its harness still starts.
    killed_as_it_said_running(dir, &agent, &person, &group_hex);
    let work = dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let silent = "command = [\"sh\", \"-c\", \"touch starts; exec sleep 300\"]";
    let harness = format!("[acp]\nname = \"silent\"\n{silent}\ncwd = {work:?}\n");
    settings(dir, &url, &person, &harness);
    let core = start_core(dir);
    within(60, || work.join("starts").exists().then_some(())).await;
    stop_core(core).await;
    is_said(&["Running", "Stopped", "Running", "Stopped"]).await;
    person_runtime.shutdown().await;
}
