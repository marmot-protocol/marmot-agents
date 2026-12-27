//! The transport against a stand-in agent: a task that plays an ACP agent over an in-memory pipe,
//! answering as OpenCode did in the recordings. It checks what the recordings cannot: what the
//! driver sends, and that each answer and control is settled by the event that shows its effect.

use marmot_agent_acp::Acp;
use marmot_agent_driver::{
    Action, Answer, Attachment, Chat, Control, Driver, Emitted, Exit, FilesIn, Given, MidTurn,
    Next, Note, Output, Person, Prompt, Reason, Refusal, RequestId, Unstarted,
};
use marmot_agent_events::{Body, State};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, WriteHalf,
};

/// The stand-in's side of the pipe.
struct Stand {
    lines: Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
    out: WriteHalf<DuplexStream>,
}

impl Stand {
    async fn next(&mut self) -> Value {
        let line = self
            .lines
            .next_line()
            .await
            .unwrap()
            .expect("a message from the driver");
        serde_json::from_str(&line).unwrap()
    }

    async fn send(&mut self, message: Value) {
        self.out
            .write_all(message.to_string().as_bytes())
            .await
            .unwrap();
        self.out.write_all(b"\n").await.unwrap();
    }

    async fn reply(&mut self, to: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": to["id"], "result": result}))
            .await;
    }

    /// Replies when the driver has given the agent up, and may read nothing any more.
    async fn reply_late(&mut self, to: &Value, result: Value) {
        let reply = json!({"jsonrpc": "2.0", "id": to["id"], "result": result});
        let _ = self.out.write_all(format!("{reply}\n").as_bytes()).await;
    }

    async fn update(&mut self, update: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": update}}))
            .await;
    }
}

async fn connected() -> (Acp, Stand) {
    connected_agent("Stand In", json!({})).await
}

async fn connected_agent(name: &'static str, session_caps: Value) -> (Acp, Stand) {
    connected_over(1 << 16, name, session_caps).await
}

/// The same, over a pipe that holds `room` bytes each way.
async fn connected_over(room: usize, name: &'static str, session_caps: Value) -> (Acp, Stand) {
    let (driver_side, stand_side) = tokio::io::duplex(room);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greeting = tokio::spawn(async move {
        let hello = stand.next().await;
        assert_eq!(hello["method"], "initialize");
        assert_eq!(
            hello["params"]["clientCapabilities"]["elicitation"],
            json!({"form": {}})
        );
        let agent = json!({"protocolVersion": 1,
                           "agentCapabilities": {"loadSession": true, "sessionCapabilities": session_caps},
                           "agentInfo": {"name": name, "version": "1.0.0"}});
        stand.reply(&hello, agent).await;
        stand
    });
    let acp = Acp::connect(driver_read, driver_write, "/work/demo", "standin")
        .await
        .unwrap();
    (acp, greeting.await.unwrap())
}

fn person() -> Person {
    Person {
        id: "u-1".into(),
        name: "Alice".into(),
    }
}

fn prompt(text: &str) -> Prompt {
    Prompt {
        message: "m-1".into(),
        text: text.into(),
        chat: Chat {
            id: "c-1".into(),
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

/// The next event the driver hands the core.
async fn event(acp: &mut Acp) -> Emitted {
    acp.next_event()
        .await
        .and_then(Output::into_event)
        .expect("an event")
}

#[tokio::test]
async fn a_prompt_starts_a_session_and_a_turn_that_responds_to_it() {
    let (mut acp, mut stand) = connected().await;
    assert_eq!(acp.harness().version.as_deref(), Some("1.0.0"));
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        assert_eq!(new["method"], "session/new");
        assert_eq!(new["params"]["cwd"], "/work/demo");
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        // The words of a message in a group name who wrote them (D-062).
        assert_eq!(asked["params"]["prompt"][0]["text"], "Alice: hello");
        stand.update(json!({"sessionUpdate": "agent_message_chunk", "messageId": "m", "content": {"type": "text", "text": "hi"}})).await;
        stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        stand
    });
    let mut hello = prompt("hello");
    hello.chat.group = true;
    acp.prompt(hello).await.unwrap();
    let mut seen = Vec::new();
    while seen.len() < 4 {
        seen.push(event(&mut acp).await);
    }
    agent.await.unwrap();
    let kinds: Vec<(&str, State)> = seen
        .iter()
        .map(|e| {
            let kind = match e.event.body() {
                Body::Session(_) => "session",
                Body::Turn(_) => "turn",
                Body::Message(_) => "message",
                _ => "other",
            };
            (kind, e.event.header().state)
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("session", State::Running),
            ("turn", State::Running),
            ("message", State::Done),
            ("turn", State::Done)
        ]
    );
    assert_eq!(seen[0].event.header().harness, "stand-in");
    assert_eq!(seen[1].prompts, vec!["m-1".into()]);
    assert_eq!(seen[3].prompts, vec!["m-1".into()]);
}

#[tokio::test]
async fn an_approval_is_answered_and_an_interrupt_settled_by_the_turn_ending() {
    let (mut acp, mut stand) = connected().await;
    let (to_agent, mut from_test) = tokio::sync::mpsc::channel::<()>(1);
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let asked = stand.next().await;
        stand.update(json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}})).await;
        stand
            .send(json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
                "sessionId": "s1", "toolCall": {"toolCallId": "t1", "title": "ls", "kind": "execute", "rawInput": {"command": "ls"}},
                "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]}}))
            .await;
        let answered = stand.next().await;
        assert_eq!(answered["id"], 7);
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "once"}})
        );
        stand.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "in_progress"})).await;
        from_test.recv().await;
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "s1");
        stand
            .reply(&asked, json!({"stopReason": "cancelled"}))
            .await;
        stand
    });
    acp.prompt(prompt("list the files")).await.unwrap();
    let mut turn = None;
    let approval = loop {
        let e = event(&mut acp).await;
        turn = turn.or_else(|| e.event.header().turn.clone());
        if let Body::Approval(a) = e.event.body() {
            break (e.event.header().item.clone(), a.choices[0].id.clone());
        }
    };
    let turn = turn.expect("the turn");
    let answer = Answer {
        request: RequestId::from("r-1"),
        item: approval.0.clone(),
        by: person(),
        given: Given::Choice(approval.1),
    };
    acp.answer(answer).await.unwrap();
    let answered = event(&mut acp).await;
    assert!(matches!(answered.event.body(), Body::Approval(_)));
    assert_eq!(answered.settles, vec![RequestId::from("r-1")]);
    to_agent.send(()).await.unwrap();
    let stop = Control {
        request: RequestId::from("r-2"),
        by: person(),
        action: Action::Interrupt {
            turn,
            subagent: None,
        },
    };
    acp.control(stop).await.unwrap();
    let ended = loop {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Turn(_)) {
            break e;
        }
    };
    agent.await.unwrap();
    assert_eq!(ended.event.header().state, State::Cancelled);
    assert_eq!(ended.settles, vec![RequestId::from("r-2")]);
}

impl Stand {
    async fn update_in(&mut self, session: &str, update: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": update}}))
            .await;
    }

