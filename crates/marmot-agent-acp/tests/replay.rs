//! Every ACP recording, replayed through the translator, gives its expected events (`expected/`
//! beside the recordings of each agent). `MARMOT_AGENT_WRITE_EXPECTED=1` writes them again, for a
//! change to the translation that is meant: the recording and the event model
//! (`docs/design/event-model.md`) say whether an event is right, not this test.

use marmot_agent_acp::{Direction, Translator};
use marmot_agent_events::{AgentEvent, Body, State};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// One line of a recording: which way the message went, and the message as the exact text it was.
#[derive(Deserialize)]
struct Line<'a> {
    dir: String,
    #[serde(borrow)]
    msg: &'a RawValue,
}

/// What the recorder wrote between messages, such as that it restarted the agent.
#[derive(Deserialize)]
struct Marker {
    #[serde(rename = "_recorder")]
    recorder: Option<String>,
}

/// Each agent recorded over ACP, and how many recordings it has.
const AGENTS: &[(&str, usize)] = &[
    ("opencode", 13),
    ("goose", 13),
    ("cursor", 11),
    ("antigravity", 13),
];

fn folder(agent: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/recordings/acp")
        .join(agent)
}

/// The events the translator gives for one recording.
fn replay(path: &Path) -> Vec<AgentEvent> {
    let text = std::fs::read_to_string(path).expect("a recording");
    // The driver's name for the agent is its folder's: Cursor never names itself.
    let agent = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("acp");
    let mut translator = Translator::named(agent);
    let mut events = Vec::new();
    let mut arrived = String::new(); // every message so far, to find each native payload in
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line: Line<'_> = serde_json::from_str(line).expect("a recorded line");
        let message = line.msg.get();
        if let Ok(Marker {
            recorder: Some(note),
        }) = serde_json::from_str(message)
        {
            if note.contains("new one started") {
                events.extend(translator.harness_stopped());
            }
            continue;
        }
        let direction = match line.dir.as_str() {
            "in" => Direction::In,
            "out" => Direction::Out,
            other => panic!("{}: a line going {other}", path.display()),
        };
        arrived.push_str(message);
        arrived.push('\n');
        let made = translator.feed(direction, message);
        for event in &made {
            let Some(native) = event.native() else {
                continue;
            };
            // A streamed message's native message is the list of its chunks' payloads.
            let parts: Vec<&RawValue> =
                if marmot_agent_conformance::native::is_streamed_kind(&native.kind) {
                    serde_json::from_str(native.payload.get()).expect("a list of chunks")
                } else {
                    vec![&*native.payload]
                };
            for part in parts {
                assert!(
                    arrived.contains(part.get()),
                    "{}: the native message of item {} is not text that arrived",
                    path.display(),
                    event.header().item.as_str()
                );
            }
        }
        events.extend(made);
    }
    assert_eq!(translator.unreadable(), 0, "{}", path.display());
    let unknown = translator.take_unknown();
    let path = path.display();
    assert!(unknown.is_empty(), "{path}: no rule for {unknown:?}");
    events
}

#[test]
fn every_recording_gives_its_expected_events() {
    for (agent, count) in AGENTS {
        marmot_agent_conformance::expected::check(&folder(agent), *count, replay);
    }
}

/// OpenCode's `question` and Antigravity's `ask_question` and the form each asks with are one
/// question item, and no tool item (rule 4 of the event model). Each free-text field is the
/// question's own answer, not a second question.
#[test]
fn a_question_is_one_item() {
    for agent in ["opencode", "antigravity"] {
        let events = replay(&folder(agent).join("question.jsonl"));
        let questions: Vec<&AgentEvent> = events
            .iter()
            .filter(|e| matches!(e.body(), Body::Question(_)))
            .collect();
        let items: HashSet<&str> = questions.iter().map(|e| e.header().item.as_str()).collect();
        assert_eq!(items.len(), 1, "{agent}: one question item");
        let Body::Question(q) = questions[0].body() else {
            unreachable!()
        };
        assert_eq!(q.questions().len(), 1, "{agent}: one question");
        assert!(
            q.questions()[0].allow_text,
            "{agent}: with a free-text answer"
        );
        assert!(
            !events.iter().any(|e| matches!(e.body(), Body::Tool(_))),
            "{agent}: the question tool is not a tool item"
        );
    }
}

/// A command that exits with an error is failed, with its exit code, though ACP calls it completed.
#[test]
fn a_failing_command_is_failed_with_its_exit_code() {
    for agent in ["opencode", "antigravity"] {
        let events = replay(&folder(agent).join("failing_command.jsonl"));
        let last = events
            .iter()
            .rev()
            .find_map(|e| match e.body() {
                Body::Tool(t) => Some((e.header().state, t.exit_code)),
                _ => None,
            })
            .expect("a tool item");
        assert_eq!(last, (State::Failed, Some(1)), "{agent}");
    }
}

/// A failed command shows what it wrote to its error stream: Goose and Antigravity send it as text,
/// Cursor only in `rawOutput.stderr`.
#[test]
fn a_failed_commands_error_output_is_kept() {
    for agent in ["goose", "cursor", "antigravity"] {
        let events = replay(&folder(agent).join("failing_command.jsonl"));
        let output = events
            .iter()
            .rev()
            .find_map(|e| match e.body() {
                Body::Tool(t) if e.header().state == State::Failed => t.output.clone(),
                _ => None,
            })
            .unwrap_or_default();
        assert!(
            output.contains("No module named pytest"),
            "{agent}: {output:?}"
        );
    }
}
