//! The transport, against a stand-in for Pi (`fake_pi.py`, which speaks the records the
//! recordings show): which chat each event belongs to, the prompts a turn responds to, the
//! request each answer and control settles, and what happens when Pi stops or a session is not
//! the chat's (D-074). Each control is settled exactly once (D-028): by its effect, by an error
//! when Pi refuses it or an extension cancels it, and by an error when Pi stops before acting.

use marmot_agent_driver::{
    Action, Answer, Attachment, Chat, ChatId, Control, Driver, Emitted, FilesIn, Given, MidTurn,
    Next, Note, Output, Person, Prompt, Reason, Refusal, Reply, SendFile, Sessions, Unstarted,
};
use marmot_agent_events::body::{Body, StartedBy};
use marmot_agent_events::{SessionId, State, TurnId};
use marmot_agent_pi::{Pi, Setup};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

async fn start() -> (Pi, tempfile::TempDir) {
    let work = tempfile::tempdir().unwrap();
    (start_in(work.path(), &[]).await, work)
}

/// A driver whose fakes run in `work`, with `extra` arguments.
async fn start_in(work: &Path, extra: &[&str]) -> Pi {
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_pi.py");
    let mut args = vec![fake.display().to_string()];
    args.extend(extra.iter().map(|a| a.to_string()));
    let setup = Setup {
        program: "python3".into(),
        args,
        cwd: work.to_path_buf(),
        held: work.join(".held"),
    };
    Pi::start(setup).await.expect("the fake starts")
}

/// Whether the last fake started in `work` has gone, within five seconds.
async fn gone(work: &Path) -> bool {
    let pid = std::fs::read_to_string(work.join(".fake-pid")).unwrap();
    let proc = Path::new("/proc").join(pid.trim());
    for _ in 0..50 {
        if !proc.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn person() -> Person {
    Person {
        id: "u-1".into(),
        name: "Alice".into(),
    }
}

fn prompt(chat: &str, message: &str, text: &str) -> Prompt {
    Prompt {
        message: message.into(),
        text: text.into(),
        chat: Chat {
            id: chat.into(),
            group: false,
            name: None,
            folder: None,
        },
        sender: person(),
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        session: None,
        owners_chat: false,
    }
}

/// The next event, within ten seconds.
async fn next(pi: &mut Pi) -> Emitted {
    tokio::time::timeout(Duration::from_secs(10), pi.next_event())
        .await
        .expect("an event in time")
        .and_then(Output::into_event)
        .expect("the driver goes on")
}

/// Events until one passes `found`, which is returned.
async fn until(pi: &mut Pi, found: impl Fn(&Emitted) -> bool) -> Emitted {
    loop {
        let event = next(pi).await;
        if found(&event) {
            return event;
        }
    }
}

/// What comes before the driver says to ask again about the chat (D-244).
async fn until_asked(pi: &mut Pi, chat: &str) -> Vec<Emitted> {
    let mut before = Vec::new();
    loop {
        let output = tokio::time::timeout(Duration::from_secs(10), pi.next_event())
            .await
            .expect("an output in time")
            .expect("the driver goes on");
        match output {
            Output::AskAgain(again) if again.as_str() == chat => return before,
            Output::Event(event) => before.push(event),
            other => panic!("{other:?} for {chat}"),
        }
    }
}

fn is_turn(e: &Emitted, state: State) -> bool {
    matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == state
}

fn session_of(e: &Emitted) -> SessionId {
    e.event.header().session.clone().expect("a session")
}

fn set(request: &str, session: &SessionId, setting: &str, value: &str) -> Control {
    Control {
        request: request.into(),
        by: person(),
        action: Action::Set {
            session: session.clone(),
            setting: setting.into(),
            value: value.into(),
        },
    }
}

fn is_error(e: &Emitted) -> bool {
    matches!(e.event.body(), Body::Error(_))
}

/// What the core's log is to say, once there is something, within ten seconds (D-228).
async fn noted(pi: &mut Pi) -> Vec<String> {
    for _ in 0..100 {
        let notes = pi.notes();
        if !notes.is_empty() {
            return notes.iter().map(Note::to_string).collect();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Vec::new()
}

#[tokio::test]
async fn a_prompt_opens_a_session_and_a_turn_that_names_it() {
    let (mut pi, _work) = start().await;
    assert_eq!(pi.harness().version.as_deref(), Some("0.0.0-fake"));
    let caps = pi.capabilities();
    assert!(caps.interrupt && caps.resume && !caps.approvals);
    assert_eq!(caps.mid_turn, MidTurn::Fold);
    assert_eq!(caps.sessions, Sessions::Core);
    assert_eq!(caps.files_in, FilesIn::Any);

    let mut hello = prompt("c-1", "m-1", "hello");
    hello.chat.group = true;
    pi.prompt(hello).await.unwrap();
    let session = next(&mut pi).await;
    assert!(matches!(session.event.body(), Body::Session(_)));
    assert_eq!(session.chat, Some(ChatId::from("c-1")));
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(started.prompts, vec!["m-1".into()]);
    let said = next(&mut pi).await;
    // The words of a message in a group name who wrote them (D-062).
    assert_eq!(said.event.header().text, "ok: Alice: hello");
    let ended = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(ended.prompts, vec!["m-1".into()]);
    assert_eq!(session_of(&ended), session_of(&session));
}

#[tokio::test]
async fn an_interrupt_is_settled_by_the_end_of_its_turn() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "sleep")).await.unwrap();
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    until(&mut pi, |e| matches!(e.event.body(), Body::Tool(_))).await;
    let turn: TurnId = started.event.header().turn.clone().unwrap();
    let interrupt = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::Interrupt {
            turn,
            subagent: None,
        },
    };
    pi.control(interrupt).await.unwrap();
    let tool = until(&mut pi, |e| matches!(e.event.body(), Body::Tool(_))).await;
    assert_eq!(tool.event.header().state, State::Cancelled);
    let ended = until(&mut pi, |e| matches!(e.event.body(), Body::Turn(_))).await;
    assert_eq!(ended.event.header().state, State::Cancelled);
    assert_eq!(ended.settles, vec!["r-1".into()]);
}

