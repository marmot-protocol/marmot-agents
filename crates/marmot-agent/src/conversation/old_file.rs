//! The state file of a core from before 0.3: all that the core keeps, in one JSON file. A core that
//! finds one takes it up once, brought to what this one keeps, and the store has it from then on
//! ([`crate::run::Store`]).

use super::{Body, Forgotten, Pending, PubKey, Queued, Record, Saved, Sending, Values};
use crate::chats::InFile;
use crate::keys::GroupKey;
use serde::Deserialize;
use std::collections::BTreeMap;

const DAMAGED: &str =
    "the state file marmot-agent-state.json is damaged; move it away to start afresh";

/// Why the core does not start on a state file an older core left with sends it handed to MDK
/// before MDK kept tokens: sent again under a token, any of them could go out twice. No such core
/// was released.
const TRIED_WITHOUT_TOKENS: &str = "the state file was left by an older marmot-agent with sends \
    that may have gone out; move it away to start afresh";

/// Why the core does not start on a state file whose outbox has an item handed to MDK by a core
/// from before kind 1201: MDK keeps that try's token bound to the event in the old shape, and
/// refuses it in the new one, though it may have gone out. No such core was released.
const TRIED_BEFORE_KIND_1201: &str = "the state file was left by an older marmot-agent, from \
    before kind 1201, with an agent item that may have gone out; move it away to start afresh";

/// The whole file. What later versions of it added has a default.
#[derive(Deserialize)]
struct StateFile {
    conversation: Conversation,
    read: BTreeMap<GroupKey, i64>,
    #[serde(default)]
    history: BTreeMap<GroupKey, u64>,
    #[serde(default)]
    first_start: Option<u64>,
}

#[derive(Deserialize)]
struct Conversation {
    #[serde(flatten)]
    chats: InFile,
    people: BTreeMap<PubKey, String>,
    items: BTreeMap<String, Record>,
    finished: Vec<String>,
    #[serde(default)]
    forgotten: Vec<Forgotten>,
    #[serde(default)]
    numbers: BTreeMap<String, u64>,
    pending: BTreeMap<String, Pending>,
    #[serde(default)]
    outbox: Vec<Queued>,
    next: u64,
    #[serde(default)]
    salt: String,
    /// Whether the items' first events went out as kind 1201, which MDK edits. Before, they went
    /// out under a temporary kind (D-069, replaced by D-112).
    #[serde(default)]
    kind_1201: bool,
    #[serde(default)]
    update_check: Option<bool>,
    #[serde(default)]
    checked_at: u64,
    #[serde(default)]
    newest: BTreeMap<String, String>,
}

impl Saved {
    /// The state in `file`, a state file of a core from before 0.3, or why the core does not go on
    /// from it.
    pub fn from_state_file(file: &[u8]) -> Result<Self, &'static str> {
        let file: StateFile = serde_json::from_slice(file).map_err(|_| DAMAGED)?;
        let old = file.conversation;
        if old.salt.is_empty() && old.outbox.iter().any(|q| q.attempted) {
            return Err(TRIED_WITHOUT_TOKENS);
        }
        let tried = |q: &Queued| q.attempted && matches!(q.what, Sending::Item { .. });
        if !old.kind_1201 && old.outbox.iter().any(tried) {
            return Err(TRIED_BEFORE_KIND_1201);
        }
        let mut saved = Self {
            chats: old.chats.into(),
            people: old.people.into(),
            items: old.items.into(),
            finished: old.finished.into_iter().collect(),
            forgotten: old.forgotten.into_iter().collect(),
            numbers: old.numbers.into(),
            pending: old.pending.into(),
            outbox: old.outbox.into_iter().collect(),
            values: Values {
                next: old.next,
                salt: old.salt,
                update_check: old.update_check,
                checked_at: old.checked_at,
                newest: old.newest,
                first_start: file.first_start,
            }
            .into(),
        };
        for (group, mark) in file.read {
            saved.chats.entry(&group).marks.read = Some(mark);
        }
        for (group, by) in file.history {
            saved.chats.entry(&group).marks.history = Some(by);
        }
        if !old.kind_1201 {
            saved.move_to_kind_1201();
        }
        saved.take_up_numbers();
        // A file from before that kept its finished items whole.
        for record in saved.items.each_mut(|_| true) {
            record.slim();
        }
        Ok(saved)
    }

    /// Takes up a state file whose items' first events went out under the temporary kind of
    /// D-069, which no edit applies to: each item's next version goes out as a new kind 1201
    /// event, the first of the item in the chat from then on. The agent's words were chat
    /// messages then too, and are edited as before. Where forgotten items stood is forgotten.
    fn move_to_kind_1201(&mut self) {
        for record in self.items.each_mut(|_| true) {
            if !matches!(record.last.body(), Body::Message(_)) {
                record.first = None;
                record.first_token = None;
            }
        }
        for queued in self.outbox.each_mut(|_| true) {
            if let Sending::Item { item, .. } = &mut queued.what {
                item.first = None;
            }
        }
        self.forgotten.retain(|_| false);
    }

    /// Keeps the highest number each session's items show, as a file from before did not say how
    /// far each session's events were: forgetting the items afterwards loses none of them.
    fn take_up_numbers(&mut self) {
        for record in self.items.values() {
            let header = record.last.header();
            let session = header.session.as_ref().map(|s| s.as_str().to_string());
            let at = (self.numbers).get_or_insert_with(session.unwrap_or_default(), || 0);
            *at = header.seq.max(*at);
        }
    }
}
