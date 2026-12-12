//! What no recording holds. ACP lets an agent stream a message with no `messageId`; its chunks
//! still make one item, and a message after its thinking is an item of its own. A turn ends only
//! with the reply to the prompt that started it, even one the types cannot read. The prototype has
//! the same cases (`tools/prototype/test_translate.py`). The shapes are those of
//! `fixtures/recordings/acp/opencode/simple.jsonl`, with the ids left out.

use marmot_agent_acp::{Direction, Translator};
use marmot_agent_events::{AgentEvent, Body, State};

fn run_turn(chunks: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut acp = Translator::new();
    let mut events = Vec::new();
    let mut feed = |direction, message: String| events.extend(acp.feed(direction, &message));
    feed(
        Direction::Out,
        r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/work/demo","mcpServers":[]}}"#.into(),
    );
    feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1"}}"#.into(),
    );
    feed(
        Direction::Out,
        r#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#.into(),
    );
    for (kind, text) in chunks {
        feed(
            Direction::In,
            format!(
                r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"s1","update":{{"sessionUpdate":"{kind}","content":{{"type":"text","text":"{text}"}}}}}}}}"#
            ),
        );
    }
    feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#.into(),
    );
    events
        .iter()
        .filter_map(|e| match e.body() {
            Body::Message(_) => Some(("message", e.header().text.clone())),
            Body::Reasoning(_) => Some(("reasoning", e.header().text.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn chunks_with_no_id_make_one_item() {
    let made = run_turn(&[
        ("agent_message_chunk", "Hel"),
        ("agent_message_chunk", "lo"),
    ]);
    assert_eq!(made, vec![("message", "Hello".to_string())]);
}

#[test]
fn thinking_then_words_make_two_items() {
    let made = run_turn(&[
        ("agent_thought_chunk", "Hm"),
        ("agent_message_chunk", "Hi"),
        ("agent_message_chunk", "!"),
    ]);
    assert_eq!(
        made,
        vec![
            ("reasoning", "Hm".to_string()),
            ("message", "Hi!".to_string())
        ]
    );
}

/// The turns a translator reported: each turn event's turn and state.
fn turns(events: &[AgentEvent]) -> Vec<(String, State)> {
    events
        .iter()
        .filter(|e| matches!(e.body(), Body::Turn(_)))
        .map(|e| {
            let turn = e.header().turn.as_ref().map(|t| t.as_str().to_string());
            (turn.unwrap_or_default(), e.header().state)
        })
        .collect()
}

/// A translator with a session and a turn started by the prompt with id 2.
fn started() -> (Translator, Vec<AgentEvent>) {
    started_in("s1")
}

/// A translator with session `session` and a turn started by the prompt with id 2.
fn started_in(session: &str) -> (Translator, Vec<AgentEvent>) {
    let mut acp = Translator::new();
    let mut events = Vec::new();
    for (direction, message) in [
        (
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/work/demo","mcpServers":[]}}"#,
        ),
        (
            Direction::In,
            r#"{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1"}}"#,
        ),
        (
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#,
        ),
    ] {
        let message = message.replace(
            r#""sessionId":"s1""#,
            &format!(r#""sessionId":"{session}""#),
        );
        events.extend(acp.feed(direction, &message));
    }
    (acp, events)
}

#[test]
fn a_prompt_during_a_turn_and_its_refusal_leave_the_turn_running() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(
        Direction::Out,
        r#"{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#,
    ));
    let refused = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32600,"message":"busy"}}"#,
    );
    assert!(matches!(refused.as_slice(), [e] if matches!(e.body(), Body::Error(_))));
    events.extend(refused);
    assert_eq!(turns(&events), vec![("s1:2".to_string(), State::Running)]);
    events.extend(acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#,
    ));
    assert_eq!(
        turns(&events),
        vec![
            ("s1:2".to_string(), State::Running),
            ("s1:2".to_string(), State::Done)
        ]
    );
}

const SECOND: &str =
    r#"{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#;
const THIRD: &str =
    r#"{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#;

fn replied(id: u32, stop: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"stopReason":"{stop}"}}}}"#)
}