    async fn ask_permission(&mut self, id: u64, session: &str, call: &str) {
        self.update_in(session, json!({"sessionUpdate": "tool_call", "toolCallId": call, "title": "ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}})).await;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {
            "sessionId": session, "toolCall": {"toolCallId": call, "title": "ls", "kind": "execute", "rawInput": {"command": "ls"}},
            "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]}}))
            .await;
    }

    /// Sends a message as the exact text given.
    async fn send_text(&mut self, line: &str) {
        self.out.write_all(line.as_bytes()).await.unwrap();
        self.out.write_all(b"\n").await.unwrap();
    }

    /// Asserts that the driver sends nothing for `millis` milliseconds.
    async fn hears_nothing(&mut self, millis: u64) {
        let next =
            tokio::time::timeout(Duration::from_millis(millis), self.lines.next_line()).await;
        assert!(next.is_err(), "the driver sent {next:?}");
    }
}

fn prompt_in(chat: &str, message: &str, session: Option<&str>) -> Prompt {
    Prompt {
        message: message.into(),
        chat: Chat {
            id: chat.into(),
            group: false,
            name: None,
            folder: None,
        },
        session: session.map(Into::into),
        ..prompt("hello")
    }
}

/// Finish a turn before answering any title lookup.
async fn finished_turn(name: &'static str, caps: Value) -> (Acp, Stand) {
    let (mut acp, mut stand) = connected_agent(name, caps).await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        stand
    });
    let mut first = prompt("hello");
    first.chat.folder = Some("/work/chat".into());
    acp.prompt(first).await.unwrap();
    assert!(matches!(
        event(&mut acp).await.event.body(),
        Body::Session(_)
    ));
    assert_eq!(event(&mut acp).await.event.header().state, State::Running);
    assert_eq!(event(&mut acp).await.event.header().state, State::Done);
    (acp, agent.await.unwrap())
}

#[tokio::test(start_paused = true)]
async fn opencode_can_finish_before_its_title_is_ready_and_lists_other_chats_too() {
    let (mut acp, mut stand) = finished_turn("OpenCode", json!({"list": {}})).await;
    let list = stand.next().await;
    assert_eq!(list["method"], "session/list");
    assert_eq!(list["params"], json!({"cwd": "/work/chat"}));
    stand.reply(&list, json!({"sessions": [
        {"sessionId": "s1", "cwd": "/work/chat", "title": "New session - 2026-12-11T00:00:00.000Z"}
    ]})).await;
    let row = r#"{ "sessionId": "s1", "cwd": "/work/chat", "title": "Fix the build" }"#;
    let agent = tokio::spawn(async move {
        let retry = stand.next().await;
        assert_eq!(retry["method"], "session/list");
        let other = r#"{"sessionId":"s2","cwd":"/work/chat","title":"Private"}"#;
        stand
            .send_text(&format!(
                r#"{{"jsonrpc":"2.0","id":{},"result":{{"sessions":[{other},{row}]}}}}"#,
                retry["id"]
            ))
            .await;
        stand
    });
    let edit = event(&mut acp).await;
    assert_eq!(edit.chat, Some("c-1".into()));
    assert_eq!(edit.event.header().session.as_ref().unwrap().as_str(), "s1");
    assert!(
        matches!(edit.event.body(), Body::Session(s) if s.title.as_deref() == Some("Fix the build"))
    );
    assert_eq!(edit.event.native().unwrap().payload.get(), row);
    agent.await.unwrap();
}

#[tokio::test]
async fn a_late_or_refused_title_lookup_does_not_affect_a_replacement_session() {
    let (mut acp, mut stand) = finished_turn("OpenCode", json!({"list": {}})).await;
    let list = stand.next().await;
    let agent = tokio::spawn(async move {
        let load = stand.next().await;
        assert_eq!(load["method"], "session/load");
        stand.reply(&load, json!({})).await;
        stand
            .reply(
                &list,
                json!({"sessions": [
                    {"sessionId": "s1", "cwd": "/work/chat", "title": "Old"},
                    {"sessionId": "s2", "cwd": "/work/chat", "title": "Stale"}
                ]}),
            )
            .await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        let list = stand.next().await;
        stand.send(json!({"jsonrpc": "2.0", "id": list["id"], "error": {"code": -32601, "message": "Private"}})).await;
        stand
            .update_in(
                "s2",
                json!({"sessionUpdate": "session_info_update", "title": "Current"}),
            )
            .await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-2", Some("s2")))
        .await
        .unwrap();
    loop {
        let next = event(&mut acp).await;
        match next.event.body() {
            Body::Error(_) => panic!("a lookup error reached the chat"),
            Body::Session(s) if s.title.is_some() => {
                assert_eq!(s.title.as_deref(), Some("Current"));
                break;
            }
            _ => {}
        }
    }
    agent.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn only_opencode_that_offers_to_list_sessions_is_asked_for_a_title() {
    for (name, caps) in [("OpenCode", json!({})), ("Goose", json!({"list": {}}))] {
        let (_acp, mut stand) = finished_turn(name, caps).await;
        stand.hears_nothing(20).await;
    }
}

/// Two sessions can name their tool calls alike. An approval is named after its session too, so
/// an answer in one chat never answers the other chat's request.
#[tokio::test]
async fn the_same_tool_call_in_two_chats_is_two_approvals() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        for session in ["s1", "s2"] {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": session})).await;
            let asked = stand.next().await;
            assert_eq!(asked["params"]["sessionId"], session);
        }
        stand.ask_permission(10, "s1", "call_001").await;
        stand.ask_permission(20, "s2", "call_001").await;
        let answered = stand.next().await;
        assert_eq!(
            answered["id"], 10,
            "the answer goes to the first chat's request"
        );
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    acp.prompt(prompt_in("c-2", "m-2", None)).await.unwrap();
    let mut approvals = Vec::new();
    while approvals.len() < 2 {
        let e = event(&mut acp).await;
        if let Body::Approval(a) = e.event.body() {
            approvals.push((
                e.chat.clone(),
                e.event.header().item.clone(),
                a.choices[0].id.clone(),
            ));
        }
    }
    assert_ne!(approvals[0].1, approvals[1].1, "two items");
    let (_, item, choice) = approvals
        .iter()
        .find(|(chat, _, _)| chat.as_ref().map(|c| c.as_str()) == Some("c-1"))
        .cloned()
        .unwrap();
    let answer = Answer {
        request: RequestId::from("r-1"),
        item,
        by: person(),
        given: Given::Choice(choice),
    };
    acp.answer(answer).await.unwrap();
    let answered = event(&mut acp).await;
    assert_eq!(answered.chat.as_ref().map(|c| c.as_str()), Some("c-1"));
    assert_eq!(answered.settles, vec![RequestId::from("r-1")]);
    agent.await.unwrap();
}

/// After a session is loaded, Goose runs the cut-off turn by itself, says so in
/// `_meta.goose.activeRunId`, and refuses a prompt until it clears it. The driver cancels the run
/// and holds the prompt until then.
#[tokio::test]
async fn a_prompt_waits_for_goose_to_end_the_run_it_took_up() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let load = stand.next().await;
        assert_eq!(load["method"], "session/load");
        let busy = json!({"sessionUpdate": "session_info_update", "_meta": {"goose": {"activeRunId": "resume_1"}}});
        stand.update_in("s1", busy).await;
        stand.reply(&load, json!({})).await;
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        // A permission Goose asks for in the run it took up is answered as cancelled.
        stand.ask_permission(5, "s1", "call_resumed").await;
        let answered = stand.next().await;
        assert_eq!(answered["id"], 5);
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "cancelled"}})
        );
        // Longer than any pause a driver might take for idle: Goose can be silent while busy.
        stand.hears_nothing(3000).await;
        let idle = json!({"sessionUpdate": "session_info_update", "_meta": {"goose": {"activeRunId": null}}});
        stand.update_in("s1", idle).await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", Some("s1")))
        .await
        .unwrap();
    agent.await.unwrap();
}

