//! The events each recording of a built-in driver gives: for each recording, a file of the same
//! name in `expected/` beside it, with an event on each line. Every driver's replay test
//! (`tests/replay.rs`) checks its translator against them, and writes them again when
//! `MARMOT_AGENT_WRITE_EXPECTED` is set. The connectors' own replay tests do the same for theirs.

use marmot_agent_events::AgentEvent;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Set, this makes [`check`] write the expected events, not compare them.
const WRITE: &str = "MARMOT_AGENT_WRITE_EXPECTED";

/// Checks that `replay` makes the expected events of each recording in `folder`, which holds `count`
/// of them. A recording that is empty or has no file of expected events fails, and so does such a
/// file with no recording.
pub fn check(folder: &Path, count: usize, replay: impl Fn(&Path) -> Vec<AgentEvent>) {
    let write = std::env::var_os(WRITE).is_some();
    let expected = folder.join("expected");
    let recordings = files(folder);
    assert_eq!(recordings.len(), count, "{}", folder.display());
    let mut wrong: Vec<String> = files(&expected)
        .iter()
        .filter(|file| !folder.join(name(file)).exists())
        .map(|file| format!("{}: no recording has this name", file.display()))
        .collect();
    for recording in &recordings {
        let size = fs::metadata(recording).expect("a recording").len();
        assert!(size > 0, "{} is empty", recording.display());
        let made = replay(recording);
        let file = expected.join(name(recording));
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(_) if write => String::new(),
            Err(e) => {
                wrong.push(format!("{}: {e}", file.display()));
                continue;
            }
        };
        let was: Vec<&str> = text.lines().collect();
        let now: Vec<String> = made.iter().map(|event| line(event, &was)).collect();
        if write {
            let now: String = now.iter().map(|line| format!("{line}\n")).collect();
            fs::write(&file, now).expect("write the expected events");
        } else if now != was {
            let at = now.iter().zip(&was).take_while(|(a, b)| a == b).count();
            wrong.push(format!(
                "{}, event {at} of {} (expected {}):\n  made:     {}\n  expected: {}",
                file.display(),
                now.len(),
                was.len(),
                now.get(at).map_or("none", String::as_str),
                was.get(at).unwrap_or(&"none"),
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{}\nIf the translation changed on purpose, {WRITE}=1 writes the expected events again.",
        wrong.join("\n")
    );
}

/// An event as a line of a file: the one that holds the same event already, if there is one, so that
/// a diff shows only the events that changed. The files have an event's fields in another order than
/// the types write them.
fn line(event: &AgentEvent, was: &[&str]) -> String {
    let made = serde_json::to_value(event).expect("an event as JSON");
    let same = |line: &&&str| serde_json::from_str::<Value>(line).is_ok_and(|was| was == made);
    match was.iter().find(same) {
        Some(line) => line.to_string(),
        // On one line, with a blank after each comma and colon, as the rest of the file.
        None => serde_json::to_string_pretty(event)
            .expect("an event as JSON")
            .split(",\n")
            .map(|part| part.lines().map(str::trim_start).collect::<String>())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn name(path: &Path) -> &OsStr {
    path.file_name().expect("a file's name")
}

fn files(folder: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(folder)
        .unwrap_or_else(|e| panic!("{}: {e}", folder.display()))
        .map(|entry| entry.expect("a file").path())
        .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    paths.sort();
    paths
}