#[tokio::test]
async fn a_message_sent_during_a_turn_joins_it() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "ask first")).await.unwrap();
    let question = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    pi.prompt(prompt("c-1", "m-2", "also this")).await.unwrap();
    let answer = Answer {
        request: "r-1".into(),
        item: question.event.header().item.clone(),
        by: person(),
        given: Given::Questions(vec![Reply {
            question: "q0".into(),
            options: vec!["o0".into()],
            text: None,
        }]),
    };
    pi.answer(answer.clone()).await.unwrap();
    let answered = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    assert_eq!(answered.event.header().state, State::Done);
    assert_eq!(answered.settles, vec!["r-1".into()]);
    let said = until(&mut pi, |e| matches!(e.event.body(), Body::Message(_))).await;
    assert_eq!(said.event.header().text, "allowed and also this");
    let ended = until(&mut pi, |e| matches!(e.event.body(), Body::Turn(_))).await;
    assert_eq!(ended.prompts, vec!["m-1".into(), "m-2".into()]);
    // The question has been answered: a second answer is refused.
    let again = pi.answer(answer).await.unwrap_err();
    assert_eq!(again.reason, Reason::AlreadyAnswered);
}

#[tokio::test]
async fn settings_and_a_new_session_are_settled_by_the_session_item() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let first = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let old = session_of(&first);

    let set = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::Set {
            session: old.clone(),
            setting: "thinking".into(),
            value: "high".into(),
        },
    };
    pi.control(set).await.unwrap();
    let edit = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(edit.event.body(), Body::Session(_)));
    assert!(edit.event.header().text.contains("Thinking: high"));

    // Pi refuses a model it does not have: the refusal settles the request.
    let refused = Control {
        request: "r-2".into(),
        by: person(),
        action: Action::Set {
            session: old.clone(),
            setting: "model".into(),
            value: "fake/m9".into(),
        },
    };
    pi.control(refused).await.unwrap();
    let error = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(error.event.body(), Body::Error(_)));
    assert_eq!(error.settles, vec!["r-2".into()]);

    let fresh = Control {
        request: "r-3".into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: Some(old.clone()),
        },
    };
    pi.control(fresh).await.unwrap();
    let ended = next(&mut pi).await;
    assert_eq!(ended.event.header().state, State::Done);
    assert_eq!(session_of(&ended), old);
    let started = next(&mut pi).await;
    assert!(matches!(started.event.body(), Body::Session(_)));
    assert_ne!(session_of(&started), old);
    assert_eq!(started.settles, vec!["r-3".into()]);
}

// Two new sessions asked for before Pi has switched once: both would wait for a session other
// than the old one, and the first switch would settle both. The second is refused as busy, as a
// second compaction is; once the first is settled, another may be asked for.
#[tokio::test]
async fn one_new_session_at_a_time_settled_by_its_own_session() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let first = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let old = session_of(&first);
    let fresh = |request: &str, session: &SessionId| Control {
        request: request.into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: Some(session.clone()),
        },
    };
    pi.control(fresh("r-1", &old)).await.unwrap();
    let again = pi.control(fresh("r-2", &old)).await;
    assert_eq!(again.map_err(|r| r.reason), Err(Reason::Busy));
    let started = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(started.event.body(), Body::Session(_)));
    assert_ne!(session_of(&started), old);
    assert_eq!(started.settles, vec!["r-1".into()]);
    let new = session_of(&started);
    pi.control(fresh("r-3", &new)).await.unwrap();
    let next = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(next.event.body(), Body::Session(_)));
    assert_ne!(session_of(&next), new);
    assert_eq!(next.settles, vec!["r-3".into()]);
}

#[tokio::test]
async fn a_pi_that_stops_closes_its_turn_and_the_next_prompt_resumes_the_session() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "die")).await.unwrap();
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    let tool = until(&mut pi, |e| matches!(e.event.body(), Body::Tool(_))).await;
    assert_eq!(tool.event.header().state, State::Running);
    let closed = until(&mut pi, |e| matches!(e.event.body(), Body::Tool(_))).await;
    assert_eq!(closed.event.header().state, State::Cancelled);
    assert!(closed.event.native().is_none());
    let ended = next(&mut pi).await;
    assert!(is_turn(&ended, State::Cancelled));
    assert_eq!(ended.prompts, vec!["m-1".into()]);

    pi.prompt(prompt("c-1", "m-2", "again")).await.unwrap();
    let resumed = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(session_of(&resumed), session_of(&started));
    assert_eq!(resumed.prompts, vec!["m-2".into()]);
    assert_eq!(
        noted(&mut pi).await,
        ["in one chat, the harness ended (exit status: 1); the next message starts it again"]
    );
}

/// A Pi that stopped reading is given up, and the log says that and not how it ended: the driver
/// stopped it (D-066, D-228).
#[tokio::test]
async fn a_pi_that_stops_reading_is_given_up() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "deaf")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    pi.set_patience(Duration::from_millis(200));
    let longer_than_a_pipe = "x".repeat(1 << 20);
    let refused = pi.prompt(prompt("c-1", "m-2", &longer_than_a_pipe)).await;
    assert_eq!(refused.unwrap_err().reason, Reason::Failed);
    assert_eq!(
        noted(&mut pi).await,
        ["in one chat, the harness stopped answering; the next message starts it again"]
    );
}