/// A message during a turn cancels it. A permission the agent asks for after the cancel is
/// answered as cancelled at once, so the turn can end and the new prompt go.
#[tokio::test]
async fn a_permission_asked_while_cancelling_is_answered_as_cancelled() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        stand.ask_permission(9, "s1", "call_late").await;
        let answered = stand.next().await;
        assert_eq!(answered["id"], 9);
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "cancelled"}})
        );
        stand
            .reply(&first, json!({"stopReason": "cancelled"}))
            .await;
        let second = stand.next().await;
        assert_eq!(second["method"], "session/prompt");
        assert_eq!(second["params"]["prompt"][0]["text"], "again");
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let again = Prompt {
        text: "again".into(),
        ..prompt_in("c-1", "m-2", None)
    };
    acp.prompt(again).await.unwrap();
    agent.await.unwrap();
}

/// The agent reads what every chat sends from one pipe. While it has yet to read what the driver sent
/// by itself, no other chat is ready: the core would wait in it until the agent has (D-244). An answer
/// or a Stop that comes then waits before it is built, so that no permission the driver has answered
/// itself is answered twice.
#[tokio::test]
async fn what_the_agent_has_yet_to_read_goes_first() {
    for stops in [false, true] {
        let (mut acp, mut stand) = connected_over(64, "Stand In", json!({})).await;
        let agent = tokio::spawn(async move {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": "s1"})).await;
            let idle = stand.next().await;
            stand.reply(&idle, json!({"stopReason": "end_turn"})).await;
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": "s2"})).await;
            let _running = stand.next().await;
            stand.ask_permission(7, "s2", "call_001").await;
            stand
        });
        acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
        acp.prompt(prompt_in("c-2", "m-2", None)).await.unwrap();
        let (approval, choice) = loop {
            let e = event(&mut acp).await;
            if let Body::Approval(a) = e.event.body() {
                break (e.event.header().clone(), a.choices[0].id.clone());
            }
        };
        let mut stand = agent.await.unwrap();

        // It restarts the turn: the driver answers the permission as cancelled, and cancels the turn.
        assert!(!acp.ready(Next::Prompt(&prompt_in("c-2", "m-3", None))));
        let other = prompt_in("c-1", "m-4", None);
        assert!(!acp.ready(Next::Prompt(&other)));
        let asked = tokio::spawn(async move {
            let request = RequestId::from("r-1");
            let taken = if stops {
                let action = Action::Interrupt {
                    turn: approval.turn.unwrap(),
                    subagent: None,
                };
                acp.control(Control {
                    request,
                    by: person(),
                    action,
                })
                .await
            } else {
                let given = Given::Choice(choice);
                acp.answer(Answer {
                    request,
                    item: approval.item,
                    by: person(),
                    given,
                })
                .await
            };
            (taken.is_ok(), acp)
        });
        let answered = stand.next().await;
        assert_eq!(
            (&answered["id"], &answered["result"]["outcome"]["outcome"]),
            (&json!(7), &json!("cancelled"))
        );
        for _ in 0..=usize::from(stops) {
            assert_eq!(stand.next().await["method"], "session/cancel");
        }
        let (taken, mut acp) = asked.await.unwrap();
        assert_eq!(taken, stops, "the answer comes too late");
        while let Output::Event(_) = acp.next_event().await.expect("the agent is there") {}
        assert!(acp.ready(Next::Prompt(&other)));
    }
}

