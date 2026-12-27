//! The driver against a stand-in for `codex app-server`: a task that reads what the driver writes
//! and answers as a script says, in the shapes the recordings hold. The test against a real Codex
//! is at the end, and runs only when asked for.

use marmot_agent_codex::{Codex, Sandbox, Setup};
use marmot_agent_driver::{
    Action, Answer, Attachment, Chat, Control, Driver, Emitted, Exit, FilesIn, Given, Next, Note,
    Output, Person, Prompt, Reason, Refusal, Unstarted,
};
use marmot_agent_events::{Body, State};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, WriteHalf, duplex};
use tokio::sync::mpsc;

/// The stand-in: everything the driver writes arrives on `heard`; `say` writes to the driver.
struct Fake {
    heard: mpsc::UnboundedReceiver<Value>,
    to_driver: WriteHalf<DuplexStream>,
}

impl Fake {
    async fn say(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.to_driver.write_all(line.as_bytes()).await.unwrap();
    }

    /// The next message the driver wrote, or a failure if it writes none in a few seconds.
    async fn receive(&mut self) -> Value {
        let wait = std::time::Duration::from_secs(5);
        let heard = tokio::time::timeout(wait, self.heard.recv()).await;
        let heard = heard.expect("the driver wrote nothing in time");
        heard.expect("the driver wrote")
    }

    /// The next message the driver wrote that is not one of `skip`.
    async fn hear(&mut self) -> Value {
        loop {
            let message = self.receive().await;
            let method = message["method"].as_str().unwrap_or_default();
            if !matches!(
                method,
                "model/list" | "collaborationMode/list" | "initialized"
            ) {
                return message;
            }
            if method != "initialized" {
                self.say(json!({"id": message["id"], "result": {"data": []}}))
                    .await;
            }
        }
    }

    /// Answers the driver's next request, which must be `method`, with `result`.
    async fn answer(&mut self, method: &str, result: Value) -> Value {
        let request = self.hear().await;
        assert_eq!(request["method"], method, "{request}");
        self.say(json!({"id": request["id"], "result": result}))
            .await;
        request
    }

    /// Refuses the driver's next request, which must be `method`, as Codex 0.180.0 refuses a
    /// message while it compacts the chat.
    async fn refuse(&mut self, method: &str) -> Value {
        let request = self.hear().await;
        assert_eq!(request["method"], method, "{request}");
        let error = json!({"code": -32600, "message": "cannot steer a compact turn"});
        self.say(json!({"id": request["id"], "error": error})).await;
        request
    }
}

async fn connect() -> (Codex, Fake) {
    let (driver_side, fake_side) = duplex(1 << 16);
    let (from_driver, to_driver) = tokio::io::split(fake_side);
    let (driver_reads, driver_writes) = tokio::io::split(driver_side);
    let (tx, heard) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(from_driver).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = tx.send(serde_json::from_str::<Value>(&line).unwrap());
        }
    });
    let mut fake = Fake { heard, to_driver };
    let codex = tokio::spawn(Codex::connect(
        driver_reads,
        driver_writes,
        Setup::new("/w"),
    ));
    let hello = fake.receive().await;
    assert_eq!(hello["method"], "initialize");
    let agent = "codex_cli_rs/0.169.0 (Linux; x86_64)";
    fake.say(json!({"id": hello["id"], "result": {"userAgent": agent}}))
        .await;
    (codex.await.unwrap().expect("a greeting"), fake)
}

fn alice() -> Person {
    Person {
        id: "u-1".into(),
        name: "Alice".into(),
    }
}

fn prompt(message: &str, text: &str) -> Prompt {
    Prompt {
        message: message.into(),
        text: text.into(),
        chat: Chat {
            id: "c-1".into(),
            group: false,
            name: None,
            folder: None,
        },
        sender: alice(),
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        session: None,
        owners_chat: false,
    }
}

fn turn(method: &str, status: &str) -> Value {
    turn_of("t1", method, status)
}

fn turn_of(turn: &str, method: &str, status: &str) -> Value {
    json!({"method": method, "params": {"threadId": "th1", "turn": {"id": turn, "items": [], "status": status, "error": null}}})
}

/// Events until one matches, with that one last.
async fn until(codex: &mut Codex, done: impl Fn(&Emitted) -> bool) -> Vec<Emitted> {
    let mut events = Vec::new();
    loop {
        let event = codex
            .next_event()
            .await
            .and_then(Output::into_event)
            .expect("an event");
        let stop = done(&event);
        events.push(event);
        if stop {
            return events;
        }
    }
}

fn is_turn(state: State) -> impl Fn(&Emitted) -> bool {
    move |e| matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == state
}

/// The driver and the stand-in, with a session started and a turn running for prompt `m-1`.
async fn running() -> (Codex, Fake) {
    let (codex, fake) = connect().await;
    running_on(codex, fake).await
}

/// The same, on a connection made already.
async fn running_on(mut codex: Codex, mut fake: Fake) -> (Codex, Fake) {
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        codex
    });
    let thread = json!({"thread": {"id": "th1", "cliVersion": "0.169.0"}, "model": "m1", "reasoningEffort": "low"});
    fake.answer("thread/start", thread).await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    fake.say(turn("turn/started", "inProgress")).await;
    (driver.await.unwrap(), fake)
}

#[tokio::test]
async fn a_prompt_starts_a_session_and_a_turn_that_names_it() {
    let (mut codex, mut fake) = running().await;
    assert_eq!(codex.harness().version.as_deref(), Some("0.169.0"));
    fake.say(json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1", "item": {"type": "agentMessage", "id": "a1", "text": "Hi.", "phase": "final_answer"}}})).await;
    fake.say(turn("turn/completed", "completed")).await;
    let events = until(&mut codex, is_turn(State::Done)).await;
    assert!(events.iter().all(|e| e.chat == Some("c-1".into())));
    let session = &events[0];
    assert!(matches!(session.event.body(), Body::Session(_)));
    for turn in events
        .iter()
        .filter(|e| matches!(e.event.body(), Body::Turn(_)))
    {
        assert_eq!(
            turn.prompts,
            ["m-1".into()],
            "every event of the turn names its prompt"
        );
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event.body(), Body::Message(_)))
    );
}

#[tokio::test]
async fn a_prompt_during_a_turn_joins_it() {
    let (mut codex, mut fake) = running().await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-2", "and this")).await.unwrap();
        codex
    });
    let steer = fake.answer("turn/steer", json!({"turnId": "t1"})).await;
    assert_eq!(steer["params"]["expectedTurnId"], "t1");
    let mut codex = driver.await.unwrap();
    fake.say(turn("turn/completed", "completed")).await;
    let events = until(&mut codex, is_turn(State::Done)).await;
    assert_eq!(events.last().unwrap().prompts, ["m-1".into(), "m-2".into()]);
}

#[tokio::test]
async fn a_prompt_waits_while_codex_has_yet_to_start_the_turn_before_it() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        // The turn has been asked for and has not started: this waits, then joins it.
        codex.prompt(prompt("m-2", "and this")).await.unwrap();
        codex
    });
    fake.answer("thread/start", json!({"thread": {"id": "th1"}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    fake.say(turn("turn/started", "inProgress")).await;
    fake.answer("turn/steer", json!({"turnId": "t1"})).await;
    driver.await.unwrap();
}

#[tokio::test]
async fn an_answer_reaches_codex_and_its_event_settles_it() {
    let (mut codex, mut fake) = running().await;
    fake.say(json!({"id": 0, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th1", "turnId": "t1", "itemId": "c", "command": "ls", "availableDecisions": ["accept", "cancel"]}})).await;
    let asked = until(&mut codex, |e| matches!(e.event.body(), Body::Approval(_))).await;
    let item = asked.last().unwrap().event.header().item.clone();
    let allow = Answer {
        request: "r-1".into(),
        item,
        by: alice(),
        given: Given::Choice("c0".into()),
    };
    codex.answer(allow.clone()).await.unwrap();
    let reply = fake.receive().await;
    assert_eq!(reply, json!({"id": 0, "result": {"decision": "accept"}}));
    let answered = codex
        .next_event()
        .await
        .and_then(Output::into_event)
        .unwrap();
    assert_eq!(answered.settles, ["r-1".into()]);
    assert_eq!(answered.event.header().state, State::Done);
    let again = codex.answer(allow).await.unwrap_err();
    assert_eq!(again.reason, Reason::AlreadyAnswered);
}

#[tokio::test]
async fn an_interrupt_is_settled_when_the_turn_ends() {
    let (mut codex, mut fake) = running().await;
    // The core knows a turn from its events.
    until(&mut codex, is_turn(State::Running)).await;
    let stop = Control {
        request: "r-2".into(),
        by: alice(),
        action: Action::Interrupt {
            turn: "t1".into(),
            subagent: None,
        },
    };
    codex.control(stop).await.unwrap();
    fake.answer("turn/interrupt", json!({})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    let events = until(&mut codex, is_turn(State::Cancelled)).await;
    assert_eq!(events.last().unwrap().settles, ["r-2".into()]);
}

#[tokio::test]
async fn a_control_codex_refuses_is_settled_by_the_refusal() {
    let (mut codex, mut fake) = running().await;
    let set = Control {
        request: "r-3".into(),
        by: alice(),
        action: Action::Set {
            session: "th1".into(),
            setting: "model".into(),
            value: "m2".into(),
        },
    };
    let driver = tokio::spawn(async move {
        codex.control(set).await.unwrap();
        codex
    });
    let request = fake.hear().await;
    assert_eq!(request["method"], "thread/settings/update");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": request["id"], "error": {"code": -32600, "message": "no"}}))
        .await;
    let events = until(&mut codex, |e| matches!(e.event.body(), Body::Error(_))).await;
    assert_eq!(events.last().unwrap().settles, ["r-3".into()]);
}

#[tokio::test]
async fn when_codex_stops_its_turn_is_closed_and_no_more_events_come() {
    let (mut codex, mut fake) = running().await;
    fake.to_driver.shutdown().await.unwrap(); // Codex's output ends
    let events = until(&mut codex, is_turn(State::Cancelled)).await;
    assert_eq!(events.last().unwrap().prompts, ["m-1".into()]);
    assert!(codex.next_event().await.is_none());
    let refused = codex
        .prompt(prompt("m-3", "still there?"))
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        Refusal::ended(),
        "refused as by a driver that has ended (D-139)"
    );
}

/// Against a real Codex, signed in on this machine. It uses a little of the account's usage, so
/// it runs only when asked for: `cargo test -p marmot-agent-codex --test driver -- --ignored`.
#[tokio::test]
#[ignore = "needs a signed-in Codex; run with --ignored"]
async fn a_real_codex_answers_a_prompt() {
    let folder = std::env::temp_dir().join(format!("marmot-agent-codex-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut setup = Setup::new(folder.to_str().unwrap());
    setup.sandbox = Sandbox::ReadOnly;
    let mut codex = Codex::start("codex", setup)
        .await
        .expect("codex app-server");
    codex
        .prompt(prompt("m-1", "Reply with exactly: hello from codex"))
        .await
        .expect("a prompt");
    let events = until(&mut codex, |e| {
        matches!(e.event.body(), Body::Turn(_)) && e.event.header().state != State::Running
    })
    .await;
    let finished = events.last().unwrap();
    assert_eq!(finished.event.header().state, State::Done, "{events:?}");
    assert_eq!(finished.prompts, ["m-1".into()]);
    let said = events.iter().any(|e| {
        matches!(e.event.body(), Body::Message(_))
            && e.event
                .header()
                .text
                .to_lowercase()
                .contains("hello from codex")
    });
    assert!(said, "{events:?}");
    std::fs::remove_dir_all(&folder).ok();
}

// A new session needs the turn to end, and the turn waits for an approval only a person can give:
// the driver says busy at once, rather than waiting for something the core cannot then send.
#[tokio::test]
async fn a_new_session_during_a_waiting_turn_is_refused_so_the_approval_can_be_answered() {
    let (mut codex, mut fake) = running().await;
    fake.say(json!({"id": 0, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th1", "turnId": "t1", "itemId": "c", "command": "ls"}})).await;
    let asked = until(&mut codex, |e| matches!(e.event.body(), Body::Approval(_))).await;
    let item = asked.last().unwrap().event.header().item.clone();
    let fresh = Control {
        request: "r-4".into(),
        by: alice(),
        action: Action::NewSession {
            chat: prompt("m-0", "").chat,
            session: Some("th1".into()),
        },
    };
    assert_eq!(codex.control(fresh).await.unwrap_err().reason, Reason::Busy);
    let allow = Answer {
        request: "r-5".into(),
        item,
        by: alice(),
        given: Given::Choice("c0".into()),
    };
    codex.answer(allow).await.unwrap();
    assert_eq!(fake.receive().await["result"]["decision"], "accept");
}

fn set_model(request: &str, value: &str) -> Control {
    Control {
        request: request.into(),
        by: alice(),
        action: Action::Set {
            session: "th1".into(),
            setting: "model".into(),
            value: value.into(),
        },
    }
}

fn settings_updated(model: &str, effort: &str) -> Value {
    json!({"method": "thread/settings/updated", "params": {"threadId": "th1", "threadSettings": {"model": model, "effort": effort}}})
}

// Codex restates a new session's settings a moment after it starts. That is not the change a
// person asked for, and does not settle it; the edit that shows the new value does.
#[tokio::test]
async fn a_setting_is_settled_by_the_edit_that_shows_its_value() {
    let (mut codex, mut fake) = running().await;
    // Codex's own restatement of the new session, still unread: it edits the session item, and
    // still shows the old model.
    fake.say(settings_updated("m1", "medium")).await;
    let driver = tokio::spawn(async move {
        codex.control(set_model("r-6", "m2")).await.unwrap();
        codex
    });
    let change = fake.answer("thread/settings/update", json!({})).await;
    assert_eq!(change["params"]["model"], "m2");
    let mut codex = driver.await.unwrap();
    fake.say(settings_updated("m2", "medium")).await;
    let events = until(&mut codex, |e| !e.settles.is_empty()).await;
    let settled = events.last().unwrap();
    assert_eq!(settled.settles, ["r-6".into()]);
    let Body::Session(session) = settled.event.body() else {
        panic!("the session item");
    };
    let model = session.settings.iter().find(|s| s.id == "model").unwrap();
    assert_eq!(model.value.as_deref(), Some("m2"));
}

// -- a message Codex does not take into the running turn (#482)

/// The message a `turn/start` or `turn/steer` the driver wrote carries.
fn said(request: &Value) -> (&str, &str) {
    let text = &request["params"]["input"][0]["text"];
    (
        request["method"].as_str().unwrap_or_default(),
        text.as_str().unwrap_or_default(),
    )
}

/// What the driver itself told the chat of messages that were lost: errors with nothing of
/// Codex's in them.
fn told(events: &[Emitted]) -> Vec<&str> {
    (events.iter())
        .filter(|e| matches!(e.event.body(), Body::Error(_)) && e.event.native().is_none())
        .map(|e| e.event.header().text.as_str())
        .collect()
}

const LOST: &str = "A message was not passed to the agent. It is not sent again.";
const PERHAPS_LOST: &str = "A message may not have been passed to the agent. It is not sent again.";

// Codex refuses a message while it compacts the chat, and when the turn has ended and the driver
// has yet to read so. Either way the message is not counted in that turn, is not sent again while
// that turn runs, and gets a turn of its own once it has ended.
#[tokio::test]
async fn a_prompt_codex_refuses_to_add_to_a_turn_gets_one_of_its_own() {
    for ended_first in [false, true] {
        let (mut codex, mut fake) = running().await;
        codex.prompt(prompt("m-2", "and this")).await.unwrap();
        if ended_first {
            fake.say(turn("turn/completed", "completed")).await;
            fake.refuse("turn/steer").await;
        } else {
            fake.refuse("turn/steer").await;
            let (early, _) = read_so_far(&mut codex, &mut fake).await;
            assert!(early.is_empty(), "sent while the turn runs: {early:?}");
            fake.say(turn("turn/completed", "completed")).await;
        }
        let (written, events) = read_so_far(&mut codex, &mut fake).await;
        let ended = events.iter().find(|e| is_turn(State::Done)(e)).unwrap();
        assert_eq!(ended.prompts, ["m-1".into()], "ended first: {ended_first}");
        assert_eq!(
            written.iter().map(said).collect::<Vec<_>>(),
            [("turn/start", "and this")],
            "ended first: {ended_first}"
        );
        fake.say(json!({"id": written[0]["id"], "result": {"turn": {"id": "t2"}}}))
            .await;
        fake.say(turn_of("t2", "turn/started", "inProgress")).await;
        fake.say(turn_of("t2", "turn/completed", "completed")).await;
        let events = until(&mut codex, is_turn(State::Done)).await;
        assert_eq!(events.last().unwrap().prompts, ["m-2".into()]);
        assert!(told(&events).is_empty(), "it was not lost");
    }
}

// Only an error is a refusal. A reply that names its error as null next to its result took the
// message, which is then not sent a second time (D-037).
#[tokio::test]
async fn a_prompt_codex_took_is_not_sent_again_over_a_null_error() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "and this")).await.unwrap();
    let steer = fake.hear().await;
    fake.say(json!({"id": steer["id"], "result": {"turnId": "t1"}, "error": null}))
        .await;
    fake.say(turn("turn/completed", "completed")).await;
    let (written, events) = read_so_far(&mut codex, &mut fake).await;
    assert!(written.is_empty(), "sent twice: {written:?}");
    let ended = events.iter().find(|e| is_turn(State::Done)(e)).unwrap();
    assert_eq!(ended.prompts, ["m-1".into(), "m-2".into()]);
}

// Messages keep their order: one sent after a message Codex refused goes after it, into the turn
// that message starts. Until Codex has said whether it took the first, the second is not sent.
#[tokio::test]
async fn a_prompt_does_not_overtake_one_codex_refused() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "second")).await.unwrap();
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-3", "third")).await.unwrap();
        codex
    });
    fake.refuse("turn/steer").await;
    let mut codex = driver.await.unwrap();
    let (early, _) = read_so_far(&mut codex, &mut fake).await;
    assert!(early.is_empty(), "sent while the turn runs: {early:?}");
    fake.say(turn("turn/completed", "completed")).await;
    let (written, _) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(
        written.iter().map(said).collect::<Vec<_>>(),
        [("turn/start", "second")],
        "the first one's turn starts before the next is sent"
    );
    fake.say(json!({"id": written[0]["id"], "result": {"turn": {"id": "t2"}}}))
        .await;
    fake.say(turn_of("t2", "turn/started", "inProgress")).await;
    let (written, _) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(
        written.iter().map(said).collect::<Vec<_>>(),
        [("turn/steer", "third")]
    );
    fake.say(json!({"id": written[0]["id"], "result": {"turnId": "t2"}}))
        .await;
    fake.say(turn_of("t2", "turn/completed", "completed")).await;
    let events = until(&mut codex, is_turn(State::Done)).await;
    assert_eq!(events.last().unwrap().prompts, ["m-2".into(), "m-3".into()]);
}

// A message Codex refused is sent again with the driver's next read after its turn has ended. Nothing
// else can be sent in the chat until its own turn starts, and the driver says so (D-244). Catches a
// core that waits in the driver for that turn, and every other chat with it, also when it dropped
// the read that was sending the message.
#[tokio::test]
async fn a_chat_is_not_ready_while_a_refused_prompt_is_sent_again() {
    use std::sync::atomic::Ordering::SeqCst;
    for dropped in [false, true] {
        let (codex, fake, writer) = breakable().await;
        let (mut codex, mut fake) = running_on(codex, fake).await;
        codex.prompt(prompt("m-2", "and this")).await.unwrap();
        fake.refuse("turn/steer").await;
        fake.say(turn("turn/completed", "completed")).await;
        until(&mut codex, is_turn(State::Done)).await;
        if dropped {
            writer.store(SLOW_FLUSH, SeqCst);
            let wait = std::time::Duration::from_millis(50);
            let read = tokio::time::timeout(wait, codex.next_event()).await;
            assert!(read.is_err(), "{read:?}");
            writer.store(WHOLE, SeqCst);
        }
        assert!(!codex.ready(Next::Control(&"c-1".into())), "{dropped}");
        let again = tokio::spawn(async move {
            fake.answer("turn/start", json!({"turn": {"id": "t2"}}))
                .await;
            fake.say(turn_of("t2", "turn/started", "inProgress")).await;
            fake
        });
        while let Output::Event(_) = codex.next_event().await.expect("Codex is there") {}
        again.await.unwrap();
        assert!(codex.ready(Next::Control(&"c-1".into())));
    }
}

// A message Codex can never take is refused at once behind one that waits too. Kept, it would never
// be sent, and neither would anything after it.
#[tokio::test]
async fn a_prompt_codex_cannot_take_is_refused_while_another_waits() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "and this")).await.unwrap();
    fake.refuse("turn/steer").await;
    let mut file = prompt("m-3", "read this");
    file.attachments.push(Attachment {
        name: "a.pdf".into(),
        media_type: "application/pdf".into(),
        path: "relative/a.pdf".into(),
    });
    let refused = codex.prompt(file).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Invalid);
}