/// Antigravity takes a second prompt into the running turn and answers the first with `end_turn` at
/// once (#377). That reply hands the turn to the second request: it does not end the turn or close
/// what is open in it, and the second's reply does.
#[test]
fn a_prompt_the_agent_takes_during_a_turn_takes_the_turn_over_from_the_first() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(Direction::Out, SECOND));
    events.extend(acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"sleep","kind":"execute","status":"in_progress"}}}"#,
    ));
    let handed = acp.feed(Direction::In, &replied(2, "end_turn"));
    assert!(handed.is_empty(), "the handoff reply ends nothing");
    assert_eq!(acp.turn(), Some("s1:2"));
    assert_eq!(acp.turn_request(), Some("3"));
    events.extend(acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed"}}}"#,
    ));
    events.extend(acp.feed(Direction::In, &replied(3, "end_turn")));
    assert_eq!(acp.turn(), None);
    assert_eq!(
        turns(&events),
        vec![
            ("s1:2".to_string(), State::Running),
            ("s1:2".to_string(), State::Done)
        ]
    );
    let tool_states: Vec<State> = events
        .iter()
        .filter(|e| matches!(e.body(), Body::Tool(_)))
        .map(|e| e.header().state)
        .collect();
    assert_eq!(tool_states, vec![State::Running, State::Done]);
}

/// Each prompt sent during the turn takes it over in its turn, in the order they were sent.
#[test]
fn prompts_taken_one_after_another_hand_the_turn_on_each_time() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(Direction::Out, SECOND));
    events.extend(acp.feed(Direction::Out, THIRD));
    assert!(acp.feed(Direction::In, &replied(2, "end_turn")).is_empty());
    assert_eq!(acp.turn_request(), Some("3"));
    assert!(acp.feed(Direction::In, &replied(3, "end_turn")).is_empty());
    assert_eq!(acp.turn_request(), Some("4"));
    events.extend(acp.feed(Direction::In, &replied(4, "end_turn")));
    assert_eq!(turns(&events).len(), 2);
    assert_eq!(acp.turn(), None);
}

/// A prompt the agent refuses leaves the first as the turn's: its reply still ends the turn.
#[test]
fn a_refused_prompt_is_not_handed_the_turn() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(Direction::Out, SECOND));
    events.extend(acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"waiting for a permission"}}"#,
    ));
    events.extend(acp.feed(Direction::In, &replied(2, "end_turn")));
    assert_eq!(acp.turn(), None);
    assert_eq!(turns(&events).len(), 2);
}

/// Only a reply that ends the turn by itself hands it on: a cancelled one, or an error, ends it.
#[test]
fn a_cancelled_first_prompt_ends_the_turn_even_with_another_sent() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(Direction::Out, SECOND));
    events.extend(acp.feed(Direction::In, &replied(2, "cancelled")));
    assert_eq!(
        turns(&events).last(),
        Some(&("s1:2".to_string(), State::Cancelled))
    );
    assert_eq!(acp.turn(), None);
    assert!(acp.feed(Direction::In, &replied(3, "cancelled")).is_empty());
}

#[test]
fn a_reply_with_a_stop_reason_nobody_knows_ends_the_turn_as_failed() {
    let (mut acp, mut events) = started();
    events.extend(acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"something_new"}}"#,
    ));
    assert_eq!(
        turns(&events),
        vec![
            ("s1:2".to_string(), State::Running),
            ("s1:2".to_string(), State::Failed)
        ]
    );
}

/// A permission request of the agent's, with its JSON-RPC id, for a tool call of session `s1`.
fn permission(id: &str, call: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"session/request_permission","params":{{"sessionId":"s1","toolCall":{{"toolCallId":"{call}"}},"options":[{{"optionId":"once","name":"Allow once","kind":"allow_once"}}]}}}}"#
    )
}

/// A form of the agent's, with its JSON-RPC id, for a tool call of session `s1`: one question
/// that takes typed text.
fn form(id: &str, call: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"elicitation/create","params":{{"mode":"form","sessionId":"s1","toolCallId":"{call}","message":"Questions","requestedSchema":{{"type":"object","properties":{{"q0":{{"type":"string","title":"Pick"}}}}}}}}}}"#
    )
}

