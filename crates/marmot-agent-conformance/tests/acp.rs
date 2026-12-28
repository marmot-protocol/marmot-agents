//! The ACP driver against the conformance suite, on a fake agent shaped like each recorded one:
//! OpenCode, Goose, Cursor and Antigravity.

use marmot_agent_acp::Acp;
use marmot_agent_conformance::fake::acp::{self, Flavor};
use marmot_agent_conformance::fake::{Fake, Heard, Knobs, Progress, Protocol, Replay, Tap};
use marmot_agent_conformance::run::{turn_ended, waiting};
use marmot_agent_conformance::{Run, Subject, Violation, scenarios};
use marmot_agent_driver::{ChatId, Emitted, Reason, Refusal};
use marmot_agent_events::{Body, State};
use std::path::Path;
use std::time::Duration;

/// The pipe between driver and harness holds this many bytes each way.
const PIPE: usize = 256;

struct OnFake {
    flavor: Flavor,
    fake: Fake,
    store: acp::Shared,
    recording: Option<String>,
    /// For a replay: how far it got.
    progress: std::sync::Arc<Progress>,
}

fn subject(flavor: Flavor) -> OnFake {
    OnFake {
        flavor,
        fake: Fake::new(),
        store: acp::Shared::default(),
        recording: None,
        progress: Default::default(),
    }
}

impl Subject for OnFake {
    type Driver = Acp;

    async fn start(&mut self) -> Acp {
        let (driver_side, fake_side) = tokio::io::duplex(PIPE);
        let (fake_reads, fake_writes) = tokio::io::split(fake_side);
        let (driver_reads, driver_writes) = tokio::io::split(driver_side);
        let agent = acp::Acp::new(self.flavor, self.store.clone());
        let protocol: Box<dyn Protocol> = match &self.recording {
            Some(text) => Box::new(Replay::new(text, agent).counting(self.progress.clone())),
            None => Box::new(agent),
        };
        self.fake.serve(fake_reads, fake_writes, protocol, None);
        let tap = Tap::new(driver_writes, Default::default());
        let name = format!("{:?}", self.flavor).to_lowercase();
        let mut acp = Acp::connect(driver_reads, tap, "/work/demo", &name)
            .await
            .expect("the fake greets the driver");
        // File sending is switched on, as the settings do with `send_files = true`.
        let served = acp.serve_files().await.expect("the driver serves its tool");
        assert!(served, "every flavour takes MCP servers over HTTP");
        // The suite waits five seconds for a request; the driver gives up on the agent sooner.
        acp.set_patience(Duration::from_secs(2));
        acp
    }

    fn fake(&self) -> &Fake {
        &self.fake
    }

    fn kill(&mut self, _chat: &ChatId) {
        self.fake.kill();
    }

    fn shared_harness(&self) -> bool {
        true
    }

    fn sends_files(&self) -> bool {
        true
    }

    fn setting(&self) -> (String, String) {
        ("model".into(), "m2".into())
    }

    fn never(&self) -> &'static str {
        "session/new"
    }

    fn loose(&self) -> bool {
        self.recording.is_some()
    }

    fn reports_context(&self) -> bool {
        true
    }
}