/// A setting changed to the value it has is settled by the agent's reply.
#[tokio::test]
async fn a_setting_that_changes_nothing_is_settled_by_the_reply() {
    let (mut acp, mut stand) = connected().await;
    let options = json!([{"id": "model", "name": "Model", "category": "model", "type": "select",
                          "currentValue": "a", "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}]}]);
    let config = options.clone();
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand
            .reply(&new, json!({"sessionId": "s1", "configOptions": config}))
            .await;
        stand.next().await; // the prompt
        let set = stand.next().await;
        assert_eq!(set["method"], "session/set_config_option");
        assert_eq!(set["params"]["value"], "a");
        // Text the translator holds until something else arrives: the reply flushes it first.
        let chunk = json!({"sessionUpdate": "agent_message_chunk", "messageId": "m", "content": {"type": "text", "text": "thinking aloud"}});
        stand.update_in("s1", chunk).await;
        stand.reply(&set, json!({"configOptions": config})).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let set = Control {
        request: RequestId::from("r-3"),
        by: person(),
        action: Action::Set {
            session: "s1".into(),
            setting: "model".into(),
            value: "a".into(),
        },
    };
    acp.control(set).await.unwrap();
    let settled = loop {
        let e = event(&mut acp).await;
        if !e.settles.is_empty() {
            break e;
        }
    };
    assert!(matches!(settled.event.body(), Body::Session(_)));
    assert_eq!(settled.settles, vec![RequestId::from("r-3")]);
    agent.await.unwrap();
    let _ = options;
}

/// A stand-in that, like Cursor, does not name itself.
async fn connected_as_cursor() -> (Acp, Stand) {
    let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greeting = tokio::spawn(async move {
        let hello = stand.next().await;
        stand
            .reply(
                &hello,
                json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}),
            )
            .await;
        stand
    });
    let acp = Acp::connect(driver_read, driver_write, "/work/demo", "cursor")
        .await
        .unwrap();
    (acp, greeting.await.unwrap())
}

/// Cursor's to-do list comes in a request that names its tool call and no session, as in
/// `fixtures/recordings/acp/cursor/plan.jsonl`. It goes to the chat whose session has that call.
#[tokio::test]
async fn cursors_to_do_list_reaches_the_chat_of_its_tool_call() {
    let (mut acp, mut stand) = connected_as_cursor().await;
    let call = "call-1-0\nfc_1_0";
    let agent = tokio::spawn(async move {
        for session in ["s1", "s2"] {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": session})).await;
            stand.next().await; // the prompt
        }
        let todo = json!({"sessionUpdate": "tool_call", "toolCallId": call, "title": "Update TODOs", "kind": "other", "status": "pending", "rawInput": {"_toolName": "updateTodos"}});
        stand.update_in("s2", todo).await;
        stand
            .send(
                json!({"jsonrpc": "2.0", "id": 0, "method": "cursor/update_todos", "params": {
                "toolCallId": call, "merge": false,
                "todos": [{"id": "1", "content": "Read greet.py", "status": "in_progress"}]}}),
            )
            .await;
        let taken = stand.next().await;
        assert_eq!(taken, json!({"jsonrpc": "2.0", "id": 0, "result": {}}));
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    acp.prompt(prompt_in("c-2", "m-2", None)).await.unwrap();
    let plan = loop {
        let e = event(&mut acp).await;
        assert!(
            !matches!(e.event.body(), Body::Tool(_)),
            "the to-do tool is not a tool item"
        );
        if matches!(e.event.body(), Body::Plan(_)) {
            break e;
        }
    };
    assert_eq!(plan.chat.as_ref().map(|c| c.as_str()), Some("c-2"));
    assert_eq!(plan.event.header().text, "[ ] Read greet.py");
    agent.await.unwrap();
}

/// A session request the agent never answers ends the connection once its chat has waited its time,
/// though nobody waits for a request (D-244), and a late reply cannot install a session. That chat's
/// message is refused as failed, so the chat is told. The message of a chat that has waited for less
/// goes to the next driver (D-139).
#[tokio::test]
async fn a_session_request_never_answered_ends_the_connection() {
    let (mut acp, mut stand) = connected().await;
    let first = prompt_in("c-1", "m-1", None);
    let later = prompt_in("c-2", "m-2", None);
    acp.set_patience(Duration::from_millis(200));
    assert!(!acp.ready(Next::Prompt(&first)));
    acp.set_patience(Duration::from_secs(10));
    assert!(!acp.ready(Next::Prompt(&later)));
    let output = acp.next_event().await;
    assert!(matches!(&output, Some(Output::AskAgain(chat)) if chat.as_str() == "c-1"));
    let new = stand.next().await;
    assert_eq!(new["method"], "session/new");
    stand.reply_late(&new, json!({"sessionId": "s1"})).await;
    assert!(acp.ready(Next::Prompt(&first)));
    let told = acp.prompt(first).await;
    assert_eq!(told, Err(Refusal::new(Reason::Failed)));
    assert!(
        acp.next_event().await.is_none(),
        "no session from the late reply, and chat 2 is not told"
    );
    assert_eq!(acp.prompt(later).await, Err(Refusal::ended()));
    assert_eq!(acp.exit().await, Some(Exit::GivenUp));
}

/// An agent that ends says how, by its exit code, also when it ends while it is asked something:
/// the driver did not end it (D-228).
#[tokio::test]
async fn an_agent_that_ends_during_a_request_gives_its_exit_code() {
    let script = "read hello\n\
         id=$(printf %s \"$hello\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/')\n\
         printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1}}\\n' \"$id\"\n\
         read asked\nexit 3\n";
    let command = ["sh".into(), "-c".into(), script.into()];
    let mut acp = Acp::start(&command, "/", "standin").await.unwrap();
    let refused = acp.prompt(prompt_in("c-1", "m-1", None)).await;
    assert!(refused.is_err());
    assert!(acp.next_event().await.is_none());
    let Some(Exit::Ended(Some(status))) = acp.exit().await else {
        panic!("the agent ended by itself");
    };
    assert_eq!(status.code(), Some(3));
}

/// An agent that does not start says why, with the code of its refusal and none of its words
/// (D-071, D-228). `says_why.rs` in the core runs one that is not there and one that ends.
#[tokio::test]
async fn an_agent_that_does_not_start_says_why() {
    let command = ["sh".into(), "-c".into(), "exit 4".into()];
    let started = Acp::start(&command, "/not/a/folder", "standin").await;
    let missing = Unstarted::Folder(std::io::ErrorKind::NotFound);
    assert_eq!(started.err(), Some(missing));

    let refuses = "read hello\n\
         id=$(printf %s \"$hello\" | sed 's/.*\"id\":\\([0-9]*\\).*/\\1/')\n\
         printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32000,\"message\":\"see /home\"}}\\n' \"$id\"\n";
    let command = ["sh".into(), "-c".into(), refuses.into()];
    let refused = Acp::start(&command, "/", "standin").await.err();
    assert_eq!(refused, Some(Unstarted::Refused(Some(-32000))));
}

/// What an agent writes that never pauses: there is always another line.
struct Chatter(tokio::io::Repeat);

impl tokio::io::AsyncRead for Chatter {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let read = std::pin::Pin::new(&mut self.0).poll_read(cx, buf);
        if let Some(end) = buf.filled_mut().last_mut() {
            *end = b'\n';
        }
        read
    }
}

/// An agent that writes without a pause as it starts is given up in time as well: that there is
/// always another line does not keep the wait going, and the log can say why it did not start.
#[tokio::test(start_paused = true)]
async fn an_agent_that_never_pauses_fails_to_start_in_time() {
    let endless = Chatter(tokio::io::repeat(b' '));
    let started = tokio::spawn(async move {
        Acp::connect(endless, tokio::io::sink(), "/work/demo", "standin").await
    });
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(61)).await;
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert!(started.is_finished(), "start-up goes on reading");
    assert_eq!(started.await.unwrap().err(), Some(Unstarted::Silent));
}

/// The first line an agent writes can hold half of an emoji as well as any other, and the agent starts.
#[tokio::test]
async fn a_greeting_with_half_of_an_emoji_is_read() {
    let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greets = async {
        let id = stand.next().await["id"].clone();
        let result = r#"{"protocolVersion":1,"agentInfo":{"name":"\ud83d","version":"1.0.0"}}"#;
        let greeting = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
        stand.send_text(&greeting).await;
    };
    let connects = Acp::connect(driver_read, driver_write, "/work/demo", "standin");
    let (acp, ()) = tokio::join!(connects, greets);
    assert_eq!(acp.err(), None);
}

/// Every kind of message the driver does not know is noted for the log once, whichever chats it
/// comes in, and one that names no chat too (D-228).
#[tokio::test]
async fn each_unknown_kind_of_message_is_noted_once() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        for session in ["s1", "s2"] {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": session})).await;
            let asked = stand.next().await;
            let params = json!({"sessionId": session, "update": {"sessionUpdate": "mood"}});
            for message in [
                json!({"jsonrpc": "2.0", "method": "session/update", "params": params}),
                json!({"jsonrpc": "2.0", "method": "standin/new", "params": {"sessionId": session}}),
                json!({"jsonrpc": "2.0", "method": "standin/bare", "params": {}}),
            ] {
                stand.send(message).await;
            }
            stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        }
        stand
    });
    for (chat, message) in [("c-1", "m-1"), ("c-2", "m-2")] {
        acp.prompt(prompt_in(chat, message, None)).await.unwrap();
        while event(&mut acp).await.event.header().state != State::Done {}
    }
    let named = |kind: &str| Note::Unknown(Some(kind.into()));
    assert_eq!(
        acp.notes(),
        [
            named("session/update [mood]"),
            named("standin/new"),
            named("standin/bare")
        ]
    );
    assert_eq!(acp.notes(), [], "each is noted once");
    drop(agent.await.unwrap());
    assert!(acp.next_event().await.is_none());
    assert_eq!(acp.exit().await, Some(Exit::Ended(None)));
}

/// A request id may be spelled with escapes: `"\u0061"` is the id `"a"`. The driver must know
/// the request it showed, however its id was spelled, and answer it once, when the person does.
#[tokio::test]
async fn a_request_with_an_escaped_id_is_answered_once() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let _asked = stand.next().await;
        stand.update(json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}})).await;
        stand
            .send_text(r#"{"jsonrpc":"2.0","id":"\u0061","method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","title":"ls","kind":"execute","rawInput":{"command":"ls"}},"options":[{"optionId":"once","name":"Allow once","kind":"allow_once"}]}}"#)
            .await;
        let answered = stand.next().await;
        assert_eq!(answered["id"], "a");
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "once"}}),
            "the request is answered as the person answered it"
        );
        stand.hears_nothing(500).await;
        stand
    });
    acp.prompt(prompt("list the files")).await.unwrap();
    let approval = loop {
        let e = event(&mut acp).await;
        if let Body::Approval(a) = e.event.body() {
            break (e.event.header().item.clone(), a.choices[0].id.clone());
        }
    };
    let answer = Answer {
        request: RequestId::from("r-1"),
        item: approval.0,
        by: person(),
        given: Given::Choice(approval.1),
    };
    acp.answer(answer).await.unwrap();
    let answered = event(&mut acp).await;
    assert_eq!(answered.settles, vec![RequestId::from("r-1")]);
    agent.await.unwrap();
}