// A second request for one tool call is an item of its own, an approval or a question, and its
// name must not be one a first request could have: here a tool call whose id holds the delimiter
// and the second request's id. Each item takes an answer that reaches its own request, and only it.
#[test]
fn a_repeated_request_takes_no_name_a_first_could_have() {
    use marmot_agent_driver::{Answer, Given, Person, Reply};
    let chosen = Given::Choice("c0".into());
    let typed = Given::Questions(vec![Reply {
        question: "q0".into(),
        options: Vec::new(),
        text: Some("Yes".into()),
    }]);
    type Request = fn(&str, &str) -> String;
    let kinds: [(&str, Request, Given); 2] =
        [("approval", permission, chosen), ("question", form, typed)];
    let first = [("9", "t:7"), ("5", "t"), ("7", "t")];
    let repeat_first = [("5", "t"), ("7", "t"), ("9", "t:7")];
    for (kind, request, given) in kinds {
        for asked in [first, repeat_first] {
            let (mut acp, _) = started();
            let mut items = Vec::new();
            for (id, call) in asked {
                for e in acp.feed(Direction::In, &request(id, call)) {
                    if matches!(e.body(), Body::Approval(_) | Body::Question(_)) {
                        items.push((id, e.header().item.clone()));
                    }
                }
            }
            let names: std::collections::HashSet<_> =
                items.iter().map(|(_, i)| i.clone()).collect();
            assert_eq!(
                names.len(),
                3,
                "{kind}: each request is an item of its own: {asked:?}"
            );
            for (id, item) in &items {
                let answer = Answer {
                    request: "r".into(),
                    item: item.clone(),
                    by: Person {
                        id: "u-1".into(),
                        name: "Alice".into(),
                    },
                    given: given.clone(),
                };
                let reply = acp.reply(&answer).expect("the item waits");
                let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
                assert_eq!(
                    reply["id"].to_string(),
                    *id,
                    "{kind}, {asked:?}: each reaches its own request"
                );
            }
        }
    }
}

// A repeated request's name must not be one a tool call could have either: a tool item is named
// `{session}:{tool call}`, and both are the agent's. Here the session is named like a repeat, so a
// repeat named `{kind}+{request}:{session}:{tool call}` is the name of the tool call
// `{session}:{tool call}` of that session; when that tool call is reported after the request, the
// core would take the tool event for the request's. The request keeps its own item, and its answer
// still reaches it.
#[test]
fn a_repeated_request_takes_no_name_a_tool_call_could_have() {
    use marmot_agent_driver::{Answer, Given, Person, Reply};
    let chosen = Given::Choice("c0".into());
    let typed = Given::Questions(vec![Reply {
        question: "q0".into(),
        options: Vec::new(),
        text: Some("Yes".into()),
    }]);
    type Request = fn(&str, &str) -> String;
    let kinds: [(&str, Request, Given); 2] =
        [("approval", permission, chosen), ("question", form, typed)];
    for (kind, request, given) in kinds {
        let session = format!("{kind}+7");
        let in_session = |m: String| {
            m.replace(
                r#""sessionId":"s1""#,
                &format!(r#""sessionId":"{session}""#),
            )
        };
        let (mut acp, _) = started_in(&session);
        let mut asked = Vec::new();
        for id in ["5", "7"] {
            for e in acp.feed(Direction::In, &in_session(request(id, "t"))) {
                if matches!(e.body(), Body::Approval(_) | Body::Question(_)) {
                    asked.push((id, e.header().item.clone()));
                }
            }
        }
        let tool = format!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{session}","update":{{"sessionUpdate":"tool_call","toolCallId":"{session}:t","title":"Run","kind":"execute","status":"pending"}}}}}}"#
        );
        let tools: Vec<_> = acp
            .feed(Direction::In, &tool)
            .iter()
            .filter(|e| matches!(e.body(), Body::Tool(_)))
            .map(|e| e.header().item.clone())
            .collect();
        assert_eq!(tools.len(), 1, "{kind}: the tool call is reported");
        for (id, item) in &asked {
            assert!(
                !tools.contains(item),
                "{kind}: request {id}'s item {item} is the tool call's",
                item = item.as_str()
            );
            let answer = Answer {
                request: "r".into(),
                item: item.clone(),
                by: Person {
                    id: "u-1".into(),
                    name: "Alice".into(),
                },
                given: given.clone(),
            };
            let reply = acp.reply(&answer).expect("the item waits");
            let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(
                reply["id"].to_string(),
                *id,
                "{kind}: the answer reaches its request"
            );
        }
    }
}