// The scenarios a flavour runs, one test each, with the crash sweep and an agent that never ends a
// cancelled turn. A flavour that runs only some names those it leaves out; a check that the two lists
// name every scenario in the suite's one list, once, is made from the same names.
macro_rules! conformance {
    ($flavor:ident: run: [$($name:ident),* $(,)?]; left_out: [$($out:ident),* $(,)?]) => {
        #[allow(non_snake_case)]
        mod $flavor {
            use super::*;
            $(
                #[tokio::test]
                async fn $name() {
                    let found = scenarios::$name(subject(Flavor::$flavor)).await;
                    found.unwrap_or_else(|v| panic!("{v}"));
                }
            )*

            #[tokio::test]
            async fn dies_at_every_step() {
                let found = scenarios::dies_at_every_step(|| subject(Flavor::$flavor)).await;
                found.unwrap_or_else(|v| panic!("{v}"));
            }

            #[tokio::test]
            async fn never_ends_a_cancelled_turn() {
                let found = super::never_ends_a_cancelled_turn(Flavor::$flavor).await;
                found.unwrap_or_else(|v| panic!("{v}"));
            }

            #[tokio::test]
            async fn a_late_end_holds_up_only_its_chat() {
                let found = super::a_late_end_holds_up_only_its_chat(Flavor::$flavor).await;
                found.unwrap_or_else(|v| panic!("{v}"));
            }

            #[test]
            fn every_scenario_is_run_or_left_out() {
                $(let _ = scenarios::$out::<OnFake>;)*
                let found =
                    scenarios::covered(&[$(stringify!($name)),*], &[$(stringify!($out)),*]);
                found.unwrap_or_else(|wrong| panic!("{wrong}"));
            }
        }
    };
    // Every scenario, from the suite's one list.
    ($flavor:ident; $($name:ident),* $(,)?) => {
        conformance!($flavor: run: [$($name),*]; left_out: []);
    };
}

marmot_agent_conformance::with_scenarios!(conformance!(OpenCode));

// Goose and Cursor differ from OpenCode in how a session is taken up again, in Goose's runs of its
// own, in Cursor's to-do list, and in how each keeps the driver's tool server and names the session
// that calls it: they run the scenarios that reach those, and the answer to an agent that has gone. The rest go through the same code as OpenCode's.
conformance!(Goose:
    run: [two_chats, answered_once, answer_after_death, answer_after_interrupt, dies_mid_turn, held_session, restart, new_session, new_session_unnamed, folder, send_file, inbound_attachments];
    left_out: [
        one_turn,
        dies_with_requests_pending,
        dropped_waits,
        slow_and_out_of_order,
        partial_frames,
        never_answers,
        stops_reading,
        late_replies,
        refused_session,
        settings,
        context,
    ]
);

conformance!(Cursor:
    run: [two_chats, answered_once, answer_after_death, answer_after_interrupt, held_session, restart, send_file, inbound_attachments];
    left_out: [
        one_turn,
        dies_mid_turn,
        dies_with_requests_pending,
        dropped_waits,
        slow_and_out_of_order,
        partial_frames,
        never_answers,
        stops_reading,
        late_replies,
        refused_session,
        new_session,
        new_session_unnamed,
        folder,
        settings,
        context,
    ]
);

// Antigravity omits `mcpCapabilities` in `initialize` while still taking streamable HTTP MCP
// servers per session (naming the caller in `_meta["antigravity.google/conversation_id"]`),
// puts commands in `rawInput.CommandLine`, and asks questions with `ask_question` + `<name>_other`
// and string JSON-RPC ids.
conformance!(Antigravity:
    run: [two_chats, answered_once, answer_after_death, answer_after_interrupt, held_session, restart, new_session, new_session_unnamed, folder, send_file, inbound_attachments];
    left_out: [
        one_turn,
        dies_mid_turn,
        dies_with_requests_pending,
        dropped_waits,
        slow_and_out_of_order,
        partial_frames,
        never_answers,
        stops_reading,
        late_replies,
        refused_session,
        settings,
        context,
    ]
);

// The driver takes in every agent's lines the same way, so one flavour is enough.
#[tokio::test]
async fn half_a_character() {
    let found = scenarios::half_a_character(subject(Flavor::OpenCode)).await;
    found.unwrap_or_else(|v| panic!("{v}"));
}

/// An agent that hears no `session/cancel`, and so ends nothing it is told to cancel.
fn ignores_cancel() -> Knobs {
    Knobs {
        never: vec!["session/cancel".into()],
        ..Knobs::default()
    }
}