/// A request from a session no chat has taken is answered all the same, so the agent does not
/// wait for ever. One that comes while a session is being picked is held, since the session being
/// picked can speak before the reply that picks it; when the reply names another session, the
/// request is refused as the official ACP library refuses a request for a session it does not
/// have: -32002, resource not found, with the session in `data`. So is one that comes when no
/// session is being picked. One from the session the reply names, held with it, is the chat's,
/// and takes the person's answer.
#[tokio::test]
async fn a_request_from_a_session_no_chat_has_is_refused_as_not_found() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let wait = Duration::from_secs(5);
        let new = stand.next().await;
        assert_eq!(new["method"], "session/new");
        stand.ask_permission(30, "s-gone", "t1").await;
        stand.ask_permission(29, "s1", "t0").await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let mut heard = Vec::new();
        while heard.len() < 3 {
            let next = tokio::time::timeout(wait, stand.next()).await;
            heard.push(next.expect("the driver answers both requests held while picking"));
        }
        let answered = heard.iter().find(|m| m["id"] == 29);
        let answered = answered.expect("the chat's request is answered");
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "once"}}),
            "the chat's request takes the person's answer"
        );
        let prompted = heard.iter().find(|m| m["method"] == "session/prompt");
        let prompted = prompted.expect("the prompt").clone();
        let refused = heard.iter().find(|m| m["id"] == 30);
        let refused = refused.expect("the held request is answered");
        let not_found = json!({"code": -32002, "message": "Resource not found",
                               "data": {"sessionId": "s-gone"}});
        assert_eq!(refused["error"], not_found, "held while picking");
        stand.ask_permission(31, "s-gone", "t2").await;
        let refused = tokio::time::timeout(wait, stand.next()).await;
        let refused = refused.expect("the driver answers a request for no chat's session");
        assert_eq!(refused["id"], 31);
        let not_found = json!({"code": -32002, "message": "Resource not found",
                               "data": {"sessionId": "s-gone"}});
        assert_eq!(refused["error"], not_found, "with no session being picked");
        stand
            .reply(&prompted, json!({"stopReason": "end_turn"}))
            .await;
        stand
    });
    acp.prompt(prompt("hello")).await.unwrap();
    let mut asked = 0;
    loop {
        let e = event(&mut acp).await;
        if let Body::Approval(a) = e.event.body()
            && e.event.header().state == State::Waiting
        {
            asked += 1;
            let answer = Answer {
                request: RequestId::from("r-1"),
                item: e.event.header().item.clone(),
                by: person(),
                given: Given::Choice(a.choices[0].id.clone()),
            };
            acp.answer(answer).await.unwrap();
        }
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == State::Done {
            break;
        }
    }
    agent.await.unwrap();
    assert_eq!(asked, 1, "only the chat's request reaches it");
}

/// What a session being picked says before the reply that picks it goes to its chat once the reply
/// comes, whether it names its session or only a tool call of it, and whether or not another chat gets
/// its session in between. Here Cursor's to-do list, which names only its tool call, comes after that
/// call and before the reply to `session/new`: it is the chat's plan, and taken.
#[tokio::test]
async fn a_message_naming_only_its_tool_call_before_the_session_is_picked_reaches_the_chat() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let wait = Duration::from_secs(5);
        let another = stand.next().await;
        let new = stand.next().await;
        assert_eq!(new["method"], "session/new");
        stand
            .update(
                json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Plan",
                            "kind": "other", "status": "completed"}),
            )
            .await;
        stand
            .send(
                json!({"jsonrpc": "2.0", "id": 40, "method": "cursor/update_todos", "params": {
                "toolCallId": "t1", "merge": false,
                "todos": [{"id": "1", "content": "Read", "status": "in_progress"}]}}),
            )
            .await;
        stand.reply(&another, json!({"sessionId": "s2"})).await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let mut heard = Vec::new();
        while heard.len() < 2 {
            let next = tokio::time::timeout(wait, stand.next()).await;
            heard.push(next.expect("the driver takes the list and prompts"));
        }
        let taken = heard
            .iter()
            .find(|m| m["id"] == 40)
            .expect("the list is answered");
        assert_eq!(taken["result"], json!({}));
        let prompted = heard.iter().find(|m| m["method"] == "session/prompt");
        let prompted = prompted.expect("the prompt").clone();
        stand
            .reply(&prompted, json!({"stopReason": "end_turn"}))
            .await;
        stand
    });
    assert!(!acp.ready(Next::Prompt(&prompt_in("c-2", "m-2", None))));
    acp.prompt(prompt("hello")).await.unwrap();
    let mut planned = false;
    loop {
        let output = acp.next_event().await.expect("the agent is there");
        let Some(e) = output.into_event() else {
            continue; // the other chat is ready
        };
        planned |= matches!(e.event.body(), Body::Plan(_));
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == State::Done {
            break;
        }
    }
    agent.await.unwrap();
    assert!(planned, "the to-do list reaches the chat as its plan");
}

/// A stand-in that says, as OpenCode does, that it takes a message into a running turn.
async fn connected_steering() -> (Acp, Stand) {
    let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greeting = tokio::spawn(async move {
        let hello = stand.next().await;
        let agent = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
                           "_meta": {"steering": {"supported": true}},
                           "agentInfo": {"name": "Stand In", "version": "1.0.0"}});
        stand.reply(&hello, agent).await;
        stand
    });
    let acp = Acp::connect(driver_read, driver_write, "/work/demo", "standin")
        .await
        .unwrap();
    (acp, greeting.await.unwrap())
}

/// #269. An agent that announces steering is sent a message that comes during a turn with
/// `_session/steering`, and the turn goes on: nothing is cancelled, and the turn names both
/// prompts once the agent has said it took the second. An agent that announces nothing has its
/// turn restarted, as before.
#[tokio::test]
async fn a_message_during_a_turn_joins_it_when_the_agent_takes_steering() {
    let (plain, _stand) = connected().await;
    assert_eq!(plain.capabilities().mid_turn, MidTurn::Restart);
    let (mut acp, mut stand) = connected_steering().await;
    assert_eq!(acp.capabilities().mid_turn, MidTurn::Fold);
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let steer = stand.next().await;
        assert_eq!(steer["method"], "_session/steering");
        assert_eq!(steer["params"]["sessionId"], "s1");
        assert_eq!(steer["params"]["prompt"][0]["text"], "again");
        stand.reply(&steer, json!({"outcome": "injected"})).await;
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let again = Prompt {
        text: "again".into(),
        ..prompt_in("c-1", "m-2", None)
    };
    acp.prompt(again).await.unwrap();
    let ended = loop {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == State::Done {
            break e;
        }
    };
    assert_eq!(ended.prompts, vec!["m-1".into(), "m-2".into()]);
    agent.await.unwrap();
}