/// While the driver waits for one chat's Pi, it goes on reading the others, so that what they say
/// meanwhile counts as said then, and is handed on in that order. What the first says comes before it,
/// and never counts as said later (D-156). Catches a control that is settled as without effect because
/// another chat's Pi stood still when its effect came, or because a third one's said something after it.
#[tokio::test]
async fn what_a_pi_says_while_another_stops_reading_is_not_late() {
    let (mut pi, _work) = start().await;
    let mut sessions = Vec::new();
    for (chat, message, text) in [
        ("c-1", "m-1", "hello"),
        ("c-2", "m-2", "hello"),
        ("c-3", "m-3", "hello"),
        ("c-4", "m-4", "deaf"),
    ] {
        pi.prompt(prompt(chat, message, text)).await.unwrap();
        sessions.push(session_of(
            &until(&mut pi, |e| is_turn(e, State::Done)).await,
        ));
    }
    let waits = Duration::from_secs(2);
    pi.set_patience(waits);
    let start = std::time::Instant::now();
    // The first takes half a second, and its Pi, heard from longest ago, is read first.
    let compact = Action::Own {
        session: sessions[0].clone(),
        id: "compact".into(),
    };
    let compact = Control {
        request: "r-1".into(),
        by: person(),
        action: compact,
    };
    pi.control(compact).await.unwrap();
    pi.control(set("r-2", &sessions[1], "thinking", "high"))
        .await
        .unwrap();
    // The driver takes the answers of a fifth Pi as that one starts.
    pi.prompt(prompt("c-5", "m-5", "hello")).await.unwrap();
    let longer_than_a_pipe = "x".repeat(1 << 20);
    let refused = pi.prompt(prompt("c-4", "m-6", &longer_than_a_pipe)).await;
    assert_eq!(refused.unwrap_err().reason, Reason::Failed);
    assert!(start.elapsed() >= waits, "the driver did not wait");
    // A Pi that had nothing to say until now has written something before the core asks on.
    pi.control(set("r-3", &sessions[2], "thinking", "high"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mut arrived, mut settled) = (Vec::new(), std::collections::HashMap::new());
    while settled.len() < 3 {
        let event = next(&mut pi).await;
        let at = pi.arrived().unwrap().saturating_duration_since(start);
        settled.extend(event.settles.into_iter().map(|request| (request, at)));
        arrived.push(at);
    }
    assert!(arrived.is_sorted(), "{arrived:?}");
    let [compacted, set, last] = ["r-1", "r-2", "r-3"].map(|request| settled[&request.into()]);
    assert!(set < waits && last >= waits, "{settled:?}");
    let half = Duration::from_millis(500);
    assert!((half..waits).contains(&compacted), "{settled:?}");
}

/// A Pi that writes without a pause holds up no other chat's: of those that have something, the one
/// read longest ago comes next. Catches chats that stand still for good because of another's.
#[tokio::test]
async fn a_pi_that_never_pauses_holds_up_no_other_chat() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "chatter")).await.unwrap();
    for (chat, message) in [("c-2", "m-2"), ("c-3", "m-3"), ("c-4", "m-4")] {
        pi.prompt(prompt(chat, message, "hello")).await.unwrap();
        let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
        assert_eq!(done.chat, Some(chat.into()));
    }
}

/// A Pi that is going takes nothing more. A message that comes just then waits until it has gone, and
/// goes to a new one. Catches a message that is refused only because of when it came.
#[tokio::test]
async fn a_message_that_comes_as_a_pi_goes_gets_a_new_one() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "leave")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    while !work.path().join(".fake-left").exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The driver learns that nothing more comes from this Pi, which runs on for a moment.
    let moment = Duration::from_millis(50);
    while (tokio::time::timeout(moment, pi.next_event()).await).is_ok() {}
    pi.prompt(prompt("c-1", "m-2", "hello")).await.unwrap();
    let answered = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(answered.prompts, ["m-2".into()]);
}

/// What a Pi writes while the core is busy elsewhere waits in Pi's pipe, and not in the driver, so a
/// Pi that writes a great deal fills no memory (#501). It goes on once it is read again.
#[tokio::test]
async fn a_pi_that_nobody_reads_waits() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "flood")).await.unwrap();
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let read = flooded(work.path());
        assert!(read < 5, "the driver kept {read} MiB");
    }
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(flooded(work.path()), 64);
}

/// How many MiB of its flood the fake in `work` has written, which it can only as fast as it is read.
fn flooded(work: &Path) -> usize {
    let flood = std::fs::read_to_string(work.join(".fake-flood"));
    flood.unwrap_or_default().lines().count()
}

/// What a Pi writes as it starts, while a message waits for it, is held for later, but not without
/// end: one that writes far more than any chat needs is given up (#501).
#[tokio::test]
async fn a_pi_that_floods_a_request_is_given_up() {
    let (mut pi, work) = start().await;
    std::fs::write(work.path().join(".fake-start"), "flood").unwrap();
    pi.set_patience(Duration::from_secs(20));
    let refused = pi.prompt(prompt("c-1", "m-1", "hello")).await;
    assert_eq!(refused.unwrap_err(), Refusal::new(Reason::Failed));
    let read = flooded(work.path());
    assert!(read < 200, "the driver read {read} MiB in one request");
}

/// Every kind of record the driver does not know is noted for the log once, whichever chat's Pi
/// sends it (D-228).
#[tokio::test]
async fn each_unknown_kind_of_record_is_noted_once() {
    let (mut pi, _work) = start().await;
    for (chat, message) in [("c-1", "m-1"), ("c-2", "m-2")] {
        pi.prompt(prompt(chat, message, "odd")).await.unwrap();
        until(&mut pi, |e| is_turn(e, State::Done)).await;
    }
    let named = |kind: &str| Note::Unknown(Some(kind.into()));
    assert_eq!(
        pi.notes(),
        [
            named("mood"),
            named("extension_ui_request (mood)"),
            named("message_end [mood]"),
        ]
    );
}

/// A Pi that cannot say its version does not start the driver, and the driver says why (D-228).
#[tokio::test]
async fn a_pi_that_is_not_there_or_fails_says_why() {
    let work = tempfile::tempdir().unwrap();
    let setup = |program: &str, cwd: &str| Setup {
        program: program.into(),
        args: Vec::new(),
        cwd: work.path().join(cwd),
        held: work.path().join(".held"),
    };
    let missing = Pi::start(setup("/not/a/program", "")).await.err();
    let why = Unstarted::Program(std::io::ErrorKind::NotFound);
    assert_eq!(missing, Some(why));
    let nowhere = Pi::start(setup("true", "not-a-folder")).await.err();
    let why = Unstarted::Folder(std::io::ErrorKind::NotFound);
    assert_eq!(nowhere, Some(why));
    let failed = Pi::start(setup("false", "")).await.err();
    assert!(matches!(failed, Some(Unstarted::Ended(Some(s))) if s.code() == Some(1)));
    // A folder that is there and may not be entered.
    let locked = work.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok(); // as root, nothing is locked
    let kept_out = Pi::start(setup("true", "locked")).await.err();
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o700)).unwrap();
    let why = Unstarted::Folder(std::io::ErrorKind::PermissionDenied);
    assert!(readable || kept_out == Some(why), "{kept_out:?}");
}

