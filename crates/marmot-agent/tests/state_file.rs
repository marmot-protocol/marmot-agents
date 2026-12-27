//! The state file with everything in it filled: what a core before wrote is the same when it is
//! written again, and a chat that moves to another group takes along all that names its group.

use marmot_agent::run::Kept;
use marmot_agent::{Conversation, GroupKey, PubKey, Rights, Who};
use marmot_agent_driver::{Capabilities, FilesIn, MidTurn, Sessions};
use serde_json::{Value, json};

/// A state file that version 0.2.0 wrote after a scripted run in which each field got a value
/// somewhere. Nothing in it is real.
const FILLED: &str = include_str!("state_file.json");

fn read(file: &str) -> Value {
    serde_json::from_str(file).expect("JSON")
}

/// A conversation that starts on the state in `file`.
fn started_on(file: &str) -> Conversation {
    let kept: Kept = serde_json::from_str(file).expect("a state file");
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
    Conversation::new(agent, "codex", rights, capabilities, kept.conversation)
}

/// What `talk` keeps, as the state file has it.
fn kept_by(talk: &Conversation) -> Value {
    serde_json::to_value(talk.saved()).expect("JSON")
}

// A core reads the state file of the one before it, and loses nothing: the file is the same when it
// is written again, also once the core has started on it. Catches a field that is no longer read,
// or that is written otherwise, which an older core would then not read.
#[test]
fn a_state_file_from_before_is_the_same_when_it_is_written_again() {
    let kept: Kept = serde_json::from_str(FILLED).expect("a state file");
    assert_eq!(serde_json::to_value(kept).expect("JSON"), read(FILLED));
    assert_eq!(kept_by(&started_on(FILLED)), read(FILLED)["conversation"]);
}

// When MDK replaces a chat's group with a new one (`ReInit`), the state is as if the chat had been
// in the new group all along. Catches whatever a move leaves under the old group.
#[test]
fn a_chat_moved_to_a_new_group_is_as_if_it_had_been_there_all_along() {
    for old in ["g-own", "g-team", "g-taken", "g-joined", "g-seen"] {
        let mut talk = started_on(FILLED);
        assert!(talk.rebind_group(&GroupKey::from(old), &GroupKey::from("g-new")));
        let renamed = FILLED.replace(&format!("\"{old}\""), "\"g-new\"");
        assert_eq!(kept_by(&talk), read(&renamed)["conversation"], "{old}");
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
        assert_eq!(kept_by(&talk), joined, "{old} to {new}");
    }
}