/// A steer the agent does not take, because its turn had just ended, goes as a prompt of its own:
/// the message is not lost, and it starts the next turn.
#[tokio::test]
async fn a_steer_the_agent_does_not_take_goes_as_a_prompt() {
    let (mut acp, mut stand) = connected_steering().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let steer = stand.next().await;
        assert_eq!(steer["method"], "_session/steering");
        let idle = json!({"outcome": "promptRequired", "reason": "noRunningTurn"});
        stand.reply(&steer, idle).await;
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        let mut next = stand.next().await;
        if next["method"] == "session/cancel" {
            next = stand.next().await; // of a turn already over: nothing to stop
        }
        assert_eq!(next["method"], "session/prompt");
        assert_eq!(next["params"]["prompt"][0]["text"], "again");
        stand.reply(&next, json!({"stopReason": "end_turn"})).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let again = Prompt {
        text: "again".into(),
        ..prompt_in("c-1", "m-2", None)
    };
    acp.prompt(again).await.unwrap();
    let mut turns = Vec::new();
    while turns.len() < 2 {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state == State::Done {
            turns.push(e.prompts);
        }
    }
    assert_eq!(turns, vec![vec!["m-1".into()], vec!["m-2".into()]]);
    agent.await.unwrap();
}

/// Steering is for words. OpenCode reads a steered message as plain text and runs no command
/// from it, and a turn already being stopped would end with the message in it: a slash command,
/// and a message that comes after a Stop, restart the turn as they would without steering.
#[tokio::test]
async fn a_command_and_a_message_after_a_stop_are_not_steered() {
    for (text, stopped) in [("/compact", false), ("again", true)] {
        let (mut acp, mut stand) = connected_steering().await;
        let agent = tokio::spawn(async move {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": "s1"})).await;
            let first = stand.next().await;
            let cancel = stand.next().await;
            assert_eq!(cancel["method"], "session/cancel", "{text}");
            if stopped {
                let again = stand.next().await;
                assert_eq!(again["method"], "session/cancel", "{text}");
            }
            let cancelled = json!({"stopReason": "cancelled"});
            stand.reply(&first, cancelled).await;
            let second = stand.next().await;
            assert_eq!(second["method"], "session/prompt", "{text}");
            assert_eq!(second["params"]["prompt"][0]["text"], text);
            stand
        });
        acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
        if stopped {
            let turn = loop {
                let e = event(&mut acp).await;
                if let Some(turn) = e.event.header().turn.clone() {
                    break turn;
                }
            };
            let stop = Control {
                request: RequestId::from("r-1"),
                by: person(),
                action: Action::Interrupt {
                    turn,
                    subagent: None,
                },
            };
            acp.control(stop).await.unwrap();
        }
        let next = Prompt {
            text: text.into(),
            ..prompt_in("c-1", "m-2", None)
        };
        acp.prompt(next).await.unwrap();
        agent.await.unwrap();
    }
}

/// A steer the agent took is never handed to it again, even when the turn's end is read before
/// the agent's word on the steer.
#[tokio::test]
async fn a_steer_taken_as_its_turn_ends_is_not_sent_again() {
    let (mut acp, mut stand) = connected_steering().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let steer = stand.next().await;
        assert_eq!(steer["method"], "_session/steering");
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        stand.reply(&steer, json!({"outcome": "injected"})).await;
        stand.hears_nothing(300).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    acp.prompt(prompt_in("c-1", "m-2", None)).await.unwrap();
    agent.await.unwrap();
}

/// A steer the agent never answers may have been taken or not, and the driver has told the core
/// it failed: the connection ends, so a late answer changes nothing (D-066).
#[tokio::test]
async fn a_steer_never_answered_ends_the_connection() {
    let (mut acp, mut stand) = connected_steering().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let _first = stand.next().await;
        let steer = stand.next().await;
        (stand, steer)
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    acp.set_patience(Duration::from_millis(200));
    let refused = acp.prompt(prompt_in("c-1", "m-2", None)).await;
    assert!(refused.is_err());
    let (mut stand, steer) = agent.await.unwrap();
    assert_eq!(steer["method"], "_session/steering");
    (stand.reply_late(&steer, json!({"outcome": "injected"}))).await;
    let refused = acp.prompt(prompt_in("c-1", "m-3", None)).await;
    assert_eq!(refused.unwrap_err(), Refusal::ended());
}

/// An agent that did not take the steer, and then never ends the turn the driver cancels instead, is
/// given up as well. But it was sent the message, so the message does not wait for the next driver: it
/// is refused as failed, and the person told (D-180).
#[tokio::test(start_paused = true)]
async fn a_steer_not_taken_in_a_turn_that_never_ends_is_refused_as_failed() {
    let (mut acp, mut stand) = connected_steering().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let _first = stand.next().await;
        let steer = stand.next().await;
        assert_eq!(steer["method"], "_session/steering");
        let idle = json!({"outcome": "promptRequired", "reason": "noRunningTurn"});
        stand.reply(&steer, idle).await;
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let refused = acp.prompt(prompt_in("c-1", "m-2", None)).await;
    let told = Refusal::new(Reason::Failed);
    assert_eq!(refused.unwrap_err(), told, "the message is not kept");
    let _stand = agent.await.unwrap();
    let refused = acp.prompt(prompt_in("c-1", "m-3", None)).await;
    assert_eq!(refused.unwrap_err(), Refusal::ended());
}

/// An agent that writes without a pause is given up in time as well: that there is always more to
/// read does not keep the wait going. The wait for a steer, which holds up every chat, ends after a
/// minute even so, and the wait for a cancelled turn after two at the latest.
#[tokio::test(start_paused = true)]
async fn an_agent_that_never_pauses_does_not_outlast_the_wait() {
    let failed = Refusal::new(Reason::Failed);
    for (steers, minutes, told) in [(true, 1, failed), (false, 2, Refusal::ended())] {
        let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(stand_side);
        let mut stand = Stand {
            lines: BufReader::new(read).lines(),
            out: write,
        };
        let agent = tokio::spawn(async move {
            let hello = stand.next().await;
            let steering = json!({"steering": {"supported": steers}});
            let agent = json!({"protocolVersion": 1, "_meta": steering});
            stand.reply(&hello, agent).await;
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": "s1"})).await;
            let _first = stand.next().await;
            stand.out.shutdown().await.unwrap();
            stand
        });
        // Once the stand-in has closed its side, there are lines without end.
        let (driver_read, driver_write) = tokio::io::split(driver_side);
        let output = driver_read.chain(Chatter(tokio::io::repeat(b' ')));
        let mut acp = Acp::connect(output, driver_write, "/work/demo", "standin")
            .await
            .unwrap();
        acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
        let _stand = agent.await.unwrap();
        let next = tokio::spawn(async move { acp.prompt(prompt_in("c-1", "m-2", None)).await });
        for _ in 0..minutes {
            tokio::task::yield_now().await;
            assert!(!next.is_finished(), "it is given up too early");
            tokio::time::advance(Duration::from_secs(61)).await;
        }
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert!(next.is_finished(), "the driver goes on reading");
        assert_eq!(next.await.unwrap().unwrap_err(), told);
    }
}