/// A program that hangs before it says Pi's version, as one that runs Pi in a container does when
/// the container engine hangs, is given up (D-228). The paused clock runs on to the limit by itself.
#[tokio::test(start_paused = true)]
async fn a_pi_that_never_says_its_version_is_given_up() {
    let work = tempfile::tempdir().unwrap();
    let started = Pi::start(Setup {
        program: "sh".into(),
        args: vec!["-c".into(), "exec sleep 600".into()],
        cwd: work.path().into(),
        held: work.path().join(".held"),
    });
    let started = tokio::time::timeout(Duration::from_secs(3600), started).await;
    let why = started.expect("the driver gives it up").err();
    assert_eq!(why, Some(Unstarted::Silent));
}

/// One that writes without a pause instead is given up in time as well: that there is always another
/// line does not keep the wait going (#501).
#[tokio::test(start_paused = true)]
async fn a_pi_that_never_pauses_fails_to_start_in_time() {
    let work = tempfile::tempdir().unwrap();
    let started = tokio::spawn(Pi::start(Setup {
        program: "sh".into(),
        args: vec!["-c".into(), "yes & echo >up; wait".into()],
        cwd: work.path().into(),
        held: work.path().join(".held"),
    }));
    while !work.path().join("up").exists() {
        tokio::task::yield_now().await; // never idle, so the paused clock stands still
    }
    tokio::time::advance(Duration::from_secs(61)).await;
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(started.is_finished(), "start-up goes on reading");
    assert_eq!(started.await.unwrap().err(), Some(Unstarted::Silent));
}

#[tokio::test]
async fn a_session_is_its_chats_alone() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let mut other = prompt("c-2", "m-2", "hello");
    other.session = Some(session_of(&done));
    let refused = pi.prompt(other).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Invalid);

    // A slash command an extension handles starts no turn, and the next prompt's turn does not
    // claim it.
    pi.prompt(prompt("c-1", "m-4", "/fake")).await.unwrap();
    pi.prompt(prompt("c-1", "m-5", "after")).await.unwrap();
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(started.prompts, vec!["m-5".into()]);
}

#[tokio::test]
async fn a_session_that_held_messages_and_is_gone_is_not_made_again() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "die")).await.unwrap();
    let ended = until(&mut pi, |e| is_turn(e, State::Cancelled)).await;
    let session = session_of(&ended);
    std::fs::remove_file(work.path().join(".fake-sessions").join(session.as_str())).unwrap();
    let refused = pi.prompt(prompt("c-1", "m-2", "again")).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
}

/// #63: the driver remembers, across a restart of the core, the sessions it saw hold a message,
/// so one whose file was deleted while the core was down is not made again empty, and the chat
/// is told why the prompt was refused.
#[tokio::test]
async fn a_session_that_held_messages_and_is_gone_is_not_made_again_after_a_restart() {
    let work = tempfile::tempdir().unwrap();
    let mut pi = start_in(work.path(), &[]).await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let session = session_of(&done);
    drop(pi); // the core stops
    std::fs::remove_file(work.path().join(".fake-sessions").join(session.as_str())).unwrap();

    let mut pi = start_in(work.path(), &[]).await;
    let mut resume = prompt("c-1", "m-2", "again");
    resume.session = Some(session);
    let refused = pi.prompt(resume).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    assert!(
        refused.detail.is_some(),
        "the chat is told the history is gone"
    );
    let why = "it ended before it answered (exit status: 1)";
    assert_eq!(noted(&mut pi).await, [not_started(why)]);
    let prompts = std::fs::read_to_string(work.path().join(".fake-prompts")).unwrap();
    assert!(!prompts.contains("again"), "no Pi heard the prompt");
}

/// #63: a session the driver could not note, since its file could not be written, is noted when
/// the next session is seen to hold a message, so a restart still knows it.
#[tokio::test]
async fn a_note_that_could_not_be_written_is_written_later() {
    let work = tempfile::tempdir().unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_pi.py");
    let setup = Setup {
        program: "python3".into(),
        args: vec![fake.display().to_string()],
        cwd: work.path().to_path_buf(),
        held: work.path().join("later").join(".held"), // a folder not there yet
    };
    let mut pi = Pi::start(setup.clone()).await.unwrap();
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let first = session_of(&until(&mut pi, |e| is_turn(e, State::Done)).await);
    std::fs::create_dir(work.path().join("later")).unwrap();
    pi.prompt(prompt("c-2", "m-2", "hello")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    drop(pi);
    std::fs::remove_file(work.path().join(".fake-sessions").join(first.as_str())).unwrap();

    let mut pi = Pi::start(setup).await.unwrap();
    let mut resume = prompt("c-1", "m-3", "again");
    resume.session = Some(first);
    let refused = pi.prompt(resume).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
}

#[tokio::test]
async fn a_session_that_never_held_a_message_is_made_again_after_a_restart() {
    let work = tempfile::tempdir().unwrap();
    let mut pi = start_in(work.path(), &[]).await;
    let fresh = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: None,
        },
    };
    pi.control(fresh).await.unwrap();
    let started = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(started.event.body(), Body::Session(_)));
    let session = session_of(&started);
    drop(pi); // the core restarts before anyone writes; Pi wrote no file for the session

    let mut pi = start_in(work.path(), &[]).await;
    let mut resume = prompt("c-1", "m-1", "hello");
    resume.session = Some(session.clone());
    pi.prompt(resume).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(session_of(&done), session);
    assert_eq!(done.prompts, vec!["m-1".into()]);

    // The Pi that found no file for the session ended, as it should: that is nothing for the log.
    pi.prompt(prompt("c-1", "m-2", "die")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Cancelled)).await;
    assert_eq!(
        noted(&mut pi).await,
        ["in one chat, the harness ended (exit status: 1); the next message starts it again"]
    );
}