// A Stop names one turn, and a waiting message is not part of it: the message still gets a turn of
// its own (D-218). Nor does the Stop wait for Codex to say whether it takes the message.
#[tokio::test]
async fn a_stop_leaves_a_waiting_prompt_its_turn() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "and this")).await.unwrap();
    codex.control(stop_t1()).await.unwrap();
    fake.refuse("turn/steer").await;
    fake.answer("turn/interrupt", json!({})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    let (written, events) = read_so_far(&mut codex, &mut fake).await;
    let stopped = events.iter().find(|e| settles_r1(e)).unwrap();
    assert_eq!(stopped.event.header().state, State::Cancelled);
    assert_eq!(
        written.iter().map(said).collect::<Vec<_>>(),
        [("turn/start", "and this")]
    );
}

// A session is replaced only when it is idle (D-060), and with a message on its way it is not: a
// new session asked for after the turn that refused the message has ended is refused as busy.
#[tokio::test]
async fn a_new_session_is_refused_while_a_prompt_waits() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "and this")).await.unwrap();
    fake.say(turn("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    let driver = tokio::spawn(async move {
        let fresh = new_session_of("c-1", Some("th1"), "r-1");
        (codex.control(fresh).await, codex)
    });
    fake.refuse("turn/steer").await;
    let start = fake
        .answer("turn/start", json!({"turn": {"id": "t2"}}))
        .await;
    assert_eq!(start["params"]["threadId"], "th1");
    fake.say(turn_of("t2", "turn/started", "inProgress")).await;
    let (asked, _codex) = driver.await.unwrap();
    assert_eq!(asked.unwrap_err().reason, Reason::Busy);
}

// A message Codex will not start a turn for either has had its second try: the chat is told, once,
// and it is not sent again.
#[tokio::test]
async fn a_prompt_codex_starts_no_turn_for_is_reported() {
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "and this")).await.unwrap();
    fake.refuse("turn/steer").await;
    fake.say(turn("turn/completed", "completed")).await;
    let (written, events) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(said(&written[0]), ("turn/start", "and this"));
    assert!(told(&events).is_empty(), "it is not lost yet");
    fake.say(json!({"id": written[0]["id"], "error": {"code": -32603, "message": "no"}}))
        .await;
    let (written, events) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(told(&events), [LOST]);
    assert!(written.is_empty(), "sent again: {written:?}");
}

/// Codex goes, and every event the driver still hands over.
async fn gone(mut codex: Codex, mut fake: Fake) -> Vec<Emitted> {
    fake.to_driver.shutdown().await.unwrap(); // Codex's output ends
    rest(&mut codex).await
}

/// Every event the driver hands over until it ends.
async fn rest(codex: &mut Codex) -> Vec<Emitted> {
    let mut rest = Vec::new();
    while let Some(output) = codex.next_event().await {
        rest.extend(output.into_event());
    }
    rest
}

// When Codex goes, the chat is told of each message it had not started on, once, and another chat is
// not. One that waited was not passed on. One that was written to Codex may have been: its turn has
// not started, or Codex has not said whether it takes it (D-129). A message of a turn that ran is
// not among them: that turn is shown interrupted.
#[tokio::test]
async fn prompts_codex_had_not_started_on_are_reported_when_it_goes() {
    // `m-2` was refused, and `m-3` waits behind it.
    let (mut codex, mut fake) = running().await;
    codex.prompt(prompt("m-2", "second")).await.unwrap();
    fake.refuse("turn/steer").await;
    codex.prompt(prompt("m-3", "third")).await.unwrap();
    assert_eq!(told(&gone(codex, fake).await), [LOST, LOST]);

    // Whether Codex took `m-2` into the turn is not known.
    let (codex, mut fake) = running().await;
    let mut codex = idle(codex, &mut fake, "c-2", "th2").await;
    codex.prompt(prompt("m-2", "second")).await.unwrap();
    assert_eq!(told(&gone(codex, fake).await), [PERHAPS_LOST]);

    // Codex took `m-1`, and its turn has not started.
    let (codex, mut fake) = connect().await;
    let mut codex = idle(codex, &mut fake, "c-2", "th2").await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        codex
    });
    fake.answer("thread/start", json!({"thread": {"id": "th1"}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    let mut codex = driver.await.unwrap();
    // Nor is one told twice: Codex goes while `m-2` waits for that turn, so `m-2` is refused, and
    // the core tells the chat of it.
    fake.to_driver.shutdown().await.unwrap();
    let refused = codex.prompt(prompt("m-2", "second")).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    assert_eq!(told(&gone(codex, fake).await), [PERHAPS_LOST]);

    let (codex, fake) = running().await;
    assert!(told(&gone(codex, fake).await).is_empty());
}

// The core has a Codex given up that ignored a Stop (D-247). It goes like one that ended by itself:
// the turn is closed, and the chat is told of a message that Codex may not have got. Catches a Codex
// that is ended while all of that stays open and nobody is told.
#[tokio::test]
async fn a_codex_that_the_core_gives_up_goes_like_one_that_ended() {
    let (mut codex, _fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    codex.prompt(prompt("m-2", "second")).await.unwrap();
    codex.give_up();
    let rest = rest(&mut codex).await;
    assert!(rest.iter().any(is_turn(State::Cancelled)));
    assert_eq!(told(&rest), [PERHAPS_LOST]);
    assert_eq!(codex.exit().await, Some(Exit::GivenUp));
}

// Codex can end by itself just before the core has it given up. The chat whose session it was
// opening is still told then that its message failed (D-180), and the log what really happened.
#[tokio::test]
async fn a_codex_that_has_ended_is_not_given_up() {
    let (mut codex, mut fake) = running().await;
    let mut waits = prompt("m-2", "hello");
    waits.chat.id = "c-2".into();
    assert!(!codex.ready(Next::Prompt(&waits)));
    fake.to_driver.shutdown().await.unwrap();
    until(&mut codex, is_turn(State::Cancelled)).await;
    codex.give_up();
    let output = codex.next_event().await;
    assert!(matches!(&output, Some(Output::AskAgain(chat)) if chat.as_str() == "c-2"));
    assert_eq!(codex.exit().await, Some(Exit::Ended(None)));
}

// A turn that ends before Codex handles the interrupt settles it; Codex's later refusal does not
// settle it again.
#[tokio::test]
async fn an_interrupt_is_settled_once() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    let stop = Control {
        request: "r-7".into(),
        by: alice(),
        action: Action::Interrupt {
            turn: "t1".into(),
            subagent: None,
        },
    };
    codex.control(stop).await.unwrap();
    let interrupt = fake.hear().await;
    fake.say(turn("turn/completed", "completed")).await;
    fake.say(
        json!({"id": interrupt["id"], "error": {"code": -32600, "message": "no active turn"}}),
    )
    .await;
    fake.say(json!({"method": "warning", "params": {"threadId": "th1", "message": "after"}}))
        .await;
    let events = until(&mut codex, |e| matches!(e.event.body(), Body::Notice(_))).await;
    let settled: Vec<_> = events.iter().flat_map(|e| e.settles.clone()).collect();
    assert_eq!(settled, ["r-7".into()]);
}

// A session's thread can speak before the reply that starts it; what it says is kept for it.
#[tokio::test]
async fn what_a_new_thread_says_before_its_reply_is_kept() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        codex
    });
    let start = fake.hear().await;
    assert_eq!(start["method"], "thread/start");
    fake.say(settings_updated("m9", "low")).await; // before the reply
    fake.say(json!({"id": start["id"], "result": {"thread": {"id": "th1"}, "model": "m1"}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    let mut codex = driver.await.unwrap();
    assert_eq!(codex.unrouted(), 0);
    let events = until(&mut codex, |e| {
        let Body::Session(s) = e.event.body() else {
            return false;
        };
        s.settings
            .iter()
            .any(|x| x.id == "model" && x.value.as_deref() == Some("m9"))
    })
    .await;
    assert!(!events.is_empty());
}

// Codex can announce a turn before it replies to the request that started it: 7 of the 37
// recorded turns came that way. The turn still names its prompt.
#[tokio::test]
async fn a_turn_announced_before_its_reply_still_names_its_prompt() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        codex
    });
    fake.answer("thread/start", json!({"thread": {"id": "th1"}}))
        .await;
    let start = fake.hear().await;
    assert_eq!(start["method"], "turn/start");
    fake.say(turn("turn/started", "inProgress")).await; // before the reply
    fake.say(json!({"id": start["id"], "result": {"turn": {"id": "t1"}}}))
        .await;
    fake.say(turn("turn/completed", "completed")).await;
    let mut codex = driver.await.unwrap();
    let events = until(&mut codex, is_turn(State::Done)).await;
    for turn in events
        .iter()
        .filter(|e| matches!(e.event.body(), Body::Turn(_)))
    {
        assert_eq!(turn.prompts, ["m-1".into()]);
    }
}

fn new_session(request: &str) -> Control {
    Control {
        request: request.into(),
        by: alice(),
        action: Action::NewSession {
            chat: prompt("m-0", "").chat,
            session: None,
        },
    }
}

