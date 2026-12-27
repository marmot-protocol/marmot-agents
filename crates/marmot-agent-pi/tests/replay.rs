//! Every Pi recording, replayed through the translator, gives its expected events
//! (`fixtures/recordings/pi/expected`). `MARMOT_AGENT_WRITE_EXPECTED=1` writes them again, for a
//! change to the translation that is meant: the recording and the event model
//! (`docs/design/event-model.md`) say whether an event is right, not this test.

use marmot_agent_events::AgentEvent;
use marmot_agent_pi::{Direction, Translator};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::path::{Path, PathBuf};

/// One line of a recording: which way the record went, and the record as the exact text it was.
#[derive(Deserialize)]
struct Line<'a> {
    dir: String,
    #[serde(borrow)]
    msg: &'a RawValue,
}

/// What the recorder wrote between records: Pi's version, or that it started Pi again.
#[derive(Deserialize)]
struct Marker {
    #[serde(rename = "_recorder")]
    recorder: Option<String>,
    version: Option<String>,
}

fn recordings() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recordings/pi")
}

/// The events the translator gives for one recording.
fn replay(path: &Path) -> Vec<AgentEvent> {
    let text = std::fs::read_to_string(path).expect("a recording");
    let mut translator = Translator::new();
    let mut events = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line: Line<'_> = serde_json::from_str(line).expect("a recorded line");
        let record = line.msg.get();
        if let Ok(Marker {
            recorder: Some(note),
            version,
        }) = serde_json::from_str(record)
        {
            if note == "pi --version" {
                translator.set_version(version);
            } else if note.contains("new one started") {
                events.extend(translator.harness_stopped());
            }
            continue;
        }
        let direction = match line.dir.as_str() {
            "in" => Direction::In,
            "out" => Direction::Out,
            other => panic!("{}: a line going {other}", path.display()),
        };
        let made = translator.feed(direction, record);
        for event in &made {
            if let Some(native) = event.native() {
                assert_eq!(
                    native.payload.get(),
                    record,
                    "{}: the native message of item {} is not the record that arrived",
                    path.display(),
                    event.header().item.as_str()
                );
            }
        }
        events.extend(made);
    }
    assert_eq!(translator.unreadable(), 0, "{}", path.display());
    let unknown = translator.take_unknown();
    assert!(
        unknown.is_empty(),
        "{}: no rule for {unknown:?}",
        path.display()
    );
    events
}

#[test]
fn every_recording_gives_its_expected_events() {
    marmot_agent_conformance::expected::check(&recordings(), 17, replay);
}
