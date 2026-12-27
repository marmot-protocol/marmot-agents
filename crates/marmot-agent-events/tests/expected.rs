//! What every expected event a driver is tested against must hold (each `expected` folder under
//! `fixtures/recordings`), whichever driver's replay test wrote it.

use marmot_agent_events::body::AnswerVia;
use marmot_agent_events::{AgentEvent, Body, State};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Adds every file of expected events under `dir`, at any depth, as in `acp/opencode/expected`.
fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the recordings") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            collect(&path, files);
        } else if dir.ends_with("expected") && path.extension().is_some_and(|e| e == "jsonl") {
            files.push(path);
        }
    }
}

/// Every file of expected events, of every harness that is driven.
fn expected_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/recordings");
    let mut files = Vec::new();
    collect(&root, &mut files);
    files.sort();
    let folders: BTreeSet<_> = files.iter().map(|file| file.parent()).collect();
    assert!(folders.len() >= 9, "expected events in {folders:?} only");
    files
}

/// The events in a file: where each is, the event, and its JSON.
fn events(path: &Path) -> Vec<(String, AgentEvent, Value)> {
    let text = std::fs::read_to_string(path).expect("an expected file");
    (text.lines().enumerate())
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(n, line)| {
            let at = format!("{}:{}", path.display(), n + 1);
            let event = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{at}: the item types cannot read it: {e}"));
            (at, event, serde_json::from_str(line).expect("JSON"))
        })
        .collect()
}

/// The item types read each with nothing passed over: read and written again, it is the same JSON.
/// A connector's events reach the core as JSON, and the core passes over an event it cannot read,
/// so an expected event the types could not read would test a driver against events the chat never
/// sees.
#[test]
fn every_expected_event_is_read_whole() {
    for (at, event, was) in expected_files().iter().flat_map(|path| events(path)) {
        let again = serde_json::to_value(&event).expect("written again");
        assert_eq!(again, was, "{at}: read and written again, it differs");
    }
}

/// A driver closes what its harness left open when the turn ends, or the chat would show it running
/// for good. A session may stay open, and so may what outlives its turn: a task, and a question that
/// the person's next message answers.
#[test]
fn no_recording_ends_with_an_item_left_open() {
    for path in expected_files() {
        let mut open = BTreeMap::new();
        for (at, event, _) in events(&path) {
            let may_stay = match event.body() {
                Body::Session(_) | Body::Task(_) => true,
                Body::Question(question) => question.answer_via() == AnswerVia::Message,
                _ => false,
            };
            let header = event.header();
            let item = header.item.as_str().to_string();
            if matches!(header.state, State::Running | State::Waiting) && !may_stay {
                open.insert(item, at);
            } else {
                open.remove(&item);
            }
        }
        assert!(open.is_empty(), "left open, by their last event: {open:?}");
    }
}