// A new session asked for by a control is the same as one a prompt starts: what its thread says
// before Codex's reply is kept, and a prompt sent meanwhile uses it rather than starting another.
#[tokio::test]
async fn a_new_session_from_a_control_is_kept_and_used_by_the_next_prompt() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        codex.control(new_session("r-8")).await.unwrap();
        codex.prompt(prompt("m-1", "hello")).await.unwrap();
        codex
    });
    let start = fake.hear().await;
    assert_eq!(start["method"], "thread/start");
    fake.say(settings_updated("m9", "low")).await; // before the reply
    fake.say(json!({"id": start["id"], "result": {"thread": {"id": "th1"}, "model": "m1"}}))
        .await;
    let next = fake
        .answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    assert_eq!(next["params"]["threadId"], "th1", "one session, not two");
    let mut codex = driver.await.unwrap();
    assert_eq!(codex.unrouted(), 0);
    let events = until(&mut codex, |e| {
        let Body::Session(s) = e.event.body() else {
            return false;
        };
        s.settings
            .iter()
            .any(|x| x.id == "model" && x.value.as_deref() == Some("m9"))
    })
    .await;
    let settled: Vec<_> = events.iter().flat_map(|e| e.settles.clone()).collect();
    assert_eq!(settled, ["r-8".into()]);
}

// A session belongs to one chat. Another chat asking to resume it is refused before anything is
// sent, and the session's activity still goes to its own chat.
#[tokio::test]
async fn a_chat_cannot_take_another_chats_session() {
    let (mut codex, mut fake) = running().await;
    let mut other = prompt("m-9", "let me in");
    other.chat.id = "c-2".into();
    other.session = Some("th1".into());
    assert_eq!(
        codex.prompt(other).await.unwrap_err().reason,
        Reason::Invalid
    );
    fake.say(turn("turn/completed", "completed")).await;
    let events = until(&mut codex, is_turn(State::Done)).await;
    assert!(events.iter().all(|e| e.chat == Some("c-1".into())));
}

/// How a [`Breakable`] writer fails.
const WHOLE: u8 = 0;
const ON_WRITE: u8 = 1;
const ON_FLUSH: u8 = 2;
/// Not at all: what it took stays on its way.
const SLOW_FLUSH: u8 = 3;

/// A writer that fails once it is told to, as Codex's input does when Codex has gone: either at
/// once, or after taking some bytes, when they are flushed.
struct Breakable {
    inner: WriteHalf<DuplexStream>,
    broken: std::sync::Arc<std::sync::atomic::AtomicU8>,
    taken: bool,
}

impl Breakable {
    fn mode(&self) -> u8 {
        self.broken.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl tokio::io::AsyncWrite for Breakable {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.mode() {
            WHOLE | SLOW_FLUSH => std::pin::Pin::new(&mut self.inner).poll_write(cx, buf),
            ON_WRITE => {
                let gone = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
                std::task::Poll::Ready(Err(gone))
            }
            _ => {
                self.taken = true; // taken, never delivered
                std::task::Poll::Ready(Ok(buf.len()))
            }
        }
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.mode() == ON_FLUSH && self.taken {
            let gone = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
            return std::task::Poll::Ready(Err(gone));
        }
        if self.mode() == SLOW_FLUSH {
            return std::task::Poll::Pending;
        }
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

// An answer that never reached Codex is not shown as given: when Codex has gone, the approval is
// closed unanswered, and nothing settles the answer. Codex can be found gone when the answer is
// written, or only when it is flushed.
#[tokio::test]
async fn an_answer_codex_never_received_is_not_shown_as_given() {
    never_received(ON_WRITE).await;
    never_received(ON_FLUSH).await;
}

/// A connection whose writer fails once the test says how.
async fn breakable() -> (Codex, Fake, std::sync::Arc<std::sync::atomic::AtomicU8>) {
    let (driver_side, fake_side) = duplex(1 << 16);
    let (from_driver, to_driver) = tokio::io::split(fake_side);
    let (driver_reads, driver_writes) = tokio::io::split(driver_side);
    let broken = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(WHOLE));
    let writer = Breakable {
        inner: driver_writes,
        broken: broken.clone(),
        taken: false,
    };
    let (tx, heard) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(from_driver).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = tx.send(serde_json::from_str::<Value>(&line).unwrap());
        }
    });
    let mut fake = Fake { heard, to_driver };
    let codex = tokio::spawn(Codex::connect(driver_reads, writer, Setup::new("/w")));
    let hello = fake.receive().await;
    fake.say(json!({"id": hello["id"], "result": {"userAgent": "codex_cli_rs/0.169.0"}}))
        .await;
    (codex.await.unwrap().unwrap(), fake, broken)
}

// A message that waited is written once its turn may start. If Codex goes just then, the chat is
// told what is known: the message was not passed on when its line could not be written, and may
// have been when the line was written and only flushing it failed (D-129).
#[tokio::test]
async fn a_waiting_prompt_written_as_codex_goes_may_have_reached_it() {
    for (failure, first) in [(ON_WRITE, LOST), (ON_FLUSH, PERHAPS_LOST)] {
        let (codex, fake, broken) = breakable().await;
        let (mut codex, mut fake) = running_on(codex, fake).await;
        codex.prompt(prompt("m-2", "second")).await.unwrap();
        fake.refuse("turn/steer").await;
        codex.prompt(prompt("m-3", "third")).await.unwrap();
        broken.store(failure, std::sync::atomic::Ordering::SeqCst);
        fake.say(turn("turn/completed", "completed")).await; // `m-2` is written as this is read
        until(&mut codex, is_turn(State::Done)).await;
        assert_eq!(told(&gone(codex, fake).await), [first, LOST]);
    }
}

// Codex reads what every chat sends from one pipe. While it has yet to read a message, no chat is
// ready: the core would wait in the next one until it has (D-244).
#[tokio::test]
async fn no_chat_is_ready_while_codex_has_yet_to_read_a_message() {
    let (codex, fake, writer) = breakable().await;
    let (mut codex, mut fake) = running_on(codex, fake).await;
    codex.prompt(prompt("m-2", "second")).await.unwrap();
    fake.refuse("turn/steer").await;
    writer.store(SLOW_FLUSH, std::sync::atomic::Ordering::SeqCst);
    fake.say(turn("turn/completed", "completed")).await; // `m-2` is sent again as this is read
    until(&mut codex, is_turn(State::Done)).await;
    let other = "c-2".into();
    assert!(!codex.ready(Next::Control(&other)));
    writer.store(WHOLE, std::sync::atomic::Ordering::SeqCst);
    while let Output::Event(_) = codex.next_event().await.expect("Codex is there") {}
    assert!(codex.ready(Next::Control(&other)));
}

async fn never_received(failure: u8) {
    let (codex, fake, broken) = breakable().await;
    let (mut codex, mut fake) = running_on(codex, fake).await;
    fake.say(json!({"id": 0, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th1", "turnId": "t1", "itemId": "c", "command": "ls"}})).await;
    let asked = until(&mut codex, |e| matches!(e.event.body(), Body::Approval(_))).await;
    let item = asked.last().unwrap().event.header().item.clone();
    broken.store(failure, std::sync::atomic::Ordering::SeqCst);
    let allow = Answer {
        request: "r-9".into(),
        item: item.clone(),
        by: alice(),
        given: Given::Choice("c0".into()),
    };
    assert_eq!(
        codex.answer(allow).await.unwrap_err().reason,
        Reason::Failed
    );
    let mut rest = Vec::new();
    while let Some(event) = codex.next_event().await.and_then(Output::into_event) {
        rest.push(event);
    }
    assert!(
        rest.iter().all(|e| e.settles.is_empty()),
        "nothing settles the answer"
    );
    let closed = rest
        .iter()
        .find(|e| e.event.header().item == item)
        .expect("the approval closed");
    assert_eq!(closed.event.header().state, State::Cancelled);
}

/// Starts a session for chat `chat` with thread `thread`, and lets its turn finish.
async fn idle(codex: Codex, fake: &mut Fake, chat: &str, thread: &str) -> Codex {
    let mut asked = prompt("m-1", "hello");
    asked.chat.id = chat.into();
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.prompt(asked).await.unwrap();
        codex
    });
    let turn_id = format!("{thread}-t");
    fake.answer("thread/start", json!({"thread": {"id": thread}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": turn_id}}))
        .await;
    let mut codex = driver.await.unwrap();
    let mark = |method: &str, status: &str| json!({"method": method, "params": {"threadId": thread, "turn": {"id": turn_id, "items": [], "status": status, "error": null}}});
    fake.say(mark("turn/started", "inProgress")).await;
    fake.say(mark("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    codex
}

fn new_session_of(chat: &str, session: Option<&str>, request: &str) -> Control {
    let mut target = prompt("m-0", "").chat;
    target.id = chat.into();
    Control {
        request: request.into(),
        by: alice(),
        action: Action::NewSession {
            chat: target,
            session: session.map(Into::into),
        },
    }
}

// A session stays its chat's after the chat moves on to a new one: another chat cannot resume it.
#[tokio::test]
async fn a_chats_old_session_stays_its_own() {
    let (codex, mut fake) = connect().await;
    let mut codex = idle(codex, &mut fake, "c-1", "th1").await;
    codex
        .control(new_session_of("c-1", Some("th1"), "r-10"))
        .await
        .unwrap();
    fake.answer("thread/start", json!({"thread": {"id": "th2"}}))
        .await;
    until(&mut codex, |e| !e.settles.is_empty()).await;
    let mut other = prompt("m-9", "let me in");
    other.chat.id = "c-2".into();
    other.session = Some("th1".into());
    assert_eq!(
        codex.prompt(other).await.unwrap_err().reason,
        Reason::Invalid
    );
}

// After a new session is asked for, the next prompt names none (D-065) and goes to the new one,
// even before the core has heard of it.
#[tokio::test]
async fn a_prompt_after_a_new_session_goes_to_the_new_one() {
    let (codex, mut fake) = connect().await;
    let mut codex = idle(codex, &mut fake, "c-1", "th1").await;
    let driver = tokio::spawn(async move {
        codex
            .control(new_session_of("c-1", Some("th1"), "r-11"))
            .await
            .unwrap();
        codex.prompt(prompt("m-2", "carry on")).await.unwrap();
        codex
    });
    fake.answer("thread/start", json!({"thread": {"id": "th2"}}))
        .await;
    let next = fake
        .answer("turn/start", json!({"turn": {"id": "t2"}}))
        .await;
    assert_eq!(next["params"]["threadId"], "th2");
    driver.await.unwrap();
}

// A prompt naming a session resumes it (D-065): after a restart, the chat's session is taken up
// again before the turn starts.
#[tokio::test]
async fn a_prompt_naming_a_session_resumes_it() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        let mut again = prompt("m-1", "where were we");
        again.session = Some("th0".into());
        codex.prompt(again).await.unwrap();
        codex
    });
    let resume = fake
        .answer("thread/resume", json!({"thread": {"id": "th0"}}))
        .await;
    assert_eq!(resume["params"]["threadId"], "th0");
    let next = fake
        .answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    assert_eq!(next["params"]["threadId"], "th0");
    driver.await.unwrap();
}

// While two chats pick sessions at once, what one session's thread said before its reply reaches
// it before what it said after.
#[tokio::test]
async fn early_messages_keep_their_order_while_another_chat_picks() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        codex
            .control(new_session_of("c-1", None, "r-12"))
            .await
            .unwrap();
        let mut other = prompt("m-1", "hello");
        other.chat.id = "c-2".into();
        codex.prompt(other).await.unwrap();
        codex
    });
    let first = fake.hear().await;
    let second = fake.hear().await;
    assert_eq!(first["method"], "thread/start");
    assert_eq!(second["method"], "thread/start");
    let updated = |model: &str| json!({"method": "thread/settings/updated", "params": {"threadId": "tha", "threadSettings": {"model": model}}});
    fake.say(updated("m9")).await; // before tha's reply
    fake.say(json!({"id": first["id"], "result": {"thread": {"id": "tha"}, "model": "m1"}}))
        .await;
    fake.say(updated("m8")).await; // after it, while c-2 still waits
    fake.say(json!({"id": second["id"], "result": {"thread": {"id": "thb"}}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "tb"}}))
        .await;
    let mut codex = driver.await.unwrap();
    let mut models = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(50), codex.next_event()).await
        && let Some(event) = event.into_event()
    {
        if let Body::Session(s) = event.event.body()
            && event.chat == Some("c-1".into())
        {
            let model = s
                .settings
                .iter()
                .find(|x| x.id == "model")
                .and_then(|x| x.value.clone());
            models.push(model.unwrap_or_default());
        }
    }
    // Both arrive, in the order Codex sent them.
    let at = |model: &str| models.iter().position(|m| m == model);
    assert!(at("m9").is_some() && at("m9") < at("m8"), "{models:?}");
    assert_eq!(models.last().map(String::as_str), Some("m8"), "{models:?}");
}

// Codex stopping is not an interrupt working: the turn the driver closes then settles nothing, and
// the core settles the interrupt as failed (D-058).
#[tokio::test]
async fn a_turn_closed_because_codex_stopped_does_not_settle_an_interrupt() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    let stop = Control {
        request: "r-13".into(),
        by: alice(),
        action: Action::Interrupt {
            turn: "t1".into(),
            subagent: None,
        },
    };
    codex.control(stop).await.unwrap();
    assert_eq!(fake.hear().await["method"], "turn/interrupt");
    fake.to_driver.shutdown().await.unwrap();
    let mut rest = Vec::new();
    while let Some(event) = codex.next_event().await.and_then(Output::into_event) {
        rest.push(event);
    }
    assert!(rest.iter().any(|e| matches!(e.event.body(), Body::Turn(_))));
    assert!(rest.iter().all(|e| e.settles.is_empty()));
}

// When Codex refuses to start, the error says so with Codex's code and none of its words, which
// can hold a path; an error may be logged (D-071). The setup leaves out its working folder too.
#[tokio::test]
async fn a_refused_start_and_the_setup_print_no_path() {
    let (driver_side, fake_side) = duplex(1 << 16);
    let (from_driver, mut to_driver) = tokio::io::split(fake_side);
    let (driver_reads, driver_writes) = tokio::io::split(driver_side);
    let setup = Setup::new("/home/someone/private");
    assert!(!format!("{setup:?}").contains("private"));
    let codex = tokio::spawn(Codex::connect(driver_reads, driver_writes, setup));
    let mut lines = BufReader::new(from_driver).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let refusal = json!({"id": hello["id"], "error": {"code": -32600, "message": "bad config in /home/someone/private/config.toml"}});
    to_driver
        .write_all(format!("{refusal}\n").as_bytes())
        .await
        .unwrap();
    let error = codex.await.unwrap().err().expect("refused");
    for printed in [format!("{error:?}"), error.to_string()] {
        assert!(!printed.contains("private"), "{printed}");
        assert!(printed.contains("-32600"), "{printed}");
    }
}

// A Codex that never replies to the greeting fails start-up after a minute, as an ACP agent does,
// so the program can end and be started again rather than wait for ever (#133).
#[tokio::test(start_paused = true)]
async fn a_codex_that_never_replies_fails_to_start_in_time() {
    let (driver_side, fake_side) = duplex(1 << 16);
    let (from_driver, _to_driver) = tokio::io::split(fake_side);
    let (driver_reads, driver_writes) = tokio::io::split(driver_side);
    let codex = tokio::spawn(Codex::connect(
        driver_reads,
        driver_writes,
        Setup::new("/w"),
    ));
    let mut lines = BufReader::new(from_driver).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(hello["method"], "initialize");
    let began = tokio::time::Instant::now();
    let waited = tokio::time::timeout(std::time::Duration::from_secs(120), codex).await;
    let error = waited
        .expect("start-up gave up within two minutes")
        .unwrap()
        .err()
        .expect("start-up failed");
    assert!(began.elapsed() >= std::time::Duration::from_secs(60));
    assert_eq!(error, Unstarted::Silent);
}