/// What an agent writes while one of the core's requests waits for its word is held for later, but
/// not without end: one that writes far more than any answer needs is given up (#501). That counts
/// also what it says of a session that no chat has yet, while one is being opened.
#[tokio::test]
async fn an_agent_that_floods_a_request_is_given_up() {
    for session in ["s1", "no chat's yet"] {
        let (mut acp, mut stand) = connected_steering().await;
        acp.set_patience(Duration::from_secs(20));
        let flood = tokio::spawn(async move {
            let new = stand.next().await;
            stand.reply(&new, json!({"sessionId": "s1"})).await;
            let _first = stand.next().await;
            assert_eq!(stand.next().await["method"], "session/new"); // it answers neither this
            assert_eq!(stand.next().await["method"], "_session/steering"); // nor this
            let command = "x".repeat(1 << 20);
            for taken in 0..300 {
                let call = json!({"sessionUpdate": "tool_call", "toolCallId": format!("t{taken}"),
                                  "title": "yes", "kind": "execute", "status": "pending",
                                  "rawInput": {"command": command}});
                let line = json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": call}});
                let written = stand.out.write_all(format!("{line}\n").as_bytes()).await;
                if written.is_err() {
                    return taken;
                }
            }
            300
        });
        acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
        assert!(!acp.ready(Next::Prompt(&prompt_in("c-2", "m-2", None))));
        let refused = acp.prompt(prompt_in("c-1", "m-3", None)).await;
        assert_eq!(refused.unwrap_err(), Refusal::new(Reason::Failed));
        let taken = flood.await.unwrap();
        assert!(taken < 200, "the driver read {taken} MiB of {session}");
    }
}

/// What an agent says of a session before the driver knows whose it is counts only until that is
/// known, whether a chat gets the session or none does. Catches a healthy agent that is given up for all
/// it said, session by session, since it started.
#[tokio::test]
async fn what_is_said_before_a_session_is_open_counts_only_until_then() {
    let (mut acp, mut stand) = connected().await;
    let agent = tokio::spawn(async move {
        let long = json!({"sessionUpdate": "filler", "filler": "x".repeat(1 << 20)});
        for (opened, named) in [("s1", "s1"), ("s2", "no chat's"), ("s3", "s3")] {
            let new = stand.next().await;
            assert_eq!(new["method"], "session/new");
            // Two such floods are more than the driver keeps.
            for _ in 0..33 {
                stand.update_in(named, long.clone()).await;
            }
            stand.reply(&new, json!({"sessionId": opened})).await;
            assert_eq!(stand.next().await["method"], "session/prompt");
        }
    });
    for chat in ["c-1", "c-2", "c-3"] {
        let opened = acp.prompt(prompt_in(chat, "m-1", None)).await;
        assert_eq!(opened, Ok(()), "in {chat}");
    }
    agent.await.unwrap();
}

/// A stand-in that names itself as Antigravity at `version`.
async fn connected_antigravity(version: &'static str) -> (Acp, Stand) {
    let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greeting = tokio::spawn(async move {
        let hello = stand.next().await;
        let agent = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
                           "agentInfo": {"name": "Antigravity ACP Server", "version": version}});
        stand.reply(&hello, agent).await;
        stand
    });
    let acp = Acp::connect(driver_read, driver_write, "/work/demo", "antigravity")
        .await
        .unwrap();
    (acp, greeting.await.unwrap())
}

fn command_update(status: &str) -> Value {
    json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "title": "sleep 20",
           "kind": "execute", "status": status})
}

/// #377. Antigravity from 1.5.28 takes a second `session/prompt` into the running turn, so a message
/// during a turn is sent as one, and nothing is cancelled: the command runs on, and the turn stays
/// open, with both messages, until the agent has answered the second.
#[tokio::test]
async fn antigravity_takes_a_message_during_a_turn_as_a_second_prompt() {
    let (old, _stand) = connected_antigravity("1.5.18").await;
    assert_eq!(old.capabilities().mid_turn, MidTurn::Restart);
    let (mut acp, mut stand) = connected_antigravity("1.5.30").await;
    assert_eq!(acp.capabilities().mid_turn, MidTurn::Fold);
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        stand.update(command_update("in_progress")).await;
        let second = stand.next().await;
        assert_eq!(second["method"], "session/prompt");
        assert_eq!(second["params"]["sessionId"], "s1");
        assert_eq!(second["params"]["prompt"][0]["text"], "again");
        // As agy 1.5.30 does: the first is answered at once, and its work goes on.
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        stand.update(command_update("completed")).await;
        stand
            .reply(&second, json!({"stopReason": "end_turn"}))
            .await;
        stand.hears_nothing(200).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    loop {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Tool(_)) {
            break;
        }
    }
    let again = Prompt {
        text: "again".into(),
        ..prompt_in("c-1", "m-2", None)
    };
    acp.prompt(again).await.unwrap();
    let mut seen = Vec::new();
    let ended = loop {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state != State::Running {
            break e;
        }
        seen.push(e);
    };
    assert_eq!(ended.event.header().state, State::Done);
    assert_eq!(ended.prompts, vec!["m-1".into(), "m-2".into()]);
    let tools: Vec<State> = seen
        .iter()
        .filter(|e| matches!(e.event.body(), Body::Tool(_)))
        .map(|e| e.event.header().state)
        .collect();
    assert_eq!(tools, vec![State::Done], "the command was not closed early");
    agent.await.unwrap();
}

/// A Stop still cancels, and ends the turn that the second prompt took over, naming both messages.
#[tokio::test]
async fn a_stop_after_a_second_prompt_cancels_the_turn_it_took_over() {
    let (mut acp, mut stand) = connected_antigravity("1.5.30").await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let second = stand.next().await;
        assert_eq!(second["method"], "session/prompt");
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        stand
            .reply(&second, json!({"stopReason": "cancelled"}))
            .await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    let turn = loop {
        let e = event(&mut acp).await;
        if let Some(turn) = e.event.header().turn.clone() {
            break turn;
        }
    };
    acp.prompt(prompt_in("c-1", "m-2", None)).await.unwrap();
    let stop = Control {
        request: RequestId::from("r-1"),
        by: person(),
        action: Action::Interrupt {
            turn,
            subagent: None,
        },
    };
    acp.control(stop).await.unwrap();
    let ended = loop {
        let e = event(&mut acp).await;
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state != State::Running {
            break e;
        }
    };
    assert_eq!(ended.event.header().state, State::Cancelled);
    assert_eq!(ended.prompts, vec!["m-1".into(), "m-2".into()]);
    assert_eq!(ended.settles, vec![RequestId::from("r-1")]);
    agent.await.unwrap();
}

/// Antigravity refuses a second prompt while the first waits on a permission. The driver knows of
/// the permission, so it does not send one: the permission is answered as cancelled, the turn is
/// cancelled, and the message starts the next turn, as for an agent that cannot take one.
#[tokio::test]
async fn a_message_while_antigravity_waits_on_a_permission_cancels_first() {
    let (mut acp, mut stand) = connected_antigravity("1.5.30").await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        stand.update(json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}})).await;
        stand
            .send(json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
                "sessionId": "s1", "toolCall": {"toolCallId": "t1", "title": "ls", "kind": "execute", "rawInput": {"command": "ls"}},
                "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]}}))
            .await;
        let answered = stand.next().await;
        assert_eq!(answered["id"], 7);
        assert_eq!(
            answered["result"],
            json!({"outcome": {"outcome": "cancelled"}})
        );
        let cancel = stand.next().await;
        assert_eq!(cancel["method"], "session/cancel");
        stand
            .reply(&first, json!({"stopReason": "cancelled"}))
            .await;
        let second = stand.next().await;
        assert_eq!(second["method"], "session/prompt");
        assert_eq!(second["params"]["prompt"][0]["text"], "again");
        stand
            .reply(&second, json!({"stopReason": "end_turn"}))
            .await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    loop {
        if matches!(event(&mut acp).await.event.body(), Body::Approval(_)) {
            break;
        }
    }
    let again = Prompt {
        text: "again".into(),
        ..prompt_in("c-1", "m-2", None)
    };
    acp.prompt(again).await.unwrap();
    agent.await.unwrap();
}