/// The plan items' entries, as text, in the order the events came.
fn plans(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| matches!(e.body(), Body::Plan(_)))
        .map(|e| e.header().text.clone())
        .collect()
}

#[test]
fn a_to_do_list_with_no_params_is_unreadable_and_leaves_the_plan_alone() {
    let (mut acp, _) = started();
    let first = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":7,"method":"cursor/update_todos","params":{"merge":false,"todos":[{"id":"1","content":"Read","status":"in_progress"}]}}"#,
    );
    assert_eq!(plans(&first), vec!["[ ] Read".to_string()]);
    // Not `{}`: a message with no params at all says nothing, so it neither clears the list nor
    // makes an event with a native message that never arrived (D-007).
    let bare = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":8,"method":"cursor/update_todos"}"#,
    );
    assert!(bare.is_empty(), "made {bare:?}");
    assert_eq!(acp.unreadable(), 1);
    let merged = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":9,"method":"cursor/update_todos","params":{"merge":true,"todos":[{"id":"2","content":"Write","status":"pending"}]}}"#,
    );
    assert_eq!(plans(&merged), vec!["[ ] Read\n[ ] Write".to_string()]);
    // A real empty object is what arrived, so it is the native message, and it empties the list.
    let empty = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":10,"method":"cursor/update_todos","params":{}}"#,
    );
    assert_eq!(plans(&empty), vec![String::new()]);
    let native = empty[0].native().expect("a native message");
    assert_eq!(native.payload.get(), "{}");
    assert_eq!(acp.unreadable(), 1);
}

// Antigravity puts a shell command in `rawInput.CommandLine` instead of `rawInput.command`.
#[test]
fn a_command_in_command_line_is_kept_on_the_tool_and_approval() {
    let (mut acp, _) = started();
    let call = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","name":"run_command","title":"Run","kind":"execute","status":"in_progress","rawInput":{"CommandLine":"python3 greet.py"}}}}"#,
    );
    let Body::Tool(tool) = call[0].body() else {
        panic!("expected a tool item: {call:?}");
    };
    assert_eq!(tool.command.as_deref(), Some("python3 greet.py"));
    assert_eq!(call[0].header().text, "python3 greet.py");

    let ask = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":1,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c1","title":"Run","kind":"execute","rawInput":{"CommandLine":"python3 greet.py"}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
    );
    assert!(matches!(ask[0].body(), Body::Approval(_)));
    assert_eq!(ask[0].header().text, "python3 greet.py");
}