/// A Codex that writes without a pause as it starts is given up in time as well: that there is
/// always another line does not keep the wait going, and the log can say why Codex did not start.
#[tokio::test(start_paused = true)]
async fn a_codex_that_never_pauses_fails_to_start_in_time() {
    let endless = tokio::io::repeat(b'\n');
    let started = tokio::spawn(Codex::connect(endless, tokio::io::sink(), Setup::new("/w")));
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(started.is_finished(), "start-up goes on reading");
    assert_eq!(started.await.unwrap().err(), Some(Unstarted::Silent));
}

/// A stand-in for the `codex` program: a shell script, in a folder that goes with the first value.
/// The shell writes it, since a test beside this one that starts a program while this one has the
/// file open for writing would keep it from being run.
fn program(script: &str) -> (tempfile::TempDir, String) {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("codex").display().to_string();
    let write = "printf '#!/bin/sh\n%s\n' \"$2\" > \"$1\" && chmod +x \"$1\"";
    let written = std::process::Command::new("sh")
        .args(["-c", write, "sh", &path, script])
        .status();
    assert!(written.unwrap().success());
    (folder, path)
}

/// How a program that ended with this exit code ended.
fn exited(code: i32) -> Option<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    Some(std::process::ExitStatus::from_raw(code << 8))
}

/// A Codex that ends says how, by its exit code, also when it ends while it is asked something:
/// the driver did not end it (D-228).
#[tokio::test]
async fn a_codex_that_ends_during_a_request_gives_its_exit_code() {
    let greets = "read hello\n\
         id=$(printf %s \"$hello\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/')\n\
         printf '{\"id\":%s,\"result\":{\"userAgent\":\"codex_cli_rs/0.171.0\"}}\\n' \"$id\"\n\
         read greeted\nread asked\nexit 3";
    let (_folder, program) = program(greets);
    let started = Codex::start(&program, Setup::new("/w")).await;
    let mut codex = started.expect("a greeting");
    let refused = codex.prompt(prompt("m-1", "hello")).await;
    assert_eq!(refused.unwrap_err().reason, Reason::Failed);
    while codex.next_event().await.is_some() {}
    assert_eq!(codex.exit().await, Some(Exit::Ended(exited(3))));
}

/// A Codex that is not there, and one that ends before it answers, say so (D-228).
#[tokio::test]
async fn a_codex_that_does_not_start_says_why() {
    let (folder, program) = program("exit 4");
    let ended = Codex::start(&program, Setup::new("/w")).await;
    assert_eq!(ended.err(), Some(Unstarted::Ended(exited(4))));
    let missing = folder.path().join("missing").display().to_string();
    let missing = Codex::start(&missing, Setup::new("/w")).await;
    let why = Unstarted::Program(std::io::ErrorKind::NotFound);
    assert_eq!(missing.err(), Some(why));
}

/// A Codex that never opens a session is given up once the chat that needs it has waited its time,
/// though nobody waits for a request (D-244). That chat's message is refused as failed, so the chat is
/// told. The message of a chat that has waited for less goes to the next driver (D-139). The log says
/// that Codex was given up, not that it ended (D-066, D-228).
#[tokio::test]
async fn a_codex_that_never_answers_is_given_up() {
    let (mut codex, _fake) = connect().await;
    let first = prompt("m-1", "hello");
    let mut later = prompt("m-2", "hello");
    later.chat.id = "c-2".into();
    codex.set_patience(std::time::Duration::from_millis(200));
    assert!(!codex.ready(Next::Prompt(&first)));
    codex.set_patience(std::time::Duration::from_secs(10));
    assert!(!codex.ready(Next::Prompt(&later)));
    let output = codex.next_event().await;
    assert!(matches!(&output, Some(Output::AskAgain(chat)) if chat.as_str() == "c-1"));
    assert!(codex.ready(Next::Prompt(&first)));
    let told = codex.prompt(first).await;
    assert_eq!(told, Err(Refusal::new(Reason::Failed)));
    assert!(codex.next_event().await.is_none(), "chat 2 is not told");
    assert_eq!(codex.prompt(later).await, Err(Refusal::ended()));
    assert_eq!(codex.exit().await, Some(Exit::GivenUp));
}

/// What Codex writes while one of the core's requests waits for its word is held for later, but not
/// without end: a Codex that writes far more than any answer needs is given up (#501).
#[tokio::test]
async fn a_codex_that_floods_a_request_is_given_up() {
    let (mut codex, mut fake) = running().await;
    codex.control(set_model("r-1", "m2")).await.unwrap(); // which Codex never answers
    let delta = "x".repeat(1 << 20);
    let flood = tokio::spawn(async move {
        let mut taken = 0;
        let item = json!({"type": "commandExecution", "id": "c", "command": "yes", "aggregatedOutput": delta});
        let line = json!({"method": "item/started", "params": {"threadId": "th1", "turnId": "t1", "item": item}});
        let line = format!("{line}\n");
        while taken < 300 && fake.to_driver.write_all(line.as_bytes()).await.is_ok() {
            taken += 1;
        }
        taken
    });
    let next = codex.control(set_model("r-2", "m3")).await;
    assert_eq!(next.unwrap_err().reason, Reason::Failed);
    let taken = flood.await.unwrap();
    assert!(taken < 200, "the driver read {taken} MiB in one request");
}

/// What Codex says of a thread that no chat knows yet is held until something names the thread, but
/// not without end: past a number of messages, or 64 MiB of them, the oldest are let go (#501). Catches
/// a Codex that fills the memory with what nobody in a chat will ever see.
#[tokio::test]
async fn what_is_held_for_a_thread_no_chat_knows_has_a_limit() {
    for (said, length, let_go) in [(600, 1, 88), (70, 1 << 20, 7)] {
        let (mut codex, mut fake) = running().await;
        let params = json!({"threadId": "sub1", "message": "x".repeat(length)});
        let flood = tokio::spawn(async move {
            for _ in 0..said {
                fake.say(json!({"method": "warning", "params": params}))
                    .await;
            }
            fake.say(turn("turn/completed", "completed")).await;
            fake
        });
        until(&mut codex, is_turn(State::Done)).await;
        assert_eq!(codex.unrouted(), let_go, "of {said} with {length} bytes");
        flood.await.unwrap();
    }
}

/// Every kind of message the driver does not know is noted for the log once: a method, an item's
/// type, a shape it cannot read, and a method that reports on no chat. One it knows is not, though
/// no chat takes it (D-228).
#[tokio::test]
async fn each_unknown_kind_of_message_is_noted_once() {
    let (mut codex, mut fake) = running().await;
    let of_turn = json!({"threadId": "th1", "turnId": "t1", "item": {"type": "mood", "id": "i1"}});
    for _ in 0..2 {
        for message in [
            json!({"method": "thread/mood", "params": {"threadId": "th1"}}),
            json!({"method": "item/started", "params": of_turn}),
            json!({"method": "turn/plan/updated", "params": {"threadId": "th1", "plan": 7}}),
            json!({"method": "configMood", "params": {}}),
            json!({"method": "account/updated", "params": {}}),
            json!({"method": "warning", "params": {"message": "for no chat"}}),
        ] {
            fake.say(message).await;
        }
    }
    fake.say(turn("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    let named = |kind: &str| Note::Unknown(Some(kind.into()));
    assert_eq!(
        codex.notes(),
        [
            named("thread/mood"),
            named("item/started [mood]"),
            named("turn/plan/updated (unreadable)"),
            named("configMood"),
        ]
    );
    assert_eq!(codex.notes(), [], "each is noted once");
}

// -- subagents (D-117)

/// A subagent's turn, under the person's turn `t1`.
fn sub_turn(method: &str, thread: &str, turn: &str, status: &str) -> Value {
    json!({"method": method, "params": {"threadId": thread, "turn": {"id": turn,
        "rootTurnId": "t1", "items": [], "status": status, "error": null}}})
}

fn is_task(state: State) -> impl Fn(&Emitted) -> bool {
    move |e| matches!(e.event.body(), Body::Task(_)) && e.event.header().state == state
}

// From Codex 0.171.0 a subagent's thread can be announced with the thread that started it
// (`parentThreadId`) and no item naming it: it is shown in the chat of its parent all the same.
#[tokio::test]
async fn a_thread_started_under_a_chats_thread_is_its_subagent() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    fake.say(
        json!({"method": "thread/started", "params": {"thread": {"id": "sub1",
        "parentThreadId": "th1"}}}),
    )
    .await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    // The item that names it comes after its turn has started: the task takes it as its subject.
    fake.say(started_by("a1", "sub1")).await;
    fake.say(json!({"method": "item/completed", "params": {"threadId": "sub1", "turnId": "st1",
        "item": {"type": "agentMessage", "id": "w1", "text": "found it", "phase": "final_answer"}}}))
        .await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    let events = until(&mut codex, is_task(State::Done)).await;
    let tasks: Vec<_> = (events.iter())
        .filter_map(|e| match e.event.body() {
            Body::Task(t) => Some((e.event.header().state, t.subject.clone())),
            _ => None,
        })
        .collect();
    let a1 = Some("a1".into());
    assert_eq!(tasks.first(), Some(&(State::Running, None)), "{tasks:?}");
    assert!(
        tasks.contains(&(State::Running, a1.clone())),
        "the open task is given its subject: {tasks:?}"
    );
    assert_eq!(tasks.last(), Some(&(State::Done, a1)), "{tasks:?}");
    for e in &events {
        let header = e.event.header();
        assert_eq!(e.chat, Some("c-1".into()));
        assert_eq!(header.session.as_ref().map(|s| s.as_str()), Some("th1"));
        assert_eq!(header.turn.as_ref().map(|t| t.as_str()), Some("t1"));
    }
    let said = events.iter().any(|e| e.event.header().text == "found it");
    assert!(said, "the subagent's words reach the chat");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event.body(), Body::Session(_))),
        "a subagent's thread is no session of the chat"
    );
    assert_eq!(codex.unrouted(), 0);
}

// Each subagent is one `task` item, its row, which each of its turns opens again, and everything
// else it does names that item, so the core shows it in the subagent's thread; a subagent started
// by another names that one's `task` item, and the outer one names none (D-121).
#[tokio::test]
async fn a_subagents_work_names_its_task_item_and_a_nested_ones_names_its_parent() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    let thread = |id: &str, parent: &str| {
        json!({"method": "thread/started", "params": {"thread": {"id": id,
            "parentThreadId": parent}}})
    };
    let words = |thread: &str, turn: &str, id: &str| {
        json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn,
            "item": {"type": "agentMessage", "id": id, "text": id, "phase": "final_answer"}}})
    };
    fake.say(thread("sub1", "th1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(words("sub1", "st1", "w1")).await;
    fake.say(thread("sub2", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub2", "st2", "inProgress"))
        .await;
    fake.say(words("sub2", "st2", "w2")).await;
    fake.say(sub_turn("turn/completed", "sub2", "st2", "completed"))
        .await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    // Given more work, the same subagent works again on the same row.
    fake.say(sub_turn("turn/started", "sub1", "st3", "inProgress"))
        .await;
    fake.say(words("sub1", "st3", "w3")).await;
    fake.say(sub_turn("turn/completed", "sub1", "st3", "completed"))
        .await;
    let mut events = until(&mut codex, |e| e.event.header().text == "w3").await;
    events.extend(until(&mut codex, is_task(State::Done)).await);
    let of = |e: &Emitted| {
        e.event
            .header()
            .subagent
            .as_ref()
            .map(|s| s.as_str().to_string())
    };
    let tasks: Vec<(String, Option<String>, State)> = (events.iter())
        .filter(|e| matches!(e.event.body(), Body::Task(_)))
        .map(|e| {
            (
                e.event.header().item.as_str().to_string(),
                of(e),
                e.event.header().state,
            )
        })
        .collect();
    let outer = "task:sub1".to_string();
    let inner = "task:sub2".to_string();
    let rows: std::collections::HashSet<&String> = tasks.iter().map(|t| &t.0).collect();
    assert_eq!(
        rows,
        std::collections::HashSet::from([&outer, &inner]),
        "{tasks:?}"
    );
    for (item, named, _) in &tasks {
        let wanted = (*item == inner).then(|| outer.clone());
        assert_eq!(*named, wanted, "{item} names the subagent that started it");
    }
    let outer_states: Vec<State> = (tasks.iter())
        .filter(|t| t.0 == outer)
        .map(|t| t.2)
        .collect();
    let opened = (outer_states.windows(2))
        .filter(|w| w[0] == State::Done && w[1] == State::Running)
        .count();
    assert_eq!(
        opened, 1,
        "its second turn opens the row again: {outer_states:?}"
    );
    assert_eq!(outer_states.last(), Some(&State::Done));
    for (said, by) in [("w1", &outer), ("w2", &inner), ("w3", &outer)] {
        let e = (events.iter()).find(|e| e.event.header().text == said);
        assert_eq!(
            e.and_then(of).as_ref(),
            Some(by),
            "{said} names its subagent"
        );
    }
    assert_eq!(codex.unrouted(), 0);
}

/// The parent's item that starts a subagent in `thread`, on Codex's newer runtime.
fn started_by(item: &str, thread: &str) -> Value {
    let started = json!({"type": "subAgentActivity", "id": item, "kind": "started",
        "agentThreadId": thread, "agentPath": "/root/a"});
    json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
        "item": started}})
}

fn stop_t1() -> Control {
    Control {
        request: "r1".into(),
        by: alice(),
        action: Action::Interrupt {
            turn: "t1".into(),
            subagent: None,
        },
    }
}

fn settles_r1(e: &Emitted) -> bool {
    e.settles.contains(&"r1".into())
}