/// The agent is started again, and hears a cancel now. It takes the message `hello` in the chat's
/// session and answers it, and has heard no other copy of it.
async fn answers_once_started_again(mut run: Run<OnFake>) -> Result<(), Violation> {
    let session = (run.check.session_of(&"c-1".into()).cloned()).expect("the chat's session");
    run.restart().await?;
    run.subject.fake().set_knobs(Knobs::default());
    let message = (run.prompt_in("c-1", "hello", Some(&session)).await?)
        .expect("the agent started again takes the message");
    run.wait("L2", "its answer", |e| {
        turn_ended(e) && e.event.header().state == State::Done && e.prompts.contains(&message)
    })
    .await?;
    run.end().await?;
    let copies = (run.subject.fake().heard().iter())
        .filter(|h| matches!(h, Heard::Prompt { text, .. } if text.ends_with("hello")))
        .count();
    assert_eq!(copies, 1, "the agent hears the message once");
    Ok(())
}

// An agent that never ends the turn it was told to cancel is given up (D-066, #500). Once the message
// that waits for the turn's end has waited as long as the driver does, the connection ends and what
// the chat had open closes. The agent has heard nothing of the message, so the driver refuses it as
// one that has ended, and it waits for the agent started again (D-180). OpenCode takes a message into
// its running turn, so there a Stop comes first.
async fn never_ends_a_cancelled_turn(flavor: Flavor) -> Result<(), Violation> {
    let mut run = Run::start(subject(flavor)).await;
    let long = run.prompt("c-1", "#sleep").await?;
    long.expect("the first message is taken");
    let running = (run.wait("L2", "the turn", |e| e.event.header().turn.is_some())).await?;
    run.subject.fake().set_knobs(ignores_cancel());
    if flavor == Flavor::OpenCode {
        let turn = running.event.header().turn.clone().expect("its turn");
        let (_, stopping) = run.interrupt("c-1", &turn).await?;
        stopping.expect("the stop is taken");
    }
    let refused = run.prompt("c-1", "hello").await?;
    let ended = run.drain(Duration::from_millis(60)).await;
    assert!(ended, "the driver goes on with the agent");
    assert_eq!(refused, Err(Refusal::ended()), "the message is kept");
    run.check.harness_stopped(None);
    run.check.closed_after_stop();
    run.ok()?;
    answers_once_started_again(run).await
}

// The agent ends the turn it was told to cancel only much later. Only the message behind that turn
// waits (#466): chat 2's is answered meanwhile, and the one that waited is once the turn has ended.
async fn a_late_end_holds_up_only_its_chat(flavor: Flavor) -> Result<(), Violation> {
    let mut run = Run::start(subject(flavor)).await;
    let long = run.prompt("c-1", "#sleep").await?;
    long.expect("the first message is taken");
    let running = (run.wait("L2", "the turn", |e| e.event.header().turn.is_some())).await?;
    run.subject.fake().set_knobs(ignores_cancel());
    if flavor == Flavor::OpenCode {
        let turn = running.event.header().turn.clone().expect("its turn");
        let (_, stopping) = run.interrupt("c-1", &turn).await?;
        stopping.expect("the stop is taken");
    }
    let behind = run.send("c-1", "hello").await?;
    let other = (run.prompt("c-2", "hello").await?).expect("chat 2's message is taken");
    let answered = |message| {
        move |e: &Emitted| {
            turn_ended(e) && e.event.header().state == State::Done && e.prompts.contains(message)
        }
    };
    run.wait("L2", "chat 2's answer", answered(&other)).await?;
    assert!(!run.seen.iter().any(answered(&behind)), "it did not wait");
    run.subject.fake().set_knobs(Knobs::default());
    (run.outcome(&behind).await?).expect("the message that waited is taken");
    run.wait("L2", "its answer", answered(&behind)).await?;
    run.end().await
}

