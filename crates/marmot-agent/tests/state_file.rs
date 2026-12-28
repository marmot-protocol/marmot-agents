//! The state with everything in it filled: what a core from before 0.3 wrote is taken over whole,
//! and a chat that moves to another group takes along all that names its group.

#[path = "common/state_file.rs"]
#[allow(dead_code)]
mod old_form;

use marmot_agent::{Conversation, GroupKey, PubKey, Rights, Saved, Who};
use marmot_agent_driver::{Capabilities, FilesIn, MidTurn, Sessions};
use old_form::{read_again, state_file, taken_up};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A state file that version 0.2.0 wrote after a scripted run in which each field got a value
/// somewhere. Nothing in it is real.
const FILLED: &str = include_str!("state_file.json");

/// A row or two of each kind, as version 0.3 writes them for that state: kind, key and value.
const ROWS: &str = include_str!("state_rows.json");

fn read(file: &str) -> Value {
    serde_json::from_str(file).expect("JSON")
}

/// A conversation that starts on the state in `file`.
fn started_on(file: &str) -> Conversation {
    let rights = Rights {
        owner: PubKey::from("owner-key"),
        prompt: Who::Owner,
        approve: Who::Owner,
    };
    let capabilities = Capabilities {
        interrupt: true,
        mid_turn: MidTurn::Fold,
        sessions: Sessions::Core,
        resume: true,
        approvals: true,
        files_in: FilesIn::None,
        approval_commands: Vec::new(),
        subagents: true,
        stop_subagent: true,
    };
    let agent = PubKey::from("agent-key");
    let saved = taken_up(&read(file));
    Conversation::new(agent, "codex", rights, capabilities, saved)
}

// A core goes on from the state file of one from before 0.3, and loses nothing: all that the file
// had is in the rows, also once the core has started on it, and is there when they are read again.
// Catches a field that is not taken over, or that a restart loses.
#[test]
fn a_state_file_from_before_is_taken_over_whole() {
    let before = read(FILLED);
    let saved = taken_up(&before);
    assert_eq!(state_file(&saved), before);
    assert_eq!(state_file(&read_again(&saved)), before);
    assert_eq!(state_file(started_on(FILLED).saved()), before);
}

// A later core reads the rows that version 0.3 wrote, and means the same by them. Catches a kind or
// a field that gets another name, with which every agent would lose that part of its state or not
// start any more. Such a change needs the next form (`SCHEMA`), and a move to it.
#[test]
fn the_rows_of_the_first_form_are_read_and_written_as_they_were() {
    let rows: Vec<(String, Value, Value)> = serde_json::from_str(ROWS).unwrap();
    let texts = rows
        .iter()
        .map(|(kind, key, value)| (kind, key.to_string(), value.to_string()));
    let saved = Saved::from_rows(texts).expect("rows");
    let written = saved.rows().unwrap().into_iter();
    let written: Vec<_> = written
        .map(|(kind, key, value)| (kind.to_string(), read(&key), read(&value)))
        .collect();
    assert_eq!(written, rows);
    let kinds = |saved: &Saved| {
        let rows = saved.rows().unwrap().into_iter();
        rows.map(|(kind, ..)| kind).collect::<BTreeSet<_>>()
    };
    assert_eq!(
        kinds(&saved),
        kinds(&taken_up(&read(FILLED))),
        "one of each"
    );
}

// When MDK replaces a chat's group with a new one (`ReInit`), the state is as if the chat had been
// in the new group all along. Catches whatever a move leaves under the old group.
#[test]
fn a_chat_moved_to_a_new_group_is_as_if_it_had_been_there_all_along() {
    for old in ["g-own", "g-team", "g-taken", "g-joined", "g-seen"] {
        let mut talk = started_on(FILLED);
        assert!(talk.rebind_group(&GroupKey::from(old), &GroupKey::from("g-new")));
        let renamed = FILLED.replace(&format!("\"{old}\""), "\"g-new\"");
        assert_eq!(state_file(talk.saved()), read(&renamed), "{old}");
        assert!(!talk.rebind_group(&GroupKey::from(old), &GroupKey::from("g-new")));
    }
}

// When the core knows the new group already, the chat keeps the id it had, and so its session, its
// folder and its settings, unless the new group has a session of its own; the other agents of both
// are known there. Catches one of them lost or left behind.
#[test]
fn a_chat_moved_to_a_group_known_already_joins_what_is_there() {
    for (old, new, whose_id) in [
        ("g-team", "g-joined", "g-team"),
        ("g-team", "g-seen", "g-team"),
        ("g-team", "g-own", "g-own"),
        ("g-own", "g-team", "g-team"),
        ("g-joined", "g-team", "g-team"),
        ("g-seen", "g-team", "g-team"),
    ] {
        let mut talk = started_on(FILLED);
        assert!(talk.rebind_group(&GroupKey::from(old), &GroupKey::from(new)));
        let before = read(FILLED);
        let agents = |group: &str| {
            let agents = before["conversation"]["agents"][group].as_array();
            agents.cloned().unwrap_or_default()
        };
        let mut both = [agents(old), agents(new)].concat();
        both.sort_by_key(Value::to_string);
        both.dedup();
        // What is by group is joined; all else that names the old group names the new one.
        let mut unnamed = before.clone();
        for by_group in ["chats", "agents"] {
            let map = unnamed["conversation"][by_group].as_object_mut().unwrap();
            map.remove(old);
        }
        let renamed = (unnamed.to_string()).replace(&format!("\"{old}\""), &format!("\"{new}\""));
        let mut joined = read(&renamed)["conversation"].take();
        joined["chats"][new] = before["conversation"]["chats"][whose_id].clone();
        joined["agents"][new] = json!(both);
        let kept = state_file(talk.saved())["conversation"].take();
        assert_eq!(kept, joined, "{old} to {new}");
    }
}