/// A turn running with a subagent `sub1` running turn `st1` under it, and a Stop of the turn sent
/// and taken: the interrupts it sent, in order, unanswered.
async fn stopping_with_a_subagent() -> (Codex, Fake, Value, Value) {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    until(&mut codex, is_task(State::Running)).await;
    let driver = tokio::spawn(async move {
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let first = fake.hear().await;
    let second = fake.hear().await;
    assert_eq!(first["params"]["threadId"], "th1", "the parent first");
    assert_eq!(second["params"]["threadId"], "sub1");
    (driver.await.unwrap(), fake, first, second)
}

// Codex refusing to stop a subagent that then runs on: once the rest have ended the Stop is
// settled once, and as failed, by the refusal, not by the turn's end, which would look like it
// worked.
#[tokio::test]
async fn a_stop_codex_refuses_for_a_running_subagent_fails() {
    let (mut codex, mut fake, first, second) = stopping_with_a_subagent().await;
    fake.say(json!({"id": second["id"], "error": {"code": -32600, "message": "no"}}))
        .await;
    fake.say(json!({"id": first["id"], "result": {}})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    let events = until(&mut codex, settles_r1).await;
    let settler = events.last().unwrap();
    assert!(
        matches!(settler.event.body(), Body::Error(_)),
        "settled by the refusal: {settler:?}"
    );
    assert_eq!(settler.event.header().state, State::Failed);
    assert!(
        events.iter().any(is_turn(State::Cancelled)),
        "the turn ended first"
    );
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    let rest = until(&mut codex, is_task(State::Done)).await;
    assert!(!rest.iter().any(settles_r1), "settled once");
}

// Codex refusing to stop a subagent that ends anyway before the rest: the Stop is settled once,
// by the end of the last turn it waited for.
#[tokio::test]
async fn a_stop_codex_refuses_for_a_subagent_that_ends_waits_for_the_rest() {
    let (mut codex, mut fake, first, second) = stopping_with_a_subagent().await;
    fake.say(json!({"id": second["id"], "error": {"code": -32600, "message": "no"}}))
        .await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    fake.say(json!({"id": first["id"], "result": {}})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    let events = until(&mut codex, is_turn(State::Cancelled)).await;
    let settling: Vec<&Emitted> = events.iter().filter(|e| settles_r1(e)).collect();
    assert_eq!(settling.len(), 1, "settled once");
    assert!(matches!(settling[0].event.body(), Body::Turn(_)));
}

// A subagent whose turn has started, but whose start the driver has not read when the Stop
// comes, is stopped too once its start is read, and the Stop waits for it.
#[tokio::test]
async fn a_stop_also_stops_a_subagent_whose_start_was_still_unread() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    until(&mut codex, |e| matches!(e.event.body(), Body::Tool(_))).await;
    // Codex has started the subagent's turn; the driver has not read it yet.
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    let driver = tokio::spawn(async move {
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let first = fake.hear().await;
    assert_eq!(first["params"]["threadId"], "th1");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": first["id"], "result": {}})).await;
    let reading = tokio::spawn(async move {
        let events = until(&mut codex, is_task(State::Cancelled)).await;
        (codex, events)
    });
    let second = fake.hear().await;
    assert_eq!(second["method"], "turn/interrupt");
    assert_eq!(second["params"]["threadId"], "sub1");
    assert_eq!(second["params"]["turnId"], "st1");
    fake.say(json!({"id": second["id"], "result": {}})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let (_, events) = reading.await.unwrap();
    let settling: Vec<&Emitted> = events.iter().filter(|e| settles_r1(e)).collect();
    assert_eq!(settling.len(), 1, "settled once");
    assert!(
        matches!(settling[0].event.body(), Body::Task(_)),
        "settled by the last to end"
    );
}

// Each translator in a chat numbers the items it makes up from 0; two subagents' warnings and
// errors are still four items, not two.
#[tokio::test]
async fn two_subagents_warnings_and_errors_are_items_of_their_own() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(started_by("a2", "sub2")).await;
    for thread in ["sub1", "sub2"] {
        fake.say(json!({"method": "warning", "params": {"threadId": thread, "message": "w"}}))
            .await;
        fake.say(json!({"method": "error", "params": {"threadId": thread,
            "error": {"message": "e"}, "willRetry": false}}))
            .await;
    }
    let mut items = std::collections::HashSet::new();
    let mut count = 0;
    while count < 4 {
        let e = until(&mut codex, |e| {
            matches!(e.event.body(), Body::Notice(_) | Body::Error(_))
        })
        .await;
        items.insert(e.last().unwrap().event.header().item.as_str().to_string());
        count += 1;
    }
    assert_eq!(items.len(), 4, "{items:?}");
}

// Threads named by one item, which spoke before it, have what they said shown in the order it
// came, not thread by thread.
#[tokio::test]
async fn what_threads_said_before_they_were_named_keeps_its_order() {
    let (mut codex, mut fake) = running().await;
    let said = |thread: &str, id: &str| {
        json!({"method": "item/completed", "params": {"threadId": thread, "turnId": "x",
            "item": {"type": "agentMessage", "id": id, "text": id, "phase": "final_answer"}}})
    };
    fake.say(said("subB", "b1")).await;
    fake.say(said("subA", "a1")).await;
    fake.say(said("subB", "b2")).await;
    fake.say(said("subA", "a2")).await;
    let spawn = json!({"type": "collabAgentToolCall", "id": "c1", "tool": "spawnAgent",
        "status": "completed", "receiverThreadIds": ["subA", "subB"], "prompt": "look"});
    fake.say(
        json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
        "item": spawn}}),
    )
    .await;
    let mut words = Vec::new();
    while words.len() < 4 {
        let e = until(&mut codex, |e| matches!(e.event.body(), Body::Message(_))).await;
        words.push(e.last().unwrap().event.header().text.clone());
    }
    assert_eq!(words, ["b1", "a1", "b2", "a2"]);
}

// A chat's session replaced while a subagent of it runs: Codex does not stop the subagent with
// the session, so the driver does (D-117). A subagent the old one was still starting will name
// no thread a chat has, so a later request for a thread never seen is refused at once, not held
// until the driver starts again.
#[tokio::test]
async fn a_new_session_stops_the_old_ones_subagents() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    // The subagent starts one of its own, on Codex's older runtime, which names its thread only
    // when the item completes.
    let nested = json!({"type": "collabAgentToolCall", "id": "c9", "tool": "spawnAgent",
        "status": "inProgress", "receiverThreadIds": [], "prompt": "look"});
    fake.say(
        json!({"method": "item/started", "params": {"threadId": "sub1", "turnId": "st1",
        "item": nested}}),
    )
    .await;
    fake.say(turn("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    let fresh = Control {
        request: "r2".into(),
        by: alice(),
        action: Action::NewSession {
            chat: prompt("m-0", "").chat,
            session: Some("th1".into()),
        },
    };
    let driver = tokio::spawn(async move {
        codex.control(fresh).await.unwrap();
        codex
    });
    let start = fake.hear().await;
    assert_eq!(start["method"], "thread/start");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": start["id"], "result": {"thread": {"id": "th2"}, "model": "m1"}}))
        .await;
    let reading = tokio::spawn(async move {
        let events = until(&mut codex, |_| false).await;
        (codex, events)
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["method"], "turn/interrupt");
    assert_eq!(interrupt["params"]["threadId"], "sub1");
    assert_eq!(interrupt["params"]["turnId"], "st1");
    fake.say(json!({"id": 12, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th-other", "turnId": "t9", "itemId": "c", "command": "ls"}})).await;
    let reply = reply_to(&mut fake, 12).await;
    reading.abort();
    let reply = reply.expect("a request for a thread never seen was held after the session went");
    assert_eq!(reply["error"], no_chat_has("th-other"));
}

/// The driver's reply to Codex's request `id`, if it wrote one within half a second.
async fn reply_to(fake: &mut Fake, id: i64) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    while let Ok(Some(message)) = tokio::time::timeout_at(deadline, fake.heard.recv()).await {
        if message["id"] == id && message.get("method").is_none() {
            return Some(message);
        }
    }
    None
}

/// What the driver wrote up to the moment it had handled every line said before this: a request
/// of a kind it has no rule for, in the chat's own thread, is refused as it is read, and the
/// driver reads in order. Without the refusal itself.
async fn written_so_far(fake: &mut Fake) -> Vec<Value> {
    fake.say(json!({"id": 999, "method": "item/something/new", "params": {"threadId": "th1", "turnId": "t1"}}))
        .await;
    let mut written = Vec::new();
    loop {
        let message = fake.hear().await;
        if message["id"] == 999 && message.get("method").is_none() {
            return written;
        }
        written.push(message);
    }
}

/// [`written_so_far`], with the driver read meanwhile by the test itself: what it wrote, and the
/// events it made.
async fn read_so_far(codex: &mut Codex, fake: &mut Fake) -> (Vec<Value>, Vec<Emitted>) {
    fake.say(json!({"id": 999, "method": "item/something/new", "params": {"threadId": "th1", "turnId": "t1"}}))
        .await;
    let (mut written, mut events) = (Vec::new(), Vec::new());
    loop {
        tokio::select! {
            event = codex.next_event() => {
                events.extend(event.and_then(Output::into_event));
            }
            message = fake.hear() => {
                if message["id"] == 999 && message.get("method").is_none() {
                    return (written, events);
                }
                written.push(message);
            }
        }
    }
}

/// Whether the driver replied to Codex's request `id` among `written`.
fn replied(written: &[Value], id: i64) -> bool {
    (written.iter()).any(|m| m["id"] == id && m.get("method").is_none())
}

/// The error a request for a thread no chat has is refused with.
fn no_chat_has(thread: &str) -> Value {
    json!({"code": -32602, "message": "Invalid params", "data": {"threadId": thread}})
}

/// Codex waits for a reply to each request it makes, and treats an error as a refusal (an approval
/// denied, a question with no answers), so one no chat is asked about is refused at once, as a
/// call of a tool the driver does not have is. Found by the `DriverTransport` model
/// (`formal/tla`, case `codex-stray`): an approval for a thread no chat has was counted as
/// unrouted and never answered.
#[tokio::test]
async fn a_request_for_a_thread_no_chat_has_is_answered() {
    let (mut codex, mut fake) = running().await;
    let reading = tokio::spawn(async move {
        until(&mut codex, is_turn(State::Done)).await;
        codex
    });
    fake.say(json!({"id": 5, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th-other", "turnId": "t9", "itemId": "c", "command": "ls", "availableDecisions": ["accept", "cancel"]}})).await;
    let reply = reply_to(&mut fake, 5).await;
    let reply = reply.expect("the request for a thread no chat has was never answered");
    assert_eq!(reply["error"], no_chat_has("th-other"));
    fake.say(turn("turn/completed", "completed")).await;
    let codex = reading.await.unwrap();
    assert_eq!(codex.unrouted(), 1);
}

/// A request for a thread the chat has left, when its session was replaced, is refused at once
/// too: nothing will name it again.
#[tokio::test]
async fn a_request_for_a_thread_the_chat_left_is_answered() {
    let (mut codex, mut fake) = running().await;
    fake.say(turn("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    let fresh = Control {
        request: "r2".into(),
        by: alice(),
        action: Action::NewSession {
            chat: prompt("m-0", "").chat,
            session: Some("th1".into()),
        },
    };
    let driver = tokio::spawn(async move {
        codex.control(fresh).await.unwrap();
        codex
    });
    let start = fake.hear().await;
    assert_eq!(start["method"], "thread/start");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": start["id"], "result": {"thread": {"id": "th2"}, "model": "m1"}}))
        .await;
    let reading = tokio::spawn(async move { until(&mut codex, |_| false).await });
    fake.say(json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th1", "turnId": "t1", "itemId": "c", "command": "ls"}})).await;
    let reply = reply_to(&mut fake, 7).await;
    reading.abort();
    let reply = reply.expect("the request for the thread the chat left was never answered");
    assert_eq!(reply["error"], no_chat_has("th1"));
}

/// While a subagent is being started (Codex's older runtime names its thread only when the
/// `spawnAgent` item completes), a request for a thread not known yet is held: it may be the
/// subagent's. Once the spawn is done, the subagent's request is the chat's, and one for a thread
/// still unknown is refused.
#[tokio::test]
async fn a_request_held_while_a_subagent_starts_is_answered_once_it_has() {
    let (mut codex, mut fake) = running().await;
    let (shown, mut asked) = mpsc::unbounded_channel();
    let reading = tokio::spawn(async move {
        until(&mut codex, |e| {
            let waits = matches!(e.event.body(), Body::Approval(_))
                && e.event.header().state == State::Waiting;
            if waits {
                shown
                    .send(e.event.header().item.as_str().to_string())
                    .unwrap();
            }
            false
        })
        .await
    });
    let spawn = |status: &str, threads: Value| {
        let item = json!({"type": "collabAgentToolCall", "id": "c1", "tool": "spawnAgent",
            "status": status, "receiverThreadIds": threads, "prompt": "look"});
        let method = if status == "completed" {
            "item/completed"
        } else {
            "item/started"
        };
        json!({"method": method, "params": {"threadId": "th1", "turnId": "t1", "item": item}})
    };
    fake.say(spawn("inProgress", json!([]))).await;
    let asks = |id: i64, thread: &str| json!({"id": id, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread, "turnId": "st1", "itemId": "c", "command": "ls"}});
    fake.say(asks(8, "subA")).await;
    fake.say(asks(9, "th-other")).await;
    let written = written_so_far(&mut fake).await;
    assert!(!replied(&written, 9), "held while the spawn is under way");
    fake.say(spawn("completed", json!(["subA"]))).await;
    let reply = reply_to(&mut fake, 9).await;
    let reply = reply.expect("the request still for no chat was never answered");
    assert_eq!(reply["error"], no_chat_has("th-other"));
    let item = asked
        .recv()
        .await
        .expect("the subagent's request waits in the chat");
    assert_eq!(item, "approval:st1:8");
    assert!(asked.try_recv().is_err(), "and only it");
    reading.abort();
}

/// A request held while a subagent starts, which Codex then says is resolved, needs no reply:
/// Codex waits for it no longer. It is not refused once the spawn is done.
#[tokio::test]
async fn a_held_request_codex_resolves_is_not_refused() {
    let (mut codex, mut fake) = running().await;
    let reading = tokio::spawn(async move { until(&mut codex, |_| false).await });
    let spawn = |method: &str, status: &str| {
        let item = json!({"type": "collabAgentToolCall", "id": "c1", "tool": "spawnAgent",
            "status": status, "receiverThreadIds": ["subA"], "prompt": "look"});
        json!({"method": method, "params": {"threadId": "th1", "turnId": "t1", "item": item}})
    };
    fake.say(spawn("item/started", "inProgress")).await;
    fake.say(json!({"id": 9, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th-other", "turnId": "t9", "itemId": "c", "command": "ls"}})).await;
    fake.say(json!({"method": "serverRequest/resolved", "params": {"threadId": "th-other", "requestId": 9}}))
        .await;
    fake.say(spawn("item/completed", "completed")).await;
    let written = written_so_far(&mut fake).await;
    reading.abort();
    assert!(
        !replied(&written, 9),
        "a resolved request was refused: {written:?}"
    );
}

/// The error a request the driver cannot show is refused with.
fn cannot_show() -> Value {
    json!({"code": -32602, "message": "Invalid params"})
}

/// A question the driver cannot show, such as one with two questions of one id, is refused at
/// once, as a form the chat cannot show is declined. Found by the `DriverTransport` model
/// (`formal/tla`, case `codex-unshown`): the driver left it unanswered, and the turn waited for
/// it until someone interrupted.
#[tokio::test]
async fn a_question_the_driver_cannot_show_is_answered() {
    let (mut codex, mut fake) = running().await;
    let reading = tokio::spawn(async move { until(&mut codex, is_turn(State::Done)).await });
    fake.say(json!({"id": 6, "method": "item/tool/requestUserInput", "params": {"threadId": "th1", "turnId": "t1", "itemId": "call1", "questions": [
        {"id": "q", "header": "One", "question": "First?", "isOther": true, "isSecret": false, "options": []},
        {"id": "q", "header": "Two", "question": "Second?", "isOther": true, "isSecret": false, "options": []}]}})).await;
    let reply = reply_to(&mut fake, 6).await;
    let reply = reply.expect("the question the driver cannot show was never answered");
    assert_eq!(reply["error"], cannot_show());
    fake.say(turn("turn/completed", "completed")).await;
    reading.await.unwrap();
}

/// So is an approval whose params the driver cannot read, and a request of a kind it has no rule
/// for, as an unknown method.
#[tokio::test]
async fn a_request_the_driver_cannot_read_is_answered() {
    let (mut codex, mut fake) = running().await;
    let reading = tokio::spawn(async move { until(&mut codex, is_turn(State::Done)).await });
    fake.say(json!({"id": 10, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th1", "turnId": "t1", "itemId": "c", "command": ["not", "text"]}})).await;
    let reply = reply_to(&mut fake, 10).await;
    let reply = reply.expect("the approval the driver cannot read was never answered");
    assert_eq!(reply["error"], cannot_show());
    fake.say(json!({"id": 11, "method": "item/something/new", "params": {"threadId": "th1", "turnId": "t1"}})).await;
    let reply = reply_to(&mut fake, 11).await;
    let reply = reply.expect("the request of an unknown kind was never answered");
    assert_eq!(
        reply["error"],
        json!({"code": -32601, "message": "Method not found"})
    );
    fake.say(turn("turn/completed", "completed")).await;
    reading.await.unwrap();
}

/// Events until one matches, or none if none comes in a few seconds.
async fn within(codex: &mut Codex, done: impl Fn(&Emitted) -> bool) -> Option<Vec<Emitted>> {
    let wait = std::time::Duration::from_secs(3);
    tokio::time::timeout(wait, until(codex, done)).await.ok()
}

fn stop_of(request: &str, turn: &str) -> Control {
    Control {
        request: request.into(),
        by: alice(),
        action: Action::Interrupt {
            turn: turn.into(),
            subagent: None,
        },
    }
}

/// What the driver wrote that is not yet read, without waiting for more.
fn written(fake: &mut Fake) -> Vec<Value> {
    std::iter::from_fn(|| fake.heard.try_recv().ok()).collect()
}

/// A turn running with subagent `sub1` running turn `st1` under it, then the turn ended: the
/// subagent outlives it.
async fn outliving() -> (Codex, Fake) {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    fake.say(turn("turn/completed", "completed")).await;
    until(&mut codex, is_turn(State::Done)).await;
    (codex, fake)
}

// A session being resumed can speak before Codex's reply to the resume: what it says is kept, and
// shown once the reply makes it the chat's.
#[tokio::test]
async fn what_a_resumed_session_says_before_its_reply_is_kept() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        let mut again = prompt("m-1", "where were we");
        again.session = Some("th0".into());
        codex.prompt(again).await.unwrap();
        codex
    });
    let resume = fake.hear().await;
    assert_eq!(resume["method"], "thread/resume");
    fake.say(
        json!({"method": "thread/settings/updated", "params": {"threadId": "th0",
        "threadSettings": {"model": "m9"}}}),
    )
    .await;
    fake.say(json!({"id": resume["id"], "result": {"thread": {"id": "th0"}}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    let mut codex = driver.await.unwrap();
    let shows_m9 = |e: &Emitted| match e.event.body() {
        Body::Session(s) => {
            (s.settings.iter()).any(|x| x.id == "model" && x.value.as_deref() == Some("m9"))
        }
        _ => false,
    };
    assert!(
        within(&mut codex, shows_m9).await.is_some(),
        "what the session said first is shown"
    );
    assert_eq!(codex.unrouted(), 0);
}

// A request a resumed session makes before the reply to the resume, which Codex then says is
// resolved, waits for nobody: once the reply makes the session the chat's it is shown, with its
// native message, as cancelled and never as waiting, and it is neither answered nor refused
// (#142, D-008).
#[tokio::test]
async fn a_request_resolved_before_a_resume_replies_is_shown_closed() {
    let (mut codex, mut fake) = connect().await;
    let driver = tokio::spawn(async move {
        let mut again = prompt("m-1", "where were we");
        again.session = Some("th0".into());
        codex.prompt(again).await.unwrap();
        codex
    });
    let resume = fake.hear().await;
    assert_eq!(resume["method"], "thread/resume");
    fake.say(json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": "th0", "turnId": "t0", "itemId": "c", "command": "ls"}})).await;
    fake.say(
        json!({"method": "serverRequest/resolved", "params": {"threadId": "th0", "requestId": 7}}),
    )
    .await;
    fake.say(json!({"id": resume["id"], "result": {"thread": {"id": "th0"}}}))
        .await;
    fake.answer("turn/start", json!({"turn": {"id": "t1"}}))
        .await;
    let mut codex = driver.await.unwrap();
    fake.say(
        json!({"method": "thread/settings/updated", "params": {"threadId": "th0",
        "threadSettings": {"model": "m9"}}}),
    )
    .await;
    let shows_m9 = |e: &Emitted| match e.event.body() {
        Body::Session(s) => {
            (s.settings.iter()).any(|x| x.id == "model" && x.value.as_deref() == Some("m9"))
        }
        _ => false,
    };
    let events = within(&mut codex, shows_m9).await.expect("the marker");
    let approvals: Vec<&Emitted> = (events.iter())
        .filter(|e| matches!(e.event.body(), Body::Approval(_)))
        .collect();
    assert_eq!(approvals.len(), 1, "shown once: {approvals:?}");
    let shown = &approvals[0].event;
    assert_eq!(shown.header().state, State::Cancelled, "{shown:?}");
    let native = shown.native().expect("its native message");
    let payload: Value = serde_json::from_str(native.payload.get()).unwrap();
    assert_eq!(payload["command"], "ls", "{native:?}");
    assert!(
        !replied(&written(&mut fake), 7),
        "a resolved request was answered"
    );
}

// Two Stops under way when a subagent's turn starts: the turn and the subagent are each
// interrupted once, and each Stop waits for both, so neither is settled while the subagent runs.
#[tokio::test]
async fn every_stop_under_way_waits_for_a_subagent_that_starts_meanwhile() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    until(&mut codex, |e| matches!(e.event.body(), Body::Tool(_))).await;
    let driver = tokio::spawn(async move {
        codex.control(stop_of("r1", "t1")).await.unwrap();
        codex
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["params"]["threadId"], "th1");
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    let mut codex = driver.await.unwrap();
    codex.control(stop_of("r2", "t1")).await.unwrap(); // it joins the interrupt of t1
    let (more, _) = read_so_far(&mut codex, &mut fake).await;
    assert!(
        !more.iter().any(|m| m["method"] == "turn/interrupt"),
        "t1 is interrupted once: {more:?}"
    );
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    let reading = tokio::spawn(async move {
        let events = until(&mut codex, is_task(State::Cancelled)).await;
        (codex, events)
    });
    let late = fake.hear().await;
    assert_eq!(late["method"], "turn/interrupt");
    assert_eq!(late["params"]["threadId"], "sub1");
    fake.say(json!({"id": late["id"], "result": {}})).await;
    fake.say(turn("turn/completed", "interrupted")).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let (_, events) = reading.await.unwrap();
    for request in ["r1", "r2"] {
        let settling: Vec<&Emitted> = (events.iter())
            .filter(|e| e.settles.contains(&request.into()))
            .collect();
        assert_eq!(settling.len(), 1, "{request} settled once");
        assert!(
            matches!(settling[0].event.body(), Body::Task(_)),
            "{request} settled by the subagent's end, the last"
        );
    }
    let again = written(&mut fake);
    assert!(
        !again.iter().any(|m| m["method"] == "turn/interrupt"),
        "the subagent is interrupted once: {again:?}"
    );
}

/// A Stop of `t1` sent while subagent `sub1` outlives it, its interrupt written and not answered,
/// and then the chat's session replaced: what Codex says next of that interrupt and that turn.
async fn new_session_during_a_stop() -> (Codex, Fake, Value) {
    let (codex, mut fake) = outliving().await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["params"]["threadId"], "sub1");
    let codex = driver.await.unwrap();
    let fresh = Control {
        request: "r2".into(),
        by: alice(),
        action: Action::NewSession {
            chat: prompt("m-0", "").chat,
            session: Some("th1".into()),
        },
    };
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(fresh).await.unwrap();
        codex
    });
    let start = fake.hear().await;
    assert_eq!(start["method"], "thread/start");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": start["id"], "result": {"thread": {"id": "th2"}, "model": "m1"}}))
        .await;
    let (more, events) = read_so_far(&mut codex, &mut fake).await;
    assert!(
        !more.iter().any(|m| m["method"] == "turn/interrupt"),
        "the subagent is not interrupted again: {more:?}"
    );
    assert!(
        !events.iter().any(settles_r1),
        "settled before Codex said anything of the interrupt: {events:?}"
    );
    (codex, fake, interrupt)
}

// A new session while a Stop waits for a subagent that outlived its turn: the Stop is settled by
// what Codex then says of the subagent, its turn's end, not by the driver letting it go.
#[tokio::test]
async fn a_new_session_during_a_stop_of_a_subagent_settles_it_by_its_end() {
    let (mut codex, mut fake, interrupt) = new_session_during_a_stop().await;
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let events = within(&mut codex, settles_r1).await;
    let events = events.expect("the Stop is settled");
    let settling: Vec<&Emitted> = events.iter().filter(|e| settles_r1(e)).collect();
    assert_eq!(settling.len(), 1, "settled once");
    assert!(
        matches!(settling[0].event.body(), Body::Task(_)),
        "{settling:?}"
    );
    assert_eq!(settling[0].event.header().state, State::Cancelled);
}

// The end of an older turn, read late while `t1` runs for `m-1`, is that turn's: it does not take
// `m-1` from `t1`, nor settle a Stop of `t1`, and `t1`'s own end still carries `m-1` (#143).
#[tokio::test]
async fn a_late_end_of_an_older_turn_keeps_the_running_turns_prompts() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    let driver = tokio::spawn(async move {
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["method"], "turn/interrupt");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    let old = json!({"method": "turn/completed", "params": {"threadId": "th1", "turn": {"id": "t0",
        "items": [], "status": "completed", "error": null}}});
    fake.say(old).await;
    let events = until(&mut codex, is_turn(State::Done)).await;
    let late = events.last().unwrap();
    assert_eq!(
        late.event.header().turn.as_ref().map(|t| t.as_str()),
        Some("t0")
    );
    assert!(late.prompts.is_empty(), "{:?}", late.prompts);
    assert!(
        !events.iter().any(settles_r1),
        "settled by another turn's end"
    );
    fake.say(turn("turn/completed", "interrupted")).await;
    let events = until(&mut codex, is_turn(State::Cancelled)).await;
    let end = events.last().unwrap();
    assert_eq!(
        end.event.header().turn.as_ref().map(|t| t.as_str()),
        Some("t1")
    );
    assert_eq!(end.prompts, ["m-1".into()]);
    assert!(settles_r1(end), "the Stop is settled by its turn's end");
}

// The end of an older turn of that subagent, read late, does not settle the Stop: only the end of
// the turn it stops does (#143).
#[tokio::test]
async fn a_late_end_of_a_subagents_older_turn_does_not_settle_a_stop() {
    let (mut codex, mut fake, interrupt) = new_session_during_a_stop().await;
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    fake.say(sub_turn("turn/completed", "sub1", "st0", "completed"))
        .await;
    assert!(
        within(&mut codex, settles_r1).await.is_none(),
        "settled by the end of another turn"
    );
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let events = within(&mut codex, settles_r1).await;
    let events = events.expect("the Stop is settled by its turn's end");
    let settling = events.last().unwrap();
    assert_eq!(settling.event.header().state, State::Cancelled);
}

// A Stop of a subagent's turn `st1` that is under way when the subagent's next turn `st2` starts,
// before `st1`'s end is read: it waits for both, and `st1`'s end, read late, counts for `st1`, so
// the Stop is settled by `st2`'s and not left waiting for an end already read (#143).
#[tokio::test]
async fn a_stop_of_a_subagents_turn_settles_when_its_end_comes_after_the_next_start() {
    let (codex, mut fake) = outliving().await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let first = fake.hear().await;
    assert_eq!(first["params"]["turnId"], "st1");
    let mut codex = driver.await.unwrap();
    fake.say(json!({"id": first["id"], "result": {}})).await;
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    let (more, _) = read_so_far(&mut codex, &mut fake).await;
    let second = (more.iter()).find(|m| m["method"] == "turn/interrupt");
    let second = second
        .expect("the subagent's next turn is stopped too")
        .clone();
    assert_eq!(second["params"]["turnId"], "st2", "{second}");
    fake.say(json!({"id": second["id"], "result": {}})).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    assert!(
        within(&mut codex, settles_r1).await.is_none(),
        "settled while st2 runs"
    );
    fake.say(sub_turn("turn/completed", "sub1", "st2", "interrupted"))
        .await;
    let events = within(&mut codex, settles_r1).await;
    let events = events.expect("the Stop is settled once both turns have ended");
    assert_eq!(
        events.last().unwrap().event.header().state,
        State::Cancelled
    );
}

// And when Codex refuses to stop it, the Stop failed, though the driver let the subagent go.
#[tokio::test]
async fn a_new_session_during_a_stop_codex_refuses_leaves_it_failed() {
    let (mut codex, mut fake, interrupt) = new_session_during_a_stop().await;
    fake.say(json!({"id": interrupt["id"], "error": {"code": -32600, "message": "no"}}))
        .await;
    let events = within(&mut codex, settles_r1).await;
    let events = events.expect("the Stop is settled");
    let settler = events.last().unwrap();
    assert!(
        matches!(settler.event.body(), Body::Error(_)),
        "{settler:?}"
    );
    assert_eq!(settler.event.header().state, State::Failed);
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    let more = within(&mut codex, settles_r1).await;
    assert!(more.is_none(), "settled once");
}

// Another Stop for that subagent, as the owner's second one when Codex ignored the first (D-247). It
// joins the first, whether it is for the whole turn or for the subagent alone. Catches one refused as
// having nothing to stop, since the chat has left that session, and one that asks Codex again.
#[tokio::test]
async fn a_second_stop_after_a_new_session_joins_the_first() {
    for second in [stop_of("r3", "t1"), stop_one("r3", "task:sub1")] {
        let (mut codex, mut fake, _) = new_session_during_a_stop().await;
        codex.control(second).await.unwrap();
        let (more, events) = read_so_far(&mut codex, &mut fake).await;
        assert_eq!(interrupted(&more), [], "interrupted once");
        assert!(events.iter().all(|e| e.settles.is_empty()), "{events:?}");
        fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
            .await;
        let events = within(&mut codex, settles_r1).await;
        let events = events.expect("the subagent's end settles them");
        assert_eq!(events.last().unwrap().settles, ["r1".into(), "r3".into()]);
    }
}

// A second Stop of a turn whose interrupt is already written joins it: one interrupt, and both
// Stops settled once, by the turn's end.
#[tokio::test]
async fn a_second_stop_joins_the_interrupt_already_written() {
    let (codex, mut fake) = outliving().await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(stop_t1()).await.unwrap();
        codex
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["params"]["threadId"], "sub1");
    let mut codex = driver.await.unwrap();
    codex.control(stop_of("r2", "t1")).await.unwrap();
    let (more, _) = read_so_far(&mut codex, &mut fake).await;
    assert!(
        !more.iter().any(|m| m["method"] == "turn/interrupt"),
        "the second Stop sent another interrupt: {more:?}"
    );
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let events = within(&mut codex, is_task(State::Cancelled)).await;
    let events = events.expect("the subagent's turn ends");
    for request in ["r1", "r2"] {
        let settling: Vec<&Emitted> = (events.iter())
            .filter(|e| e.settles.contains(&request.into()))
            .collect();
        assert_eq!(settling.len(), 1, "{request} settled once");
        assert!(matches!(settling[0].event.body(), Body::Task(_)));
    }
}

// So does one that comes while Codex has yet to read that interrupt: here the driver's own, of a
// subagent's turn that started after the first Stop.
#[tokio::test]
async fn a_second_stop_joins_an_interrupt_still_to_be_written() {
    let (codex, fake, writer) = breakable().await;
    let (mut codex, mut fake) = running_on(codex, fake).await;
    fake.say(started_by("a1", "sub1")).await;
    until(&mut codex, |e| matches!(e.event.body(), Body::Tool(_))).await;
    codex.control(stop_t1()).await.unwrap();
    writer.store(SLOW_FLUSH, std::sync::atomic::Ordering::SeqCst);
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    until(&mut codex, is_task(State::Running)).await;
    writer.store(WHOLE, std::sync::atomic::Ordering::SeqCst);
    codex.control(stop_of("r2", "t1")).await.unwrap();
    let (sent, _) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(
        interrupted(&sent),
        [("sub1".into(), "st1".into()), ("th1".into(), "t1".into())],
        "each once: {sent:?}"
    );
}

// A Stop of the chat's next turn does not stop a subagent left working by the turn before: it is
// under that turn, not this one (D-117).
#[tokio::test]
async fn a_stop_leaves_a_subagent_of_an_earlier_turn_alone() {
    let (codex, mut fake) = outliving().await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.prompt(prompt("m-2", "next")).await.unwrap();
        codex
    });
    fake.answer("turn/start", json!({"turn": {"id": "t2"}}))
        .await;
    let mut codex = driver.await.unwrap();
    let t2 = |method: &str, status: &str| {
        json!({"method": method, "params": {"threadId": "th1",
        "turn": {"id": "t2", "items": [], "status": status, "error": null}}})
    };
    fake.say(t2("turn/started", "inProgress")).await;
    until(&mut codex, is_turn(State::Running)).await;
    let driver = tokio::spawn(async move {
        codex.control(stop_of("r3", "t2")).await.unwrap();
        codex
    });
    let interrupt = fake.hear().await;
    assert_eq!(interrupt["params"]["threadId"], "th1");
    assert_eq!(interrupt["params"]["turnId"], "t2");
    fake.say(json!({"id": interrupt["id"], "result": {}})).await;
    let mut codex = driver.await.unwrap();
    fake.say(t2("turn/completed", "interrupted")).await;
    let settled = within(&mut codex, |e| e.settles.contains(&"r3".into())).await;
    let events = settled.expect("settled by the turn's end");
    assert!(matches!(events.last().unwrap().event.body(), Body::Turn(_)));
    let more = written(&mut fake);
    assert!(
        !more.iter().any(|m| m["params"]["threadId"] == "sub1"),
        "the earlier turn's subagent is left alone: {more:?}"
    );
}

// What the parent's thread says of a subagent after the parent's turn has ended (recorded in
// `subagent_interrupt`) is shown under the turn it names, not under none.
#[tokio::test]
async fn a_subagents_end_after_its_parents_turn_keeps_that_turn() {
    let (mut codex, mut fake) = outliving().await;
    let ended = json!({"type": "subAgentActivity", "id": "a2", "kind": "completed",
        "agentThreadId": "sub1", "agentPath": "/root/a"});
    fake.say(
        json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
        "item": ended}}),
    )
    .await;
    let events = until(&mut codex, |e| e.event.header().item.as_str() == "a2").await;
    let header = events.last().unwrap().event.header();
    assert_eq!(header.turn.as_ref().map(|t| t.as_str()), Some("t1"));
}

// Work given to a subagent while its turn runs is for its next turn: the running turn's words
// still name what it is working for.
#[tokio::test]
async fn work_given_during_a_subagents_turn_is_for_its_next() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    let more = json!({"type": "subAgentActivity", "id": "a2", "kind": "interacted",
        "agentThreadId": "sub1", "agentPath": "/root/a"});
    fake.say(
        json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
        "item": more}}),
    )
    .await;
    fake.say(
        json!({"method": "item/completed", "params": {"threadId": "sub1", "turnId": "st1",
        "item": {"type": "agentMessage", "id": "w1", "text": "first", "phase": "final_answer"}}}),
    )
    .await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    let mut events = until(&mut codex, is_task(State::Done)).await;
    let first = events.last().unwrap().clone();
    events.extend(until(&mut codex, is_task(State::Running)).await);
    let parent = (events.iter()).find_map(|e| match e.event.body() {
        Body::Message(m) if e.event.header().item.as_str() == "w1" => Some(m.parent.clone()),
        _ => None,
    });
    assert_eq!(parent, Some(Some("a1".into())), "the running turn's words");
    // The subagent's one task item, its row: its first turn worked for a1, its next for a2.
    let subject = |e: &Emitted| match e.event.body() {
        Body::Task(t) => (
            e.event.header().item.as_str().to_string(),
            t.subject.clone(),
        ),
        _ => panic!("a task"),
    };
    let task = "task:sub1".to_string();
    assert_eq!(subject(&first), (task.clone(), Some("a1".into())));
    assert_eq!(subject(events.last().unwrap()), (task, Some("a2".into())));
}

// Work given after a subagent's turn has ended replaces work given while it ran: the next turn
// works for the newest.
#[tokio::test]
async fn the_newest_work_given_is_the_next_turns() {
    let (mut codex, mut fake) = running().await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    let more = |id: &str| {
        let item = json!({"type": "subAgentActivity", "id": id, "kind": "interacted",
            "agentThreadId": "sub1", "agentPath": "/root/a"});
        json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
            "item": item}})
    };
    fake.say(more("a2")).await; // while st1 runs
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    fake.say(more("a3")).await; // after it ended
    fake.say(started_by("a1", "sub1")).await; // the first item again
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    until(&mut codex, is_task(State::Done)).await;
    let events = until(&mut codex, is_task(State::Running)).await;
    let Body::Task(task) = events.last().unwrap().event.body() else {
        panic!("a task");
    };
    assert_eq!(
        events.last().unwrap().event.header().item.as_str(),
        "task:sub1"
    );
    assert_eq!(task.subject, Some("a3".into()));
}