/// The log's line for a chat's Pi that did not start.
fn not_started(why: &str) -> String {
    format!("in one chat, the harness could not be started: {why}")
}

#[tokio::test]
async fn a_question_asked_as_pi_starts_fails_the_start_and_stops_pi() {
    let work = tempfile::tempdir().unwrap();
    let mut pi = start_in(work.path(), &["--ask-at-start"]).await;
    let asked = pi.prompt(prompt("c-1", "m-1", "hello"));
    let refused = tokio::time::timeout(Duration::from_secs(5), asked)
        .await
        .expect("refused at once")
        .unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    assert!(gone(work.path()).await, "the Pi that asked is stopped");
    // The question went nowhere: nobody could answer it.
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), pi.next_event()).await
        && let Some(event) = event.into_event()
    {
        assert!(!matches!(event.event.body(), Body::Question(_)));
    }
    let why = "it asked a question before it was ready";
    assert_eq!(noted(&mut pi).await, [not_started(why)]);
}

// Nobody waits for a request while a Pi starts, so the driver has to watch the time itself (D-244).
// Catches a chat that waits for good because its Pi hangs, or that stays broken afterwards.
#[tokio::test]
async fn a_pi_that_never_comes_up_is_given_up() {
    let (mut pi, work) = start().await;
    std::fs::write(work.path().join(".fake-start"), "silent").unwrap();
    pi.set_patience(Duration::from_millis(300));
    let first = prompt("c-1", "m-1", "hello");
    assert!(!pi.ready(Next::Prompt(&first)));
    pi.set_patience(Duration::from_secs(10));
    assert_eq!(until_asked(&mut pi, "c-1").await, []);
    assert!(pi.ready(Next::Prompt(&first)));
    let refused = pi.prompt(first).await.unwrap_err();
    assert_eq!(refused, Refusal::new(Reason::Failed));
    assert!(gone(work.path()).await, "the Pi that hangs is stopped");
    let why = "it did not answer in time";
    assert_eq!(noted(&mut pi).await, [not_started(why)]);

    pi.prompt(prompt("c-1", "m-2", "again")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(done.prompts, vec!["m-2".into()]);
}

// A control returns once Pi is started for it, so what comes of the start settles it later (D-244).
// Catches a new session that failed and is never settled, and a message lost for what the control
// before it asked for.
#[tokio::test]
async fn a_message_behind_a_new_session_that_failed_gets_a_pi_of_its_own() {
    let (mut pi, work) = start().await;
    std::fs::write(work.path().join(".fake-start"), "exit").unwrap();
    let fresh = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: None,
        },
    };
    pi.control(fresh).await.unwrap();
    let behind = prompt("c-1", "m-1", "hello");
    assert!(!pi.ready(Next::Prompt(&behind)));
    let failed = until_asked(&mut pi, "c-1").await;
    assert!(is_error(&failed[0]) && failed.len() == 1, "{failed:?}");
    assert_eq!(failed[0].settles, vec!["r-1".into()]);

    assert!(!pi.ready(Next::Prompt(&behind)), "another Pi starts");
    until_asked(&mut pi, "c-1").await;
    assert!(pi.ready(Next::Prompt(&behind)));
    pi.prompt(behind).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(done.prompts, vec!["m-1".into()]);
}

#[tokio::test]
async fn a_pi_that_comes_up_in_another_session_is_stopped() {
    let work = tempfile::tempdir().unwrap();
    let mut pi = start_in(work.path(), &[]).await;
    let mut resume = prompt("c-1", "m-1", "hello");
    resume.session = Some("other-1".into());
    let refused = pi.prompt(resume).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    assert!(
        gone(work.path()).await,
        "the Pi in the wrong session is stopped"
    );
    let why = "it did not open the session it was asked for";
    assert_eq!(noted(&mut pi).await, [not_started(why)]);
}

#[tokio::test]
async fn a_failed_resume_leaves_the_chats_session_as_it_was() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let session = session_of(&done);

    // The Pi started for this comes up in another session: it is stopped before the translator
    // reads its state, so the chat's session item is neither closed nor replaced.
    let mut resume = prompt("c-1", "m-2", "hello");
    resume.session = Some("other-1".into());
    let refused = pi.prompt(resume).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    assert!(
        gone(work.path()).await,
        "the Pi in the wrong session is stopped"
    );
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), pi.next_event()).await
        && let Some(event) = event.into_event()
    {
        assert!(
            !matches!(event.event.body(), Body::Session(_)),
            "the session item is left alone"
        );
    }

    pi.prompt(prompt("c-1", "m-3", "again")).await.unwrap();
    let resumed = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(session_of(&resumed), session);
}

#[tokio::test]
async fn an_answer_that_cannot_reach_pi_is_refused_and_never_shown_as_given() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "ask hangup")).await.unwrap();
    let question = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    assert_eq!(question.event.header().state, State::Waiting);
    let answer = Answer {
        request: "r-1".into(),
        item: question.event.header().item.clone(),
        by: person(),
        given: Given::Questions(vec![Reply {
            question: "q0".into(),
            options: vec!["o0".into()],
            text: None,
        }]),
    };
    let refused = pi.answer(answer).await.unwrap_err();
    assert_eq!(refused.reason, Reason::Failed);
    // Pi exits: the question closes unanswered, and nothing settles the refused answer.
    let closed = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    assert_eq!(closed.event.header().state, State::Cancelled);
    assert!(closed.settles.is_empty());
    let ended = until(&mut pi, |e| matches!(e.event.body(), Body::Turn(_))).await;
    assert_eq!(ended.event.header().state, State::Cancelled);
    assert!(ended.settles.is_empty());
}

