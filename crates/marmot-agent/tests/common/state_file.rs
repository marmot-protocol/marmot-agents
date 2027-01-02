//! The state in a folder, and as the file of a core from before 0.3 has it, for tests that look at
//! what is kept, and for those that start on what such a core left.

use marmot_account::AccountHome;
use marmot_agent::run::{StateKey, Store};
use marmot_agent::{Saved, marmot};
use serde_json::{Value, json};
use std::path::Path;

/// The file the state is in now, in the agent's home.
pub const STATE: &str = "marmot-agent-state.sqlite3";
/// The one such a core has it in.
const STATE_BEFORE: &str = "marmot-agent-state.json";

/// The state in `dir`: its agent's if that is an agent's home, and else one with a key for tests.
pub fn store_in(dir: &Path) -> Store {
    let home = AccountHome::open(dir);
    let key = match marmot::identity(&home) {
        Ok(agent) => marmot::state_key(&home, &agent).expect("its key"),
        Err(_) => StateKey::of(&[7; 32]),
    };
    Store::new(dir, &key)
}

/// `saved` as such a core wrote it. It goes by the rows of the state alone, and stops on one it does
/// not know, so nothing that is kept can go unseen.
pub fn state_file(saved: &Saved) -> Value {
    let mut talk = json!({
        "chats": {}, "people": {}, "sessions": {}, "folders": {}, "current": {}, "agents": {},
        "items": {}, "finished": [], "forgotten": [], "numbers": {}, "pending": {}, "outbox": [],
        "next": 0, "salt": "", "kind_1201": true,
    });
    let mut file = json!({ "read": {} });
    for (kind, key, value) in saved.rows().expect("JSON") {
        let [key, mut value] =
            [key, value].map(|json| -> Value { serde_json::from_str(&json).expect("JSON") });
        let mut take = |field: &str| {
            value
                .as_object_mut()
                .and_then(|fields| fields.remove(field))
        };
        if kind == "chat" {
            let group = key.as_str().expect("a group");
            if let Some(agents) = take("agents") {
                talk["agents"][group] = agents;
            }
            for (mark, at) in take("marks").iter().flat_map(|m| m.as_object().unwrap()) {
                file[mark][group] = at.clone();
            }
            let named = take("named");
            assert_eq!(value, json!({}), "of a chat");
            if let Some(named) = named {
                talk["chats"][group] = named["id"].clone();
                of_an_id(&mut talk, named);
            }
            continue;
        }
        let kept = match kind {
            "chat_without_group" => {
                of_an_id(&mut talk, value);
                continue;
            }
            "value" if key == "first_start" => &mut file["first_start"],
            "value" => &mut talk[key.as_str().expect("a name")],
            "person" => &mut talk["people"][key.as_str().expect("a person")],
            "item" => &mut talk["items"][key.as_str().expect("an item")],
            "session_number" => &mut talk["numbers"][key.as_str().expect("a session")],
            "request" => &mut talk["pending"][key.as_str().expect("a request")],
            // The rows of a list come in its order.
            "finished" | "forgotten" | "send" => {
                let list = if kind == "send" { "outbox" } else { kind };
                talk[list].as_array_mut().expect("a list").push(value);
                continue;
            }
            _ => panic!("a kind of row the old file does not have: {kind}"),
        };
        *kept = value;
    }
    file["conversation"] = talk;
    file
}

/// Puts what belongs to a chat's id where the old file has it.
fn of_an_id(talk: &mut Value, mut named: Value) {
    let fields = named.as_object_mut().expect("an id's fields");
    let id = fields.remove("id").expect("an id");
    for (field, value) in std::mem::take(fields) {
        let map = match field.as_str() {
            "session" => "sessions",
            "folder" => "folders",
            "rights" => "chat_rights",
            "answers" => "chat_answers",
            "current" | "status" | "activity" => &field,
            _ => panic!("a field of an id the old file does not have: {field}"),
        };
        talk[map][id.as_str().expect("an id")] = value;
    }
}

/// Leaves `file` in `home`, as a core from before 0.3 would have. The next start takes it over, in
/// place of what is there.
pub fn leave_state_file(home: &Path, file: &Value) {
    let json = serde_json::to_vec(file).expect("JSON");
    std::fs::write(home.join(STATE_BEFORE), json).expect("written");
}

/// Takes away what a core kept in `home`, so that the next start there is a first one.
pub fn remove_state(home: &Path) {
    for file in [STATE, STATE_BEFORE] {
        std::fs::remove_file(home.join(file)).expect("removed");
    }
}

/// The state that a core takes up from `file`.
pub fn taken_up(file: &Value) -> Saved {
    Saved::from_state_file(&serde_json::to_vec(file).expect("JSON")).expect("a state file")
}

/// `saved` as a core that starts again reads it.
pub fn read_again(saved: &Saved) -> Saved {
    Saved::from_rows(saved.rows().expect("JSON")).expect("its rows")
}

/// The state in `home`, once a core has made it there: the file from before has words then, and no
/// JSON. A look before that would get in the way of the core that starts there.
pub fn state_in(home: &Path) -> Value {
    let before = std::fs::read(home.join(STATE_BEFORE));
    if !before.is_ok_and(|file| serde_json::from_slice::<Value>(&file).is_err()) {
        return Value::Null;
    }
    state_file(&store_in(home).load().expect("a state"))
}

/// The events of the reactions that the core in `home` holds for the next prompt in `group`.
pub fn reactions_held(home: &Path, group: &str) -> Vec<String> {
    let saved = store_in(home).load().expect("a state");
    let rows = saved.rows().expect("JSON").into_iter();
    let group = json!(group).to_string();
    let chats = rows.filter(|(kind, key, _)| *kind == "chat" && *key == group);
    let held = chats.flat_map(|(_, _, chat)| {
        let chat: Value = serde_json::from_str(&chat).expect("JSON");
        chat["reactions"].as_array().cloned().unwrap_or_default()
    });
    held.map(|reaction| reaction["event"].as_str().expect("an event").into())
        .collect()
}