// A tool for subagents that failed, or was stopped, is not titled as having worked.
#[tokio::test]
async fn a_failed_spawn_is_not_shown_as_started() {
    let (mut codex, mut fake) = running().await;
    for (id, status, state, title) in [
        ("c1", "failed", State::Failed, "A subagent tool failed"),
        (
            "c2",
            "interrupted",
            State::Cancelled,
            "A subagent tool was stopped",
        ),
    ] {
        let spawn = json!({"type": "collabAgentToolCall", "id": id, "tool": "spawnAgent",
            "status": status, "receiverThreadIds": [], "prompt": "look"});
        fake.say(
            json!({"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1",
            "item": spawn}}),
        )
        .await;
        let events = until(&mut codex, |e| e.event.header().item.as_str() == id).await;
        let header = events.last().unwrap().event.header();
        assert_eq!(header.state, state, "{status}");
        assert_eq!(header.title, title, "{status}");
    }
}

/// A subagent's turn ending with `error` as its error message.
fn sub_turn_failed(thread: &str, turn: &str, error: &str) -> Value {
    json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn,
        "rootTurnId": "t1", "items": [], "status": "failed", "error": {"message": error}}}})
}

/// The subagent's row as its last event in `events` shows it: its state and text.
fn row_of(events: &[Emitted]) -> (State, String) {
    let row = (events.iter().rev())
        .find(|e| matches!(e.event.body(), Body::Task(_)))
        .expect("the row");
    let header = row.event.header();
    (header.state, header.text.clone())
}