#[tokio::test]
async fn one_compaction_at_a_time_settled_by_its_own_end() {
    let (mut pi, _work) = start().await;
    // A compaction of a session with nothing in it fails, and Pi says so with `compaction_end`
    // before its refusal, as `fixtures/recordings/pi/compact.jsonl` shows: the failed end settles
    // it, and only it, so the next is taken.
    let fresh = Control {
        request: "r-0".into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: None,
        },
    };
    pi.control(fresh).await.unwrap();
    let opened = until(&mut pi, |e| !e.settles.is_empty()).await;
    let session = session_of(&opened);
    let compact = |request: &str| Control {
        request: request.into(),
        by: person(),
        action: Action::Own {
            session: session.clone(),
            id: "compact".into(),
        },
    };
    pi.control(compact("r-f")).await.unwrap();
    let failed = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(failed.event.body(), Body::Notice(_)));
    assert!(
        failed
            .event
            .header()
            .item
            .as_str()
            .starts_with("compaction:")
    );
    assert_eq!(failed.event.header().state, State::Failed);
    assert_eq!(failed.settles, vec!["r-f".into()]);
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    loop {
        let e = next(&mut pi).await;
        assert!(
            e.settles.is_empty(),
            "the refusal after the end settles nothing"
        );
        if is_turn(&e, State::Done) {
            break;
        }
    }
    pi.control(compact("r-1")).await.unwrap();
    // A second press while the first runs is refused: Pi would abort the first.
    let again = pi.control(compact("r-2")).await.unwrap_err();
    assert_eq!(again.reason, Reason::Busy);
    // A compaction Pi starts of its own accord meanwhile settles nothing.
    pi.prompt(prompt("c-1", "m-2", "auto")).await.unwrap();
    let mut automatic = 0;
    let settled = loop {
        let event = next(&mut pi).await;
        let compaction = event
            .event
            .header()
            .item
            .as_str()
            .starts_with("compaction:");
        if !event.settles.is_empty() {
            break event;
        }
        if compaction && event.event.header().state == State::Done {
            automatic += 1;
        }
    };
    assert_eq!(automatic, 1, "the automatic compaction ended first");
    assert!(matches!(settled.event.body(), Body::Notice(_)));
    assert_eq!(settled.event.header().state, State::Done);
    assert_eq!(settled.settles, vec!["r-1".into()]);
    // Once it has ended, another may be asked for.
    pi.control(compact("r-3")).await.unwrap();
    let settled = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert_eq!(settled.settles, vec!["r-3".into()]);
}

#[tokio::test]
async fn a_prompt_sent_as_a_turn_ends_starts_the_next_turn() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Running)).await;
    // Pi finishes the turn and says so; the driver has not read that yet when the next prompt
    // goes.
    let settled = work.path().join(".fake-settled");
    for _ in 0..100 {
        if settled.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(settled.exists(), "Pi settled the turn within ten seconds");
    pi.prompt(prompt("c-1", "m-2", "again")).await.unwrap();
    let ended = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(ended.prompts, vec!["m-1".into()]);
    let next = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(next.prompts, vec!["m-2".into()]);
    let Body::Turn(turn) = next.event.body() else {
        unreachable!()
    };
    assert_eq!(turn.started_by, StartedBy::User);
    let ended = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(ended.prompts, vec!["m-2".into()]);
}

#[tokio::test]
async fn a_command_that_asks_first_does_not_hold_up_the_prompt() {
    let (mut pi, _work) = start().await;
    // Pi acknowledges this command only once its question is answered, which the core can send
    // only after the prompt has returned.
    let asked = tokio::time::timeout(
        Duration::from_secs(5),
        pi.prompt(prompt("c-1", "m-1", "/ask")),
    );
    asked.await.expect("the prompt returns").unwrap();
    let question = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    assert_eq!(question.event.header().state, State::Waiting);
    let answer = Answer {
        request: "r-1".into(),
        item: question.event.header().item.clone(),
        by: person(),
        given: Given::Questions(vec![Reply {
            question: "q0".into(),
            options: vec!["o0".into()],
            text: None,
        }]),
    };
    pi.answer(answer).await.unwrap();
    let answered = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    assert_eq!(answered.settles, vec!["r-1".into()]);
    // The command started no turn, and the next prompt's turn does not claim it.
    pi.prompt(prompt("c-1", "m-2", "after")).await.unwrap();
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    assert_eq!(started.prompts, vec!["m-2".into()]);
}

#[tokio::test]
async fn a_setting_given_the_value_it_has_is_settled_by_the_session_item() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let session = session_of(&done);
    pi.control(set("r-1", &session, "thinking", "low"))
        .await
        .unwrap();
    let edit = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(edit.event.body(), Body::Session(_)));
    assert_eq!(edit.settles, vec!["r-1".into()]);
    pi.control(set("r-2", &session, "model", "fake/m1"))
        .await
        .unwrap();
    let edit = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(matches!(edit.event.body(), Body::Session(_)));
    assert_eq!(edit.settles, vec!["r-2".into()]);
}

#[tokio::test]
async fn a_new_session_an_extension_cancels_is_settled_by_an_error() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "/veto")).await.unwrap();
    pi.prompt(prompt("c-1", "m-2", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let old = session_of(&done);
    let fresh = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::NewSession {
            chat: prompt("c-1", "m-0", "").chat,
            session: Some(old.clone()),
        },
    };
    pi.control(fresh).await.unwrap();
    let error = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(is_error(&error));
    assert_eq!(error.settles, vec!["r-1".into()]);
    // The session is unchanged, and the next turn is in it.
    pi.prompt(prompt("c-1", "m-3", "again")).await.unwrap();
    let next = until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(session_of(&next), old);
    assert!(next.settles.is_empty());
}