// Antigravity's `ask_question` tool and its `elicitation/create` form (whose free-text twin is
// `<name>_other`) become one question item with free text allowed, and no tool item (rule 4).
#[test]
fn antigravitys_ask_question_and_other_field_are_one_question_item() {
    use marmot_agent_driver::{Answer, Given, Person, Reply};
    let mut acp = Translator::named("antigravity");
    for (dir, msg) in [
        (
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":1}}"#,
        ),
        (
            Direction::In,
            r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"agentInfo":{"name":"Antigravity ACP Server","version":"1.5.18"}}}"#,
        ),
        (
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/work/demo","mcpServers":[]}}"#,
        ),
        (
            Direction::In,
            r#"{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1"}}"#,
        ),
        (
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s1","prompt":[]}}"#,
        ),
    ] {
        acp.feed(dir, msg);
    }
    let tool = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"c1","name":"ask_question","title":"Run ask_question","kind":"other","status":"in_progress"}}}"#,
    );
    assert!(
        tool.is_empty(),
        "ask_question must not emit a tool item: {tool:?}"
    );

    let asked = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":"1","method":"elicitation/create","params":{"sessionId":"s1","toolCallId":"c1","mode":"form","message":"The agent has a question.","requestedSchema":{"type":"object","properties":{"q1":{"type":"string","title":"Which greeting?","oneOf":[{"const":"1","title":"Hello"},{"const":"2","title":"Hi"}]},"q1_other":{"type":"string","title":"Other","description":"Optional free-form answer"}}}}}"#,
    );
    assert_eq!(asked.len(), 1);
    let Body::Question(q) = asked[0].body() else {
        panic!("expected a question item: {asked:?}");
    };
    assert_eq!(q.questions().len(), 1, "q1_other is merged into q1");
    assert!(q.questions()[0].allow_text, "free-text answer allowed");

    let answer = Answer {
        request: "r".into(),
        item: asked[0].header().item.clone(),
        by: Person {
            id: "u-1".into(),
            name: "Alice".into(),
        },
        given: Given::Questions(vec![Reply {
            question: "q1".into(),
            options: Vec::new(),
            text: Some("Howdy".into()),
        }]),
    };
    let reply = acp.reply(&answer).expect("free text goes into q1_other");
    let parsed: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(parsed["id"], "1");
    assert_eq!(parsed["result"]["content"]["q1_other"], "Howdy");

    let answered = acp.feed(Direction::Out, &reply);
    let Body::Question(done) = answered[0].body() else {
        panic!("expected answered question: {answered:?}");
    };
    let given = done.answer().expect("answer recorded");
    assert_eq!(given.len(), 1);
    assert_eq!(given[0].text.as_deref(), Some("Howdy"));
}

// `<name>_other` merging is Antigravity-only: an unrelated ACP harness with independent `q1` and
// `q1_other` fields keeps both as separate questions.
#[test]
fn other_field_stays_a_separate_question_for_other_harnesses() {
    let (mut acp, _) = started();
    let asked = acp.feed(
        Direction::In,
        r#"{"jsonrpc":"2.0","id":1,"method":"elicitation/create","params":{"sessionId":"s1","mode":"form","message":"Questions","requestedSchema":{"type":"object","properties":{"q1":{"type":"string","title":"Pick","oneOf":[{"const":"1","title":"Yes"}]},"q1_other":{"type":"string","title":"Other notes"}}}}}"#,
    );
    assert_eq!(asked.len(), 1);
    let Body::Question(q) = asked[0].body() else {
        panic!("expected a question item: {asked:?}");
    };
    assert_eq!(
        q.questions().len(),
        2,
        "both fields remain separate questions"
    );
    assert!(!q.questions()[0].allow_text);
    assert_eq!(q.questions()[1].id, "q1_other");
}

/// The titles the session items `events` show, in order.
fn titles(events: &[AgentEvent]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|e| match e.body() {
            Body::Session(s) => Some(s.title.clone()),
            _ => None,
        })
        .collect()
}

// D-177: the session's title is the agent's, from `session_info_update`. A null clears it, and an
// update that says nothing of a title, as Goose sends around each turn, or one for another
// session, leaves it as it is. Each change is an edit of the session item; a repeat is none.
#[test]
fn a_session_info_update_sets_and_clears_the_sessions_title() {
    let (mut acp, _) = started();
    let info = |session: &str, update: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{session}","update":{{"sessionUpdate":"session_info_update"{update}}}}}}}"#
        )
    };
    let events: Vec<AgentEvent> = [
        info("s1", r#","title":"Fix the build""#),
        info("s1", r#","title":"Fix the build""#),
        info("s1", r#","_meta":{"goose":{"activeRunId":null}}"#),
        info("s2", r#","title":"Another session""#),
        info("s1", r#","title":null"#),
    ]
    .iter()
    .flat_map(|m| acp.feed(Direction::In, m))
    .collect();
    assert_eq!(titles(&events), [Some("Fix the build".into()), None]);
    assert!(
        events
            .iter()
            .all(|e| e.header().item.as_str() == "session:s1")
    );
}