// The subagent's row shows its latest turn (D-142): `st2` started and finished before the end of
// `st1`, interrupted, is read. That late end leaves the row finished, as `st2` left it, and is
// still shown on the row, so a Stop waiting for `st1` is settled by it.
#[tokio::test]
async fn a_late_end_of_a_subagents_earlier_turn_leaves_its_later_finish() {
    let (mut codex, mut fake) = outliving().await;
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    fake.say(sub_turn("turn/completed", "sub1", "st2", "completed"))
        .await;
    until(&mut codex, is_task(State::Done)).await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    assert!(
        (events.iter()).any(|e| matches!(e.event.body(), Body::Task(_))),
        "the late end is shown on the row"
    );
    assert_eq!(row_of(&events).0, State::Done, "{events:?}");
}

// A late failure of an earlier turn of the subagent's, read while its next turn runs, leaves the
// row working, and says on it that the earlier turn failed, with its error, which the row keeps
// when the next turn ends.
#[tokio::test]
async fn a_late_failure_of_a_subagents_earlier_turn_is_shown_on_its_row() {
    let (mut codex, mut fake) = outliving().await;
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    fake.say(sub_turn_failed("sub1", "st1", "the disk is full"))
        .await;
    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    let (state, text) = row_of(&events);
    assert_eq!(state, State::Running, "the next turn runs");
    assert!(text.contains("the disk is full"), "{text}");
    fake.say(sub_turn("turn/completed", "sub1", "st2", "completed"))
        .await;
    let events = until(&mut codex, is_task(State::Done)).await;
    let (_, text) = row_of(&events);
    assert!(text.contains("the disk is full"), "kept: {text}");
}

// A subject given after the subagent's latest turn started survives the late end of an earlier
// turn: the late end changes only what the row says of that turn. Here `st2` starts before the
// item that names the subagent, which fills in its subject and description, and `st1`'s failure
// is read after.
#[tokio::test]
async fn a_late_end_keeps_the_subject_given_while_the_next_turn_runs() {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    fake.say(
        json!({"method": "thread/started", "params": {"thread": {"id": "sub1",
        "parentThreadId": "th1"}}}),
    )
    .await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    fake.say(sub_turn("turn/started", "sub1", "st2", "inProgress"))
        .await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn_failed("sub1", "st1", "the disk is full"))
        .await;
    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    let row = (events.iter().rev())
        .find(|e| matches!(e.event.body(), Body::Task(_)))
        .expect("the row");
    let Body::Task(task) = row.event.body() else {
        unreachable!()
    };
    assert_eq!(task.subject, Some("a1".into()), "the subject survives");
    let (state, text) = row_of(&events);
    assert_eq!(state, State::Running, "the next turn runs");
    assert!(text.contains("/root/a"), "the description survives: {text}");
    assert!(text.contains("the disk is full"), "{text}");
}

/// A Stop of the subagent whose `task` item is `task`, under turn `t1`.
fn stop_one(request: &str, task: &str) -> Control {
    Control {
        request: request.into(),
        by: alice(),
        action: Action::Interrupt {
            turn: "t1".into(),
            subagent: Some(task.into()),
        },
    }
}

/// The turns of `written` that were interrupted: each one's thread and turn.
fn interrupted(written: &[Value]) -> Vec<(String, String)> {
    let mut stopped: Vec<(String, String)> = (written.iter())
        .filter(|m| m["method"] == "turn/interrupt")
        .map(|m| {
            let p = &m["params"];
            (
                p["threadId"].as_str().unwrap().into(),
                p["turnId"].as_str().unwrap().into(),
            )
        })
        .collect();
    stopped.sort();
    stopped
}

/// A turn running with subagents `sub1` and `sub2` running under it, and `sub3`, which `sub1`
/// started, running too.
async fn three_subagents() -> (Codex, Fake) {
    let (mut codex, mut fake) = running().await;
    until(&mut codex, is_turn(State::Running)).await;
    fake.say(started_by("a1", "sub1")).await;
    fake.say(sub_turn("turn/started", "sub1", "st1", "inProgress"))
        .await;
    fake.say(started_by("a2", "sub2")).await;
    fake.say(sub_turn("turn/started", "sub2", "st2", "inProgress"))
        .await;
    fake.say(
        json!({"method": "thread/started", "params": {"thread": {"id": "sub3",
        "parentThreadId": "sub1"}}}),
    )
    .await;
    fake.say(sub_turn("turn/started", "sub3", "st3", "inProgress"))
        .await;
    read_so_far(&mut codex, &mut fake).await;
    (codex, fake)
}

// Stop in a subagent's thread stops that subagent and the subagents it started, and nothing else:
// the person's turn and the other subagent go on. The Stop is settled once both have ended
// (D-123, D-149).
#[tokio::test]
async fn a_stop_of_one_subagent_stops_it_and_those_it_started_alone() {
    let (codex, mut fake) = three_subagents().await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(stop_one("r1", "task:sub1")).await.unwrap();
        codex
    });
    let mut codex = driver.await.unwrap();
    let (written, _) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(
        interrupted(&written),
        [("sub1".into(), "st1".into()), ("sub3".into(), "st3".into())],
        "{written:?}"
    );
    for m in written.iter().filter(|m| m["method"] == "turn/interrupt") {
        fake.say(json!({"id": m["id"], "result": {}})).await;
    }
    fake.say(sub_turn("turn/completed", "sub3", "st3", "interrupted"))
        .await;
    assert!(
        within(&mut codex, settles_r1).await.is_none(),
        "settled while sub1 runs"
    );
    fake.say(sub_turn("turn/completed", "sub1", "st1", "interrupted"))
        .await;
    let events = within(&mut codex, settles_r1).await;
    let events = events.expect("settled once both have ended");
    let settling = events.last().unwrap();
    assert!(matches!(settling.event.body(), Body::Task(_)));
    assert_eq!(settling.event.header().state, State::Cancelled);
}

// A Stop of a subagent that has finished stops what it started that still works, and the turns
// that start under it while the Stop waits: its own next turn, and that of a subagent it starts
// meanwhile. A new turn of another subagent's is left alone, and the Stop is settled once, by the
// end of the last of them (D-123, D-149). That a nested subagent's Stop leaves its parent is the
// conformance suite's `stop_stops_one_subagent`.
#[tokio::test]
async fn a_stop_of_a_finished_subagent_stops_what_starts_under_it_while_it_waits() {
    let (mut codex, mut fake) = three_subagents().await;
    fake.say(sub_turn("turn/completed", "sub1", "st1", "completed"))
        .await;
    read_so_far(&mut codex, &mut fake).await;
    let driver = tokio::spawn(async move {
        let mut codex = codex;
        codex.control(stop_one("r1", "task:sub1")).await.unwrap();
        codex
    });
    let mut codex = driver.await.unwrap();
    let (mut written, _) = read_so_far(&mut codex, &mut fake).await;
    assert_eq!(
        interrupted(&written),
        [("sub3".into(), "st3".into())],
        "what of it still works: {written:?}"
    );
    fake.say(sub_turn("turn/started", "sub1", "st4", "inProgress"))
        .await;
    fake.say(
        json!({"method": "thread/started", "params": {"thread": {"id": "sub4",
        "parentThreadId": "sub1"}}}),
    )
    .await;
    fake.say(sub_turn("turn/started", "sub4", "st5", "inProgress"))
        .await;
    fake.say(sub_turn("turn/completed", "sub2", "st2", "completed"))
        .await;
    fake.say(sub_turn("turn/started", "sub2", "st6", "inProgress"))
        .await;
    let (more, events) = read_so_far(&mut codex, &mut fake).await;
    assert!(!events.iter().any(settles_r1), "settled too soon");
    written.extend(more);
    assert_eq!(
        interrupted(&written),
        [
            ("sub1".into(), "st4".into()),
            ("sub3".into(), "st3".into()),
            ("sub4".into(), "st5".into())
        ],
        "not sub2's: {written:?}"
    );
    for m in written.iter().filter(|m| m["method"] == "turn/interrupt") {
        fake.say(json!({"id": m["id"], "result": {}})).await;
    }
    for (thread, turn) in [("sub3", "st3"), ("sub1", "st4")] {
        fake.say(sub_turn("turn/completed", thread, turn, "interrupted"))
            .await;
    }
    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    assert!(!events.iter().any(settles_r1), "settled while sub4 works");
    fake.say(sub_turn("turn/completed", "sub4", "st5", "interrupted"))
        .await;
    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    let settling: Vec<&Emitted> = events.iter().filter(|e| settles_r1(e)).collect();
    assert_eq!(settling.len(), 1, "settled once, by the last: {events:?}");
}