#[tokio::test]
async fn an_interrupt_pi_stops_before_acting_on_has_failed() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "sleep crash"))
        .await
        .unwrap();
    let started = until(&mut pi, |e| is_turn(e, State::Running)).await;
    until(&mut pi, |e| matches!(e.event.body(), Body::Tool(_))).await;
    let interrupt = Control {
        request: "r-1".into(),
        by: person(),
        action: Action::Interrupt {
            turn: started.event.header().turn.clone().unwrap(),
            subagent: None,
        },
    };
    pi.control(interrupt).await.unwrap();
    // The driver closes the turn Pi left open, and that settles nothing: Pi never showed the
    // interrupt's effect. An error says it failed.
    let ended = until(&mut pi, |e| matches!(e.event.body(), Body::Turn(_))).await;
    assert_eq!(ended.event.header().state, State::Cancelled);
    assert!(ended.settles.is_empty());
    let error = next(&mut pi).await;
    assert!(is_error(&error));
    assert_eq!(error.event.header().state, State::Failed);
    assert_eq!(error.settles, vec!["r-1".into()]);
}

#[tokio::test]
async fn a_setting_pi_stops_before_acting_on_has_failed_and_stays_failed() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let session = session_of(&done);
    pi.control(set("r-1", &session, "thinking", "crash"))
        .await
        .unwrap();
    let error = until(&mut pi, |e| !e.settles.is_empty()).await;
    assert!(is_error(&error));
    assert_eq!(error.settles, vec!["r-1".into()]);
    // A new Pi resumes the session; nothing it shows settles the failed control again.
    pi.prompt(prompt("c-1", "m-2", "again")).await.unwrap();
    loop {
        let event = next(&mut pi).await;
        assert!(event.settles.is_empty(), "settled once only");
        if is_turn(&event, State::Done) {
            break;
        }
    }
}

/// Events until the driver asks to send a file, which it gives back. None of them may show the
/// tool's dialog as a question: it is the driver's own request, not the chat's to answer.
async fn file_request(pi: &mut Pi) -> SendFile {
    loop {
        let output = tokio::time::timeout(Duration::from_secs(10), pi.next_event())
            .await
            .expect("an output in time")
            .expect("the driver goes on");
        match output {
            Output::SendFile(file) => return file,
            Output::Event(e) => assert!(
                !matches!(e.event.body(), Body::Question(_)),
                "the tool's dialog was shown as a question"
            ),
            Output::AskAgain(chat) => panic!("nobody asked about {chat:?}"),
        }
    }
}

/// The answers the fake's `send_file` tool got, in order.
fn file_replies(work: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(work.join(".fake-file-replies")).unwrap_or_default();
    (text.lines().map(|l| serde_json::from_str(l).unwrap())).collect()
}

// Pi gets the driver's `send_file` tool from its extension (D-090). The call reaches the core as a
// request for the chat that made it, with a relative path made whole from the folder Pi works in,
// and what the core says goes back to Pi as the tool's result.
#[tokio::test]
async fn a_file_the_agent_sends_goes_to_the_core_and_the_result_back_to_pi() {
    let (mut pi, work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "file:out/notes.txt"))
        .await
        .unwrap();
    let file = file_request(&mut pi).await;
    assert_eq!(file.chat, ChatId::from("c-1"));
    assert_eq!(file.path, work.path().join("out/notes.txt"));
    pi.file_sent(file.id, Ok(())).await;
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(
        file_replies(work.path()),
        vec![serde_json::json!({"sent": true, "text": "Sent."})]
    );

    // A refusal goes back with the core's words, which name no path; an absolute path stays as
    // the agent gave it.
    pi.prompt(prompt("c-1", "m-2", "file:/elsewhere/notes.txt"))
        .await
        .unwrap();
    let file = file_request(&mut pi).await;
    assert_eq!(file.path, Path::new("/elsewhere/notes.txt"));
    let refused = Refusal {
        reason: Reason::NotAllowed,
        detail: Some("the file is not in a folder the settings allow.".into()),
        unanswered: false,
        ended: false,
    };
    pi.file_sent(file.id, Err(refused)).await;
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    let text = "Not sent: the file is not in a folder the settings allow.";
    assert_eq!(
        file_replies(work.path())[1],
        serde_json::json!({"sent": false, "text": text})
    );
}

// Review of #198: the core settles a control as having had no effect once the driver hands over
// an output that reached it after the control's deadline, so the driver must hand its outputs over
// in the order they reached it (D-156). Here chat c-1's Pi shows a setting's effect while the core
// is busy, and the driver has read it but not yet handed it over when the core answers a question
// in chat c-2. The answer's edit is made then, after the effect reached the driver: it may be
// handed over first, but not as having reached the driver later than the effect behind it.
#[tokio::test]
async fn outputs_are_handed_over_in_the_order_they_reached_the_driver() {
    let (mut pi, _work) = start().await;
    pi.prompt(prompt("c-1", "m-1", "hello")).await.unwrap();
    let done = until(&mut pi, |e| is_turn(e, State::Done)).await;
    let session = session_of(&done);
    pi.prompt(prompt("c-2", "m-2", "ask")).await.unwrap();
    let question = until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    pi.control(set("r-1", &session, "thinking", "high"))
        .await
        .unwrap();
    // c-1's Pi responds, and its effect reaches the driver, while the core does other work.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let answer = Answer {
        request: "r-2".into(),
        item: question.event.header().item.clone(),
        by: person(),
        given: Given::Questions(vec![Reply {
            question: "q0".into(),
            options: vec!["o0".into()],
            text: None,
        }]),
    };
    pi.answer(answer).await.unwrap();
    let mut handed: Vec<(std::time::Instant, Option<String>)> = Vec::new();
    while !(["r-1", "r-2"].iter()).all(|r| handed.iter().any(|(_, s)| s.as_deref() == Some(*r))) {
        let event = next(&mut pi).await;
        let at = pi
            .arrived()
            .expect("the driver says when each output reached it");
        handed.push((at, event.settles.first().map(|r| r.as_str().to_string())));
        let handed = &handed;
        assert!(
            handed.windows(2).all(|w| w[0].0 <= w[1].0),
            "an output was handed over after one that reached the driver later: {handed:?}"
        );
    }
}