// Goose takes up by itself the turn a restart cut off, and refuses a prompt until that run ends. One
// it never ends, though told to cancel it, ends the connection too. That run can come back after every
// restart, and a message that waited for the next driver could go from one to the next without end:
// it is refused as failed, so that the person is told and can send it again.
#[tokio::test]
async fn a_run_goose_took_up_and_never_ends_ends_the_connection() -> Result<(), Violation> {
    let mut run = Run::start(subject(Flavor::Goose)).await;
    let long = run.prompt("c-1", "#sleep").await?;
    long.expect("the first message is taken");
    run.wait("L2", "the turn", |e| e.event.header().turn.is_some())
        .await?;
    let session = run.check.session_of(&"c-1".into()).cloned();
    run.restart().await?;
    run.subject.fake().set_knobs(ignores_cancel());
    let refused = run.prompt_in("c-1", "hello", session.as_deref()).await?;
    let ended = run.drain(Duration::from_millis(60)).await;
    assert!(ended, "the driver goes on with the agent");
    let told = Err(Refusal::new(Reason::Failed));
    assert_eq!(refused, told, "the message is not kept");
    answers_once_started_again(run).await
}

fn recording(folder: &str, name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/recordings/acp")
        .join(folder)
        .join(name);
    std::fs::read_to_string(path).expect("the recording")
}

#[tokio::test]
async fn replays_recordings() {
    for (flavor, folder) in [
        (Flavor::OpenCode, "opencode"),
        (Flavor::Goose, "goose"),
        (Flavor::Cursor, "cursor"),
        (Flavor::Antigravity, "antigravity"),
    ] {
        for name in ["simple.jsonl", "approval_allowed.jsonl"] {
            let progress = std::sync::Arc::new(Progress::default());
            let subject = OnFake {
                recording: Some(recording(folder, name)),
                progress: progress.clone(),
                ..subject(flavor)
            };
            let found = scenarios::replay(subject, "as recorded").await;
            found.unwrap_or_else(|v| panic!("{folder}/{name}: {v}"));
            let left = progress.left();
            assert_eq!(
                left, 0,
                "{folder}/{name}: {left} recorded messages never played"
            );
        }
    }
}

// A prompt handed to the agent twice is caught. The driver sends a prompt that comes during a turn
// into it (`mid_turn: fold`, with OpenCode's steering), so the agent takes both copies; one it
// refused would count as well (`tests/fake.rs`).
#[tokio::test]
async fn a_prompt_twice_is_caught() {
    use marmot_agent_conformance::faults::{self, Fault};
    let fault = Fault::PromptTwice;
    let found = faults::caught(subject(Flavor::OpenCode), fault, None).await;
    assert!(
        fault.caught_as(&found),
        "not caught as it should be: {found:?}"
    );
}

// A replay plays on only when the driver answers as recorded: refused, the recording that allowed
// stops at the approval, and the turn never ends.
#[tokio::test]
async fn a_replay_stops_on_another_answer() {
    for (flavor, folder) in [
        (Flavor::OpenCode, "opencode"),
        (Flavor::Goose, "goose"),
        (Flavor::Cursor, "cursor"),
        (Flavor::Antigravity, "antigravity"),
    ] {
        let progress = std::sync::Arc::new(Progress::default());
        let subject = OnFake {
            recording: Some(recording(folder, "approval_allowed.jsonl")),
            progress: progress.clone(),
            ..subject(flavor)
        };
        let found = scenarios::replay_refused(subject, "as recorded", &progress).await;
        found.unwrap_or_else(|wrong| panic!("{folder}: {wrong}"));
    }
}

// A file handed over for the wrong chat, from the wrong folder, or a result that never reaches the
// agent, is caught on every flavour: each keeps the driver's tool server and names the calling
// session its own way.
#[tokio::test]
async fn the_file_faults_are_caught() {
    use marmot_agent_conformance::faults::{self, Fault};
    for flavor in [
        Flavor::OpenCode,
        Flavor::Goose,
        Flavor::Cursor,
        Flavor::Antigravity,
    ] {
        for fault in [
            Fault::FileWrongChat,
            Fault::FileToWrongChat,
            Fault::FileOwnFolder,
            Fault::FileUnanswered,
            Fault::LoseFileResult,
        ] {
            let found = faults::caught(subject(flavor), fault, None).await;
            assert!(
                fault.caught_as(&found),
                "{flavor:?}, {fault:?}: not caught as it should be: {found:?}"
            );
        }
    }
}