// A Stop of a subagent the driver does not know is refused as having nothing to do: it does not
// stop the whole turn instead.
#[tokio::test]
async fn a_stop_of_an_unknown_subagent_stops_nothing() {
    let (mut codex, mut fake) = three_subagents().await;
    let refused = codex.control(stop_one("r1", "task:sub9")).await;
    assert_eq!(refused.unwrap_err().reason, Reason::NothingToDo);
    let (written, _) = read_so_far(&mut codex, &mut fake).await;
    assert!(interrupted(&written).is_empty(), "{written:?}");
}

/// Creates an executable fake `codex` script that records its invocation environment (`CODEX_HOME`,
/// `config.toml`, `cwd` entries, `argv`, and `stdin`) and writes `reply` to `-o <path>`.
fn fake_codex_exec(dir: &std::path::Path, reply: &str) -> (String, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let record = dir.join("invocations.log");
    let script = dir.join("fake-codex");
    let body = format!(
        r#"#!/bin/sh
set -eu
out=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "-o" ]; then out="$arg"; fi
  prev="$arg"
done
stdin_data="$(cat)"
cwd_count="$(ls -A . | wc -l | tr -d ' ')"
config="$(cat "$CODEX_HOME/config.toml")"
printf 'ARGS=%s\nCWD_COUNT=%s\nSTDIN=%s\nCONFIG=%s\n---\n' "$*" "$cwd_count" "$stdin_data" "$config" >> "{}"
printf '%s' '{}' > "$out"
"#,
        record.display(),
        reply
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script.to_string_lossy().into_owned(), record)
}

// D-215: A brand-new unnamed Codex thread names itself via an isolated `codex exec --ephemeral`
// call with a clean CODEX_HOME (zero inherited MCP servers, shell, apps, plugins, or web search),
// an empty cwd, and the prompt on stdin (not argv). Works even when `model/list` arrives after the
// first prompt, delivers `thread/name/set` on a quiet connection, and does not run again on turn 2.
#[tokio::test]
async fn new_session_names_itself_via_isolated_codex_exec() {
    let dir = std::env::temp_dir().join(format!("marmot-codex-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (program, record) = fake_codex_exec(&dir, "\"Rust Lifetime Basics.\"\nExtra line");
    let src_home = dir.join("src-home");
    std::fs::create_dir_all(&src_home).unwrap();

    let (mut codex, mut fake) = connect().await;
    codex.set_title_program(&program, src_home);

    let driver = tokio::spawn(async move {
        codex
            .prompt(prompt("m1", "Explain Rust lifetimes"))
            .await
            .unwrap();
        codex
    });
    let init = fake.receive().await;
    assert_eq!(init["method"], "initialized");
    let ml = fake.receive().await;
    assert_eq!(ml["method"], "model/list");
    let cm = fake.receive().await;
    assert_eq!(cm["method"], "collaborationMode/list");
    fake.say(json!({"id": cm["id"], "result": {"data": []}}))
        .await;
    let ts = fake.hear().await;
    assert_eq!(ts["method"], "thread/start");
    fake.say(json!({"id": ts["id"], "result": {
        "thread": {"id": "th1"},
        "model": "gpt-6.3-astra",
        "modelProvider": "openai"
    }}))
    .await;
    let turn = fake.hear().await;
    assert_eq!(turn["method"], "turn/start");
    fake.say(json!({"id": turn["id"], "result": {"turn": {"id": "t1"}}}))
        .await;

    let mut codex = driver.await.unwrap();
    // Answer `model/list` AFTER the first prompt has already been sent (tests late `model/list`).
    fake.say(json!({"id": ml["id"], "result": {"data": [
        {"id": "gpt-6.3-astra"},
        {"id": "gpt-6-luna"}
    ]}}))
    .await;

    // Wait for `thread/name/set` to arrive even with no further messages from `app-server`.
    let set_task = tokio::spawn(async move {
        loop {
            let m = fake.receive().await;
            if m["method"] == "thread/name/set" {
                return (fake, m);
            }
        }
    });
    let mut set_task = std::pin::pin!(set_task);
    let (mut fake, set) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            tokio::select! {
                res = &mut set_task => return res.unwrap(),
                _ = codex.next_event() => {}
            }
        }
    })
    .await
    .expect("thread/name/set in time");
    assert_eq!(set["params"]["threadId"], "th1");
    assert_eq!(set["params"]["name"], "Rust Lifetime Basics");
    fake.say(json!({"id": set["id"], "result": {}})).await;
    fake.say(json!({"method": "thread/name/updated", "params": {
        "threadId": "th1", "threadName": "Rust Lifetime Basics"
    }}))
    .await;

    let (_, events) = read_so_far(&mut codex, &mut fake).await;
    let title = events.iter().find_map(|e| match e.event.body() {
        Body::Session(s) => s.title.clone(),
        _ => None,
    });
    assert_eq!(title.as_deref(), Some("Rust Lifetime Basics"));
    assert_eq!(codex.unrouted(), 0);

    // Verify isolation of the spawned `codex exec` call.
    let log = std::fs::read_to_string(&record).unwrap();
    let args_line = log
        .lines()
        .find(|l| l.starts_with("ARGS="))
        .expect("ARGS line");
    assert!(
        args_line.contains(
            "ARGS=exec --ephemeral --skip-git-repo-check --sandbox read-only --model gpt-6-luna"
        ),
        "{args_line}"
    );
    assert!(
        !args_line.contains("Explain Rust lifetimes"),
        "prompt must not be in argv: {args_line}"
    );
    assert!(log.contains("CWD_COUNT=0"), "empty cwd: {log}");
    assert!(log.contains("STDIN=Write a short 2 to 6 word title"));
    assert!(log.contains("Explain Rust lifetimes"));
    assert!(log.contains("sandbox_mode = \"read-only\""));
    assert!(log.contains("web_search = \"disabled\""));
    assert!(log.contains("shell_tool = false"));
    assert!(log.contains("unified_exec = false"));
    assert!(log.contains("apps = false"));
    assert!(log.contains("plugins = false"));
    assert!(
        !log.contains("mcp_servers"),
        "no inherited MCP config: {log}"
    );

    // A second prompt on the same thread does not spawn another naming call.
    fake.say(
        json!({"method": "turn/started", "params": {"threadId": "th1", "turn": {"id": "t1"}}}),
    )
    .await;
    fake.say(json!({"method": "turn/completed", "params": {"threadId": "th1", "turn": {"id": "t1", "status": "completed"}}}))
        .await;
    let _ = read_so_far(&mut codex, &mut fake).await;
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m2", "Follow up")).await.unwrap();
        codex
    });
    let t2 = fake.hear().await;
    assert_eq!(t2["method"], "turn/start");
    fake.say(json!({"id": t2["id"], "result": {"turn": {"id": "t2"}}}))
        .await;
    let _codex = driver.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let invocations = std::fs::read_to_string(&record)
        .unwrap()
        .matches("\n---\n")
        .count();
    assert_eq!(invocations, 1, "only one naming invocation per session");
    let _ = std::fs::remove_dir_all(&dir);
}

// D-215: A custom `modelProvider` fails closed (spawns no `codex exec`), a manual rename arriving
// while naming is in flight wins, and a resumed session is never auto-named.
#[tokio::test]
async fn custom_provider_manual_rename_and_resumed_session_are_handled_safely() {
    let dir = std::env::temp_dir().join(format!("marmot-codex-test2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (program, record) = fake_codex_exec(&dir, "Generated Title");

    // 1. Custom `modelProvider` ("azure") fails closed and spawns no naming call.
    let src_home = dir.join("src-home");
    std::fs::create_dir_all(&src_home).unwrap();
    let (mut codex, mut fake) = connect().await;
    codex.set_title_program(&program, src_home.clone());
    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m0", "Private query")).await.unwrap();
        codex
    });
    let init = fake.receive().await;
    assert_eq!(init["method"], "initialized");
    let ml = fake.receive().await;
    fake.say(json!({"id": ml["id"], "result": {"data": [{"id": "gpt-6-luna"}]}}))
        .await;
    let cm = fake.receive().await;
    fake.say(json!({"id": cm["id"], "result": {"data": []}}))
        .await;
    let ts = fake.hear().await;
    fake.say(json!({"id": ts["id"], "result": {
        "thread": {"id": "th0"}, "model": "gpt-6-luna", "modelProvider": "azure"
    }}))
    .await;
    let turn = fake.hear().await;
    fake.say(json!({"id": turn["id"], "result": {"turn": {"id": "t0"}}}))
        .await;
    let _codex = driver.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !record.exists(),
        "custom modelProvider must fail closed and spawn no naming call"
    );

    // 2. Manual rename arriving before the isolated naming call finishes wins, and resuming an
    // existing session spawns no naming call.
    let (mut codex, mut fake) = connect().await;
    codex.set_title_program(&program, src_home);

    let driver = tokio::spawn(async move {
        codex.prompt(prompt("m1", "Fix the parser")).await.unwrap();
        codex
    });
    let init = fake.receive().await;
    assert_eq!(init["method"], "initialized");
    let ml = fake.receive().await;
    fake.say(json!({"id": ml["id"], "result": {"data": [{"id": "gpt-6-luna"}]}}))
        .await;
    let cm = fake.receive().await;
    fake.say(json!({"id": cm["id"], "result": {"data": []}}))
        .await;
    let ts = fake.hear().await;
    fake.say(json!({"id": ts["id"], "result": {
        "thread": {"id": "th1"}, "model": "gpt-6-luna", "modelProvider": "openai"
    }}))
    .await;
    // Manual rename arrives before the naming call's result is processed.
    fake.say(json!({"method": "thread/name/updated", "params": {
        "threadId": "th1", "threadName": "Manual Title"
    }}))
    .await;
    let turn = fake.hear().await;
    fake.say(json!({"id": turn["id"], "result": {"turn": {"id": "t1"}}}))
        .await;

    let mut codex = driver.await.unwrap();
    fake.say(
        json!({"method": "turn/started", "params": {"threadId": "th1", "turn": {"id": "t1"}}}),
    )
    .await;
    fake.say(json!({"method": "turn/completed", "params": {"threadId": "th1", "turn": {"id": "t1", "status": "completed"}}}))
        .await;
    let (written, _) = read_so_far(&mut codex, &mut fake).await;
    assert!(
        !written.iter().any(|m| m["method"] == "thread/name/set"),
        "already-named session must not send thread/name/set: {written:?}"
    );

    // Resuming another session does not spawn a naming call.
    let mut resume_prompt = prompt("m2", "Continue old work");
    resume_prompt.session = Some("old-th".into());
    let driver = tokio::spawn(async move {
        codex.prompt(resume_prompt).await.unwrap();
        codex
    });
    let tr = fake.hear().await;
    assert_eq!(tr["method"], "thread/resume");
    fake.say(json!({"id": tr["id"], "result": {
        "thread": {"id": "old-th"}, "model": "gpt-6-luna", "modelProvider": "openai"
    }}))
    .await;
    let turn2 = fake.hear().await;
    assert_eq!(turn2["method"], "turn/start");
    fake.say(json!({"id": turn2["id"], "result": {"turn": {"id": "t2"}}}))
        .await;
    let _codex = driver.await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let log = std::fs::read_to_string(&record).unwrap_or_default();
    assert!(
        !log.contains("Continue old work"),
        "resumed session must not spawn a naming call: {log}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// D-215: A session started by `Action::NewSession` (a `Purpose::Control` `thread/start`) still
// records `modelProvider` and names itself on its first prompt.
#[tokio::test]
async fn new_session_control_records_provider_and_names_itself() {
    let dir = std::env::temp_dir().join(format!("marmot-codex-test3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src_home = dir.join("src-home");
    std::fs::create_dir_all(&src_home).unwrap();
    let (program, _) = fake_codex_exec(&dir, "Fresh Control Title");

    let (mut codex, mut fake) = connect().await;
    codex.set_title_program(&program, src_home);

    let driver = tokio::spawn(async move {
        codex
            .control(Control {
                request: "r1".into(),
                by: alice(),
                action: Action::NewSession {
                    chat: prompt("m0", "").chat,
                    session: None,
                },
            })
            .await
            .unwrap();
        codex
    });
    let init = fake.receive().await;
    assert_eq!(init["method"], "initialized");
    let ml = fake.receive().await;
    fake.say(json!({"id": ml["id"], "result": {"data": [{"id": "gpt-6-luna"}]}}))
        .await;
    let cm = fake.receive().await;
    fake.say(json!({"id": cm["id"], "result": {"data": []}}))
        .await;
    let ts = fake.hear().await;
    assert_eq!(ts["method"], "thread/start");
    fake.say(json!({"id": ts["id"], "result": {
        "thread": {"id": "th-new"}, "model": "gpt-6-luna", "modelProvider": "openai"
    }}))
    .await;

    let mut codex = driver.await.unwrap();
    let _ = read_so_far(&mut codex, &mut fake).await;

    let driver = tokio::spawn(async move {
        codex
            .prompt(prompt("m1", "Start fresh work"))
            .await
            .unwrap();
        codex
    });
    let turn = fake.hear().await;
    assert_eq!(turn["method"], "turn/start");
    assert_eq!(turn["params"]["threadId"], "th-new");
    fake.say(json!({"id": turn["id"], "result": {"turn": {"id": "t1"}}}))
        .await;
    let mut codex = driver.await.unwrap();

    let set_task = tokio::spawn(async move {
        loop {
            let m = fake.receive().await;
            if m["method"] == "thread/name/set" {
                return (fake, m);
            }
        }
    });
    let mut set_task = std::pin::pin!(set_task);
    let (_fake, set) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            tokio::select! {
                res = &mut set_task => return res.unwrap(),
                _ = codex.next_event() => {}
            }
        }
    })
    .await
    .expect("thread/name/set for NewSession thread");
    assert_eq!(set["params"]["threadId"], "th-new");
    assert_eq!(set["params"]["name"], "Fresh Control Title");
    let _ = std::fs::remove_dir_all(&dir);
}

// Contract (D-197, #575): Codex advertises `FilesIn::Any` and delivers mixed raster-image and
// non-image attachments cleanly to `codex app-server`.
#[tokio::test]
async fn codex_advertises_any_files_in_and_delivers_non_image_attachments() {
    let (mut codex, mut fake) = running().await;
    assert_eq!(codex.capabilities().files_in, FilesIn::Any);
    let mut msg = prompt("m-files", "inspect these");
    msg.attachments.push(Attachment {
        name: "shot.png".into(),
        media_type: "image/png".into(),
        path: "/tmp/inbox/shot.png".into(),
    });
    msg.attachments.push(Attachment {
        name: "spec.pdf".into(),
        media_type: "application/pdf".into(),
        path: "/tmp/inbox/spec.pdf".into(),
    });
    codex.prompt(msg).await.unwrap();
    let steer = fake.answer("turn/steer", json!({"turnId": "t1"})).await;
    let input = steer["params"]["input"].as_array().unwrap();
    assert_eq!(input.len(), 2);
    assert!(
        input[0]["text"]
            .as_str()
            .unwrap()
            .contains("[attached file: spec.pdf (application/pdf) at /tmp/inbox/spec.pdf]")
    );
    assert_eq!(
        input[1],
        json!({"type": "localImage", "path": "/tmp/inbox/shot.png"})
    );
}