/// The JSON lines the fake wrote to `file` in `work`.
fn heard(work: &Path, file: &str) -> Vec<serde_json::Value> {
    let lines = std::fs::read_to_string(work.join(file)).unwrap_or_default();
    (lines.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// A file of `bytes`, as the core stages one that somebody sent.
fn staged(folder: &Path, name: &str, media_type: &str, bytes: &[u8]) -> Attachment {
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    Attachment {
        path,
        name: name.into(),
        media_type: media_type.into(),
    }
}

// D-253: every file is named with its path, and a picture goes along as Pi's own image too, in a
// prompt that starts a turn and in one that is steered into it.
#[tokio::test]
async fn files_reach_pi_by_their_path_and_pictures_as_images_too() {
    let (mut pi, work) = start().await;
    let inbox = tempfile::tempdir().unwrap();
    let place = |name: &str| inbox.path().join(name).display().to_string();
    let mut first = prompt("c-1", "m-1", "ask about these");
    first.attachments = vec![
        staged(inbox.path(), "shot.png", "IMAGE/PNG; q=1", b"a picture"),
        staged(inbox.path(), "spec.pdf", "application/pdf", b"%PDF-1.4"),
        staged(inbox.path(), "plan.svg", "image/svg+xml", b"<svg/>"),
    ];
    pi.prompt(first).await.unwrap();
    let session = session_of(&until(&mut pi, |e| is_turn(e, State::Running)).await);
    until(&mut pi, |e| matches!(e.event.body(), Body::Question(_))).await;
    // Files alone, with no words, joining the turn.
    let mut second = prompt("c-1", "m-2", "");
    second.attachments = vec![staged(inbox.path(), "cat.jpg", "image/jpeg", b"a cat")];
    pi.prompt(second).await.unwrap();
    // The fake has read the second once it has answered a request that came after it.
    pi.control(set("r-1", &session, "thinking", "high"))
        .await
        .unwrap();
    until(&mut pi, |e| e.settles.contains(&"r-1".into())).await;

    let (shot, spec, plan) = (place("shot.png"), place("spec.pdf"), place("plan.svg"));
    assert_eq!(
        heard(work.path(), ".fake-prompts"),
        [
            format!(
                "ask about these\n[attached file: shot.png (image/png) at {shot}]\n\
                 [attached file: spec.pdf (application/pdf) at {spec}]\n\
                 [attached file: plan.svg (image/svg+xml) at {plan}]"
            ),
            format!(
                "[attached file: cat.jpg (image/jpeg) at {}]",
                place("cat.jpg")
            ),
        ]
    );
    assert_eq!(
        heard(work.path(), ".fake-images"),
        [
            json!([{"type": "image", "data": "YSBwaWN0dXJl", "mimeType": "image/png"}]),
            json!([{"type": "image", "data": "YSBjYXQ=", "mimeType": "image/jpeg"}]),
        ]
    );
}

// D-253: Pi reads all up to the first space as the name of an extension's command, so a file sent
// with a slash command follows it on the same line.
#[tokio::test]
async fn a_slash_command_keeps_its_name_when_a_file_comes_with_it() {
    let (mut pi, work) = start().await;
    let inbox = tempfile::tempdir().unwrap();
    let mut command = prompt("c-1", "m-1", "/fake");
    command.attachments = vec![staged(inbox.path(), "a.txt", "", b"a")];
    pi.prompt(command).await.unwrap();
    pi.prompt(prompt("c-1", "m-2", "hello")).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    let path = inbox.path().join("a.txt").display().to_string();
    assert_eq!(
        heard(work.path(), ".fake-prompts")[0],
        format!("/fake [attached file: a.txt (application/octet-stream) at {path}]")
    );
}

// D-253: a picture over 5 MiB in base64 is named, and does not go along. One byte less does.
#[tokio::test]
async fn a_picture_that_is_too_large_is_only_named() {
    let (mut pi, work) = start().await;
    let inbox = tempfile::tempdir().unwrap();
    let most = 5 * 1024 * 1024 * 3 / 4;
    let mut large = prompt("c-1", "m-1", "hello");
    large.attachments = vec![
        staged(inbox.path(), "most.png", "image/png", &vec![0; most]),
        staged(inbox.path(), "more.png", "image/png", &vec![0; most + 1]),
        staged(inbox.path(), "none.png", "image/png", b""),
    ];
    pi.prompt(large).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    let text = heard(work.path(), ".fake-prompts")[0].to_string();
    assert_eq!(text.matches("[attached file: ").count(), 3);
    let images = &heard(work.path(), ".fake-images")[0];
    assert_eq!(images.as_array().unwrap().len(), 1);
    assert_eq!(images[0]["data"].as_str().unwrap().len(), 5 * 1024 * 1024);
}

// A picture that has gone by the time the prompt is handed over, as when the core had to make room, is
// only named: the words still arrive.
#[tokio::test]
async fn a_picture_that_has_gone_is_only_named() {
    let (mut pi, work) = start().await;
    let path = work.path().join("gone.png");
    let mut gone = prompt("c-1", "m-1", "hello");
    gone.attachments = vec![Attachment {
        path: path.clone(),
        name: "gone.png".into(),
        media_type: "image/png".into(),
    }];
    pi.prompt(gone).await.unwrap();
    until(&mut pi, |e| is_turn(e, State::Done)).await;
    assert_eq!(
        heard(work.path(), ".fake-prompts"),
        [format!(
            "hello\n[attached file: gone.png (image/png) at {}]",
            path.display()
        )]
    );
    assert!(heard(work.path(), ".fake-images").is_empty());
}

// A path that is not whole is refused, and starts no Pi.
#[tokio::test]
async fn a_file_whose_path_is_not_whole_is_refused() {
    let (mut pi, work) = start().await;
    let pid = work.path().join(".fake-pid");
    let _ = std::fs::remove_file(&pid);
    let mut part = prompt("c-1", "m-1", "hello");
    part.attachments = vec![Attachment {
        path: "spec.pdf".into(),
        name: "spec.pdf".into(),
        media_type: "application/pdf".into(),
    }];
    assert_eq!(pi.prompt(part).await.unwrap_err().reason, Reason::Invalid);
    assert!(!pid.exists());
}