// An agent asks twice for one tool call, both requests waiting at once (`#ask #twice`): nothing in
// ACP stops it. Each request is its own approval, and takes its own answer, once: answered the
// other way round, the first allowed and the second refused, each reaches its own request (S5),
// and the first answered again is refused (S1).
#[tokio::test]
async fn two_requests_for_one_tool_call_take_one_answer_each() {
    for flavor in [
        Flavor::OpenCode,
        Flavor::Goose,
        Flavor::Cursor,
        Flavor::Antigravity,
    ] {
        let mut run = Run::start(subject(flavor)).await;
        let m = (run.prompt("c-1", "#ask #twice").await.unwrap()).expect("the prompt is taken");
        let first = (run.wait("L2", "the first approval", waiting).await)
            .unwrap_or_else(|v| panic!("{flavor:?}: {v}"));
        let item = first.event.header().item.clone();
        let second = run
            .wait("L2", "the second approval", |e| {
                waiting(e) && e.event.header().item != item
            })
            .await
            .unwrap_or_else(|v| panic!("{flavor:?}: {v}"));
        let (_, refused) = run.answer(&second, false).await.unwrap();
        refused.unwrap_or_else(|r| panic!("{flavor:?}: the second answer was refused: {r:?}"));
        let (_, allowed) = run.answer(&first, true).await.unwrap();
        allowed.unwrap_or_else(|r| panic!("{flavor:?}: the first answer was refused: {r:?}"));
        (run.wait("L2", "the turn's end", |e| {
            turn_ended(e) && e.prompts.contains(&m)
        }))
        .await
        .unwrap_or_else(|v| panic!("{flavor:?}: {v}"));
        let (_, again) = run.answer(&first, true).await.unwrap();
        assert!(
            again.is_err(),
            "{flavor:?}: the first approval took two answers"
        );
        run.end()
            .await
            .unwrap_or_else(|v| panic!("{flavor:?}: {v}"));
        let answers: Vec<(Option<bool>, Option<String>)> = (run.subject.fake().heard().iter())
            .filter_map(|h| match h {
                Heard::Answer { allow, text, .. } => Some((*allow, text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            answers,
            vec![
                (Some(false), Some("request 2".into())),
                (Some(true), Some("request 1".into())),
            ],
            "{flavor:?}: each answer reaches its own request"
        );
    }
}

// A request of the agent's that the driver cannot show is answered all the same, as an error, so
// the agent does not wait for ever: a permission request it cannot read (`#ask #garbled`, naming
// no tool call), and a form at a web address, which the driver never offered to fill in (`#quiz
// #garbled`). The official ACP library answers a request it cannot read with -32602, invalid
// params, and so must the driver: the fake says in its words which error it was given. Each turn
// must end.
#[tokio::test]
async fn a_request_the_driver_cannot_show_is_answered() {
    for flavor in [
        Flavor::OpenCode,
        Flavor::Goose,
        Flavor::Cursor,
        Flavor::Antigravity,
    ] {
        for (chat, words) in [("c-1", "#ask #garbled"), ("c-2", "#quiz #garbled")] {
            let mut run = Run::start(subject(flavor)).await;
            let m = (run.prompt(chat, words).await.unwrap()).expect("the prompt is taken");
            (run.wait("L2", "the turn's end", |e| {
                turn_ended(e) && e.prompts.contains(&m)
            }))
            .await
            .unwrap_or_else(|v| panic!("{flavor:?}, {words}: {v}"));
            (run.wait("L2", "the agent's words on the refusal", |e| {
                matches!(e.event.body(), Body::Message(_))
                    && e.event.header().text.starts_with("refused with -32602:")
            }))
            .await
            .unwrap_or_else(|v| panic!("{flavor:?}, {words}: refused with -32602: {v}"));
            run.end()
                .await
                .unwrap_or_else(|v| panic!("{flavor:?}, {words}: {v}"));
        }
    }
}