/// A permission the driver has not yet read can still make the agent refuse the second prompt. The
/// refusal is shown, the first turn goes on, and it does not name the refused message.
#[tokio::test]
async fn a_second_prompt_antigravity_refuses_leaves_the_turn_running() {
    let (mut acp, mut stand) = connected_antigravity("1.5.30").await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        let second = stand.next().await;
        assert_eq!(second["method"], "session/prompt");
        let refusal = json!({"jsonrpc": "2.0", "id": second["id"],
            "error": {"code": -32603, "message": "the running prompt is waiting for a permission or question answer"}});
        stand.send(refusal).await;
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        stand
    });
    acp.prompt(prompt_in("c-1", "m-1", None)).await.unwrap();
    acp.prompt(prompt_in("c-1", "m-2", None)).await.unwrap();
    let mut errors = 0;
    let ended = loop {
        let e = event(&mut acp).await;
        errors += usize::from(matches!(e.event.body(), Body::Error(_)));
        if matches!(e.event.body(), Body::Turn(_)) && e.event.header().state != State::Running {
            break e;
        }
    };
    assert_eq!(errors, 1);
    assert_eq!(ended.event.header().state, State::Done);
    assert_eq!(ended.prompts, vec!["m-1".into()]);
    agent.await.unwrap();
}

async fn connected_with_prompt_caps(prompt_caps: Value) -> (Acp, Stand) {
    let (driver_side, stand_side) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(stand_side);
    let mut stand = Stand {
        lines: BufReader::new(read).lines(),
        out: write,
    };
    let (driver_read, driver_write) = tokio::io::split(driver_side);
    let greeting = tokio::spawn(async move {
        let hello = stand.next().await;
        assert_eq!(hello["method"], "initialize");
        let agent = json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": prompt_caps,
            },
            "agentInfo": {"name": "Stand In", "version": "1.0.0"}
        });
        stand.reply(&hello, agent).await;
        stand
    });
    let acp = Acp::connect(driver_read, driver_write, "/work/demo", "standin")
        .await
        .unwrap();
    (acp, greeting.await.unwrap())
}

#[tokio::test]
async fn prompt_capabilities_map_to_files_in_and_content_blocks() {
    let dir = std::env::temp_dir().join(format!("marmot-acp-attach-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png_path = dir.join("my shot.png");
    let pdf_path = dir.join("spec.pdf");
    std::fs::write(&png_path, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&pdf_path, b"%PDF-1.4\n").unwrap();

    let img_att = Attachment {
        path: png_path.clone(),
        name: "my shot.png".into(),
        media_type: "image/png".into(),
    };
    let pdf_att = Attachment {
        path: pdf_path.clone(),
        name: "spec.pdf".into(),
        media_type: "application/pdf".into(),
    };

    // 1. image: false, embeddedContext: false -> FilesIn::Any (resource_link is ACP v1 baseline).
    let (mut link_only_acp, mut stand) =
        connected_with_prompt_caps(json!({"image": false, "embeddedContext": false})).await;
    assert_eq!(link_only_acp.capabilities().files_in, FilesIn::Any);
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        assert_eq!(new["method"], "session/new");
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        let blocks = asked["params"]["prompt"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], json!({"type": "text", "text": "look"}));
        assert_eq!(blocks[1]["type"], "resource_link");
        assert_eq!(blocks[1]["name"], "my shot.png");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert!(
            blocks[1]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/my%20shot.png")
        );
        assert_eq!(blocks[2]["type"], "resource_link");
        assert_eq!(blocks[2]["name"], "spec.pdf");
        assert_eq!(blocks[2]["mimeType"], "application/pdf");
        stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        stand
    });
    let mut p = prompt("look");
    p.attachments = vec![img_att.clone(), pdf_att.clone()];
    link_only_acp.prompt(p).await.unwrap();
    agent.await.unwrap();

    // 2. image: true, embeddedContext: false (Cursor) -> FilesIn::Any; PNG inline, PDF resource_link.
    let (mut img_acp, mut stand) =
        connected_with_prompt_caps(json!({"image": true, "embeddedContext": false})).await;
    assert_eq!(img_acp.capabilities().files_in, FilesIn::Any);
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        assert_eq!(new["method"], "session/new");
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let asked = stand.next().await;
        assert_eq!(asked["method"], "session/prompt");
        let blocks = asked["params"]["prompt"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], json!({"type": "text", "text": "check both"}));
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[1]["data"], "iVBORw0KGgo=");
        assert!(
            blocks[1]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/my%20shot.png")
        );
        assert_eq!(blocks[2]["type"], "resource_link");
        assert_eq!(blocks[2]["name"], "spec.pdf");
        assert_eq!(blocks[2]["mimeType"], "application/pdf");
        assert!(blocks[2]["uri"].as_str().unwrap().starts_with("file:///"));
        assert!(blocks[2]["uri"].as_str().unwrap().ends_with("/spec.pdf"));
        stand.reply(&asked, json!({"stopReason": "end_turn"})).await;
        stand
    });
    let mut p = prompt("check both");
    p.attachments = vec![img_att.clone(), pdf_att.clone()];
    img_acp.prompt(p).await.unwrap();
    agent.await.unwrap();

    // 3. Mid-turn steering (`_session/steering`) also carries attachment blocks.
    let (mut steer_acp, mut stand) = connected_steering().await;
    let agent = tokio::spawn(async move {
        let new = stand.next().await;
        stand.reply(&new, json!({"sessionId": "s1"})).await;
        let first = stand.next().await;
        assert_eq!(first["method"], "session/prompt");
        let steer = stand.next().await;
        assert_eq!(steer["method"], "_session/steering");
        let blocks = steer["params"]["prompt"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], "resource_link");
        assert_eq!(blocks[1]["name"], "spec.pdf");
        stand.reply(&steer, json!({"outcome": "injected"})).await;
        stand.reply(&first, json!({"stopReason": "end_turn"})).await;
        stand
    });
    steer_acp
        .prompt(prompt_in("c-1", "m-1", None))
        .await
        .unwrap();
    let mut steered = prompt_in("c-1", "m-2", None);
    steered.attachments = vec![pdf_att];
    steer_acp.prompt(steered).await.unwrap();
    agent.await.unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invalid_or_unreadable_acp_attachments_are_refused_before_session_start() {
    let (mut acp, _stand) =
        connected_with_prompt_caps(json!({"image": true, "embeddedContext": true})).await;
    let mut rel = prompt("look");
    rel.attachments = vec![Attachment {
        path: "relative/shot.png".into(),
        name: "shot.png".into(),
        media_type: "image/png".into(),
    }];
    assert_eq!(acp.prompt(rel).await.unwrap_err().reason, Reason::Invalid);

    let missing_path = "/tmp/marmot-acp-definitely-missing-shot.png";
    let mut missing = prompt("look");
    missing.attachments = vec![Attachment {
        path: missing_path.into(),
        name: "shot.png".into(),
        media_type: "image/png".into(),
    }];
    let err = acp.prompt(missing).await.unwrap_err();
    assert_eq!(err.reason, Reason::Failed);
    assert!(err.detail.is_none());
}
