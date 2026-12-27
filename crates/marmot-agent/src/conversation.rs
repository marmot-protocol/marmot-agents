//! What the core does with each message, answer, control and agent event.
//!
//! [`Conversation`] holds no connection to anything. The Marmot side hands it what arrived in a
//! group, the driver's events and results are handed to it too, and it answers with [`Act`]s: a
//! request for the driver, or something to send to a group. The program that runs the core
//! carries the acts out, one at a time, and tells the conversation how each went. That keeps
//! every rule about people, sessions and items testable without MDK or a harness.
//!
//! The rules it applies, by decision:
//!
//! - who the agent answers: everyone in a direct chat, and in a group a message that mentions
//!   it or replies to it, or, where the owner set the group to every message, any message from
//!   someone who may prompt there (D-075, D-204);
//! - a reaction to the agent's words from someone who may prompt starts nothing, and goes to the
//!   harness with the chat's next prompt (D-237);
//! - who may do what: the right to prompt or to approve (D-010, D-032, D-039, D-043, D-047), and
//!   a secret answer only in a two-person chat (D-041);
//! - the ids a driver sees are the core's own (D-036);
//! - a prompt names a session only to resume one (D-065);
//! - each answer or control is settled once: by the event that shows its effect, or by a notice
//!   that says why it had none (D-028);
//! - a stopped driver, or a core that stopped, leaves no item open and no request unsettled
//!   (D-058, D-070);
//! - a chat of a coding harness has a folder, set by someone who may approve, that applies from
//!   its next session (D-101);
//! - the agent's full activity goes to the owner's two-person chat with it, and to the chats the
//!   owner lists; every other chat is sent its words and what people there need to answer it
//!   (D-136), unless the owner set the chat to one or the other from its session item (D-206);
//! - a subagent's work goes in its thread, under its `task` item, with NIP-22's tags, once that
//!   item has gone out; with none sent, it goes in the main chat (D-121, D-122, D-133, D-142);
//! - a chat is sent a session item as soon as the agent is in it, and every session item shows
//!   who of the chat's members may prompt and approve; a member that sent a session item is an
//!   agent, whose messages are never prompts unless the owner listed it (D-175, D-176);
//! - where only a restart ends a turn that ignores a Stop, the owner's second Stop restarts the
//!   harness, once the chat has been told that it does ([`stops`], D-247).

mod stops;

use crate::activity::{self, ACTIVITY, FullActivity, Level};
use crate::answers::{ANSWERS, Answers};
use crate::carrier::{self, Asked, Item, SETTLES_MAX, Thread, Unreadable};
use crate::chat_folder::{FOLDER, FolderRule, LABEL};
use crate::chats::{Chats, Marks, Named, Progress};
use crate::files::MAX_INBOUND_FILES_PER_MESSAGE;
use crate::keys::{EventKey, GroupKey, PubKey};
use crate::rights::{
    CHAT_APPROVE, CHAT_DEFAULT, CHAT_EVERYONE, CHAT_OWNER, CHAT_PROMPT, ChatRights, ChatWho, Right,
    Rights, chat_right_setting, needed_for,
};
use crate::rows::{Fields, Part, Row, Rows};
use crate::updates::{self, Program, UPDATE_CHECK};
use marmot_agent_driver::{
    Action, Answer, Attachment, Capabilities, Chat, ChatId, Control, Emitted, FilesIn, Given,
    MessageId, Person, PersonId, Prompt, Quoted, Reaction, Reason, Refusal, Reply, RequestId,
};
use marmot_agent_events::body::{
    Body, Liveness, LivenessStatus, Notice, NoticeKind, Reasoning, Session, SessionCapabilities,
    Setting, Tool, Update,
};
use marmot_agent_events::{AgentEvent, Header, ItemId, SessionId, State, TurnId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
pub use stops::STOP_LIMIT_SECS;
use stops::Stop;
use tokio::time::Instant;

mod old_file;

/// A request older than this that points at nothing, such as "new session", is dropped (D-028).
pub const LATE_SECS: u64 = 5 * 60;
/// How many handled events are remembered of each chat, so that one delivered twice acts once.
const SEEN: usize = 4096;
/// How many finished items are kept, beyond those still open and each chat's session item; and
/// how many forgotten ones the core still knows where they stood.
pub const KEPT: usize = 2048;

/// A chat as the Marmot side knows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Where {
    /// The group.
    pub group: GroupKey,
    /// The group's name, when it has one.
    pub name: Option<String>,
    /// Whether it is a direct chat: the agent and one person.
    pub direct: bool,
    /// How many members it has, the agent included.
    pub members: usize,
}

/// A file attached to an incoming chat message, not downloaded yet.
///
/// Printed for debugging, it shows nothing: the name, type and tag are the sender's (D-071).
#[derive(Clone, PartialEq, Eq)]
pub struct IncomingFile {
    /// The file's name, as the message's `imeta` tag gives it.
    pub name: String,
    /// The file's media type, such as `image/png`.
    pub media_type: String,
    /// The raw `imeta` tag, handed to MDK only after the prompt is admitted.
    pub imeta: Vec<String>,
    /// The epoch the message arrived in, when known, for key derivation.
    pub source_epoch: Option<u64>,
}

impl std::fmt::Debug for IncomingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncomingFile").finish_non_exhaustive()
    }
}

/// A chat message the agent received.
#[derive(Clone, PartialEq, Eq)]
pub struct Heard {
    /// Where it was sent.
    pub chat: Where,
    /// Its event.
    pub event: EventKey,
    /// Who wrote it.
    pub author: PubKey,
    /// Their name, as the model needs it.
    pub author_name: String,
    /// Its text.
    pub text: String,
    /// The message it replies to.
    pub reply_to: Option<HeardQuote>,
    /// Whether it mentions the agent.
    pub mentions_agent: bool,
    /// Files sent with it, already written to disk.
    pub attachments: Vec<Attachment>,
    /// Files attached to the Marmot message, not downloaded yet; downloaded and staged only after
    /// the prompt is admitted.
    pub incoming_files: Vec<IncomingFile>,
}

/// A reaction to one of the agent's own messages, held for its chat's next prompt. Only its events
/// are kept, and not the emoji or any text: what they say is read as the prompt goes, so one taken
/// back meanwhile is not passed on, and nothing of a message that disappeared stays behind (D-237).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldReaction {
    /// The reaction's own event.
    pub event: EventKey,
    /// The agent's message it is to.
    pub target: EventKey,
}

/// A held reaction as the chat shows it now.
#[derive(Clone, PartialEq, Eq)]
pub struct HeardReaction {
    /// Who reacted.
    pub author: PubKey,
    /// Their name.
    pub author_name: String,
    /// The emoji.
    pub emoji: String,
    /// The start of the text of the message it is to.
    pub text: String,
}

/// The message a chat message replies to.
#[derive(Clone, PartialEq, Eq)]
pub struct HeardQuote {
    /// Its event.
    pub event: EventKey,
    /// Who wrote it.
    pub author: PubKey,
    /// Their name.
    pub author_name: String,
    /// Its text.
    pub text: String,
}

/// An answer or a control the agent received (D-027).
#[derive(Clone, PartialEq, Eq)]
pub struct HeardRequest {
    /// Where it was sent.
    pub chat: Where,
    /// Its event.
    pub event: EventKey,
    /// Who sent it.
    pub author: PubKey,
    /// Their name.
    pub author_name: String,
    /// How old it is, in seconds.
    pub age_secs: u64,
    /// The first event of the item it acts on, when it names one.
    pub target: Option<EventKey>,
    /// What it asks, or why it could not be read.
    pub asked: Result<Asked, Unreadable>,
}

impl HeardRequest {
    /// Whether it points at nothing and is too old to act on (D-028).
    fn late(&self) -> bool {
        self.target.is_none() && self.age_secs > LATE_SECS
    }
}

/// Something the program running the core is to do.
#[derive(Debug)]
pub enum Act {
    /// Hand a prompt to the driver once it is ready for it, as [`Conversation::prompt_now`] gives
    /// it then, and call [`Conversation::prompted`].
    Prompt(Prompt),
    /// Download and stage `files`, attach them to `prompt`, and go on as with a prompt without
    /// any (or notify the sender when no attachment or text remains).
    PromptWithFiles {
        /// The admitted prompt, with any already-staged attachments.
        prompt: Prompt,
        /// The group the message arrived in, for downloading media and sending failure notices.
        group: GroupKey,
        /// The incoming message event, for failure notices.
        event: EventKey,
        /// The accepted inbound files to download and stage.
        files: Vec<IncomingFile>,
    },
    /// Hand an answer to the driver, then call [`Conversation::requested`].
    Answer(Answer),
    /// Hand a control to the driver, then call [`Conversation::requested`].
    Control(Control),
    /// Have the driver give its harness up, which ends the driver, and the core with it. What runs
    /// the core starts both again (D-247).
    GiveUp,
    /// Something to send to a group is queued. The program sends what
    /// [`Conversation::next_send`] gives for the group, in order, calling
    /// [`Conversation::sent`] with each event's id. Before each it calls
    /// [`Conversation::attempting`] and saves the conversation, so the send is on disk with its
    /// version and what it settles before it goes (S1, S3). The conversation counts on every send
    /// going out, since an item's later versions, and the requests they settle, follow from it: a
    /// send that fails is tried again until it goes out, one MDK refuses is handed to
    /// [`Conversation::refused`], and one still queued when the core stops is sent when it
    /// starts again. What is sent lives only in the queue.
    Send {
        /// The group.
        group: GroupKey,
    },
}

/// What to send to a group.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum Sending {
    /// A version of an agent item.
    Item {
        /// The core's name for the item, handed back to [`Conversation::sent`].
        key: String,
        /// The item.
        item: Box<Item>,
    },
    /// The agent's words, a chat message (D-022).
    Words {
        /// The core's name for the item, handed back to [`Conversation::sent`].
        key: String,
        /// What the agent said.
        text: String,
        /// The turn they belong to.
        turn: Option<TurnId>,
        /// Whether the harness marked them as a remark made while it works, which does not
        /// alert (D-078).
        remark: bool,
        /// The message they replace, when the words changed after they were sent.
        edit: Option<EventKey>,
        /// The answers and controls whose effect they show (D-028). Only a new message carries
        /// them: an edit cannot carry tags.
        settles: Vec<EventKey>,
        /// For a subagent's words: its thread, where they go as a thread message whose parent is
        /// the subagent's `task` item (D-122).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<Thread>,
    },
}

/// Names what is sent and nothing it holds (D-071).
impl std::fmt::Debug for Sending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Item { item, .. } => f
                .debug_struct("Item")
                .field("event", &item.event)
                .field("version", &item.version)
                .finish_non_exhaustive(),
            Self::Words { edit, .. } => f
                .debug_struct("Words")
                .field("edit", &edit.is_some())
                .finish_non_exhaustive(),
        }
    }
}

/// What names one try of a send.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    /// The core's name for the send: the same each time it is tried, across restarts, and what
    /// [`Conversation::attempting`], [`Conversation::rejected`] and [`Conversation::refused`]
    /// take.
    pub send: String,
    /// The token MDK keeps the send under (MDK's `client_token`). A send tried again under it
    /// gives back the event MDK made of it, and nothing goes out twice. A new one only once MDK
    /// dropped a try of it ([`Conversation::rejected`]).
    pub mdk: String,
    /// For a later version of an item, or an edit of the agent's words: the token MDK took the
    /// first event under, which the edit names. `None` when an older core sent that message,
    /// without one.
    pub edits: Option<String>,
    /// When the send was first handed to MDK under [`Token::mdk`], in seconds since 1970: MDK
    /// lets go of a token with the message it made, once a group's messages disappear, so a
    /// send tried long after may no longer be known to MDK for what it was.
    pub tried_at: Option<u64>,
}

/// Prints nothing of the tokens, which are only names (D-071).
impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token").finish_non_exhaustive()
    }
}

/// A new salt for a state file: 16 random bytes, in hex. Without the system's randomness, the
/// time: a salt only has to differ, from its start, from those of the state files before.
fn salt() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = nanos.to_le_bytes();
    }
    hex::encode(bytes)
}

/// What the core keeps across a restart. Each thing kept is a row on disk ([`crate::rows`]), and
/// the state notes which of them were changed since it was last saved ([`crate::run::Store`]).
#[derive(Clone, Default, PartialEq)]
pub struct Saved {
    /// What the core knows of each chat. What a running core finds out of one
    /// ([`crate::chats::Progress`]) is there too, and is no part of what is kept.
    chats: Chats,
    /// The core's id for each person it has seen (D-036).
    people: Rows<PubKey, String>,
    /// Every item sent and not yet forgotten, by the core's name for it.
    items: Rows<String, Record>,
    /// The order finished items were finished in, oldest first, so the oldest are forgotten.
    finished: Rows<i64, String>,
    /// Where the items forgotten most recently stood, oldest first, so one whose events come
    /// again goes on from there instead of starting a new row.
    forgotten: Rows<i64, Forgotten>,
    /// The highest number each session's events reached, by session (`""` for events that name
    /// none), kept apart from the items, which are forgotten (D-059).
    numbers: Rows<String, u64>,
    /// Requests handed to the driver and not settled, by the core's id for them.
    pending: Rows<String, Pending>,
    /// What is to be sent and has not been sent yet, oldest first: kept so a send that failed,
    /// or that the core stopped before, goes out as it was when the core starts again (S1, S3).
    outbox: Rows<i64, Queued>,
    /// What there is one of.
    values: Fields<Values>,
}

/// What the core keeps one of.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Values {
    /// The next number for an id the core makes up.
    next: u64,
    /// Made once, at random, for this state, as each one counts its names and ids from 1. It is
    /// part of every token handed to MDK, so a core whose state was lost uses none that MDK already
    /// holds, and its start is part of the ids of chats and people (D-233).
    salt: String,
    /// Whether the owner turned the update check on or off in their two-person chat with the
    /// agent; `None` falls back to the settings file (D-210).
    update_check: Option<bool>,
    /// When the core last asked for the releases, in whole Unix seconds, so a restart does not
    /// ask again at once (D-210).
    checked_at: u64,
    /// The newest stable release the last check found, by tag prefix, until the check is
    /// turned off (D-210).
    newest: BTreeMap<String, String>,
    /// The second a start subscribed in, kept until each group has a mark or a time that its
    /// history ends at: what arrived by then is the history of a group with neither, for every
    /// start after it too (D-231).
    first_start: Option<u64>,
}

impl Saved {
    /// What is kept, by the kind of its rows. It takes the state apart by name. So a new field does
    /// not compile until it is said here how it is kept. The kinds' names are on disk.
    fn parts(&mut self) -> [(&'static str, &mut dyn Part); 10] {
        let Self {
            chats,
            people,
            items,
            finished,
            forgotten,
            numbers,
            pending,
            outbox,
            values,
        } = self;
        let [chats, without_group] = chats.parts();
        [
            ("chat", chats),
            ("chat_without_group", without_group),
            ("person", people),
            ("item", items),
            ("finished", finished),
            ("forgotten", forgotten),
            ("session_number", numbers),
            ("request", pending),
            ("send", outbox),
            ("value", values),
        ]
    }

    /// The state that has `rows`, each a kind, a key and a value, or `None` when they are no rows
    /// of this core's.
    pub fn from_rows(
        rows: impl IntoIterator<Item = (impl AsRef<str>, String, String)>,
    ) -> Option<Self> {
        let mut saved = Self::default();
        let mut parts = saved.parts();
        for (kind, key, value) in rows {
            let (_, part) = parts.iter_mut().find(|(name, _)| *name == kind.as_ref())?;
            part.read(&key, &value).ok()?;
        }
        saved.chats.find_groups();
        Some(saved)
    }

    /// Every row there is of the state: its kind, its key and its value.
    pub fn rows(&self) -> serde_json::Result<Vec<(&'static str, String, String)>> {
        let mut rows = Vec::new();
        for (kind, part) in self.clone().parts() {
            let kept = part.rows()?.into_iter();
            rows.extend(kept.filter_map(|(key, value)| Some((kind, key, value?))));
        }
        Ok(rows)
    }

    /// The rows that may have changed since [`Self::kept`], each with its kind.
    pub(crate) fn changed(&mut self) -> serde_json::Result<Vec<(&'static str, Row)>> {
        let mut rows = Vec::new();
        for (kind, part) in self.parts() {
            rows.extend(part.changed()?.into_iter().map(|row| (kind, row)));
        }
        Ok(rows)
    }

    /// What changed is on disk now.
    pub(crate) fn kept(&mut self) {
        for (_, part) in self.parts() {
            part.kept();
        }
    }

    /// The second an earlier start subscribed in, while it is kept.
    pub(crate) fn first_start(&self) -> Option<u64> {
        self.values.first_start
    }

    /// Keeps `start`, the second a start subscribed in, or keeps none any more.
    pub(crate) fn set_first_start(&mut self, start: Option<u64>) {
        self.values.first_start = start;
    }

    /// The last number each session's events reached, by session (`""` for events that name
    /// none). A driver whose numbering starts again, as a connector's does on each connection, goes
    /// on from there (D-059).
    pub fn last_numbers(&self) -> HashMap<String, u64> {
        let numbers = self.numbers.iter();
        numbers.map(|(session, n)| (session.clone(), *n)).collect()
    }

    /// The key of the status notice of `group`'s chat, if the chat has one (D-199).
    fn status_key(&self, group: &GroupKey) -> Option<&String> {
        let key = self.chats.named(group)?.status.as_ref()?;
        self.items.contains_key(key).then_some(key)
    }

    /// The status notice of `group`'s chat in its latest version, if the chat has one (D-199).
    fn status(&self, group: &GroupKey) -> Option<(&AgentEvent, &Liveness)> {
        let last = &self.items[self.status_key(group)?].last;
        match last.body() {
            Body::Notice(Notice {
                liveness: Some(liveness),
                ..
            }) => Some((last, liveness)),
            _ => None,
        }
    }

    /// Each group whose chat still shows the agent as running, and the harness its notice names
    /// (D-199).
    pub fn shown_running(&self) -> impl Iterator<Item = (&GroupKey, &str)> {
        self.chats.known().filter_map(|group| {
            let (last, liveness) = self.status(group)?;
            let running = liveness.status == LivenessStatus::Running;
            running.then_some((group, last.header().harness.as_str()))
        })
    }

    /// Moves the chat in `old` to `new`, the group that took its place (`ReInit`), with all that
    /// names its group. Whether anything did.
    ///
    /// It takes the state apart by name. So a new field does not compile until it is said here
    /// whether a move changes it.
    fn rebind(&mut self, old: &GroupKey, new: &GroupKey) -> bool {
        let Self {
            chats,
            people: _,
            items,
            finished: _,
            forgotten,
            numbers: _,
            pending,
            outbox,
            values: _,
        } = self;
        let mut moved = chats.rebind(old, new);
        let groups = (items.each_mut(|r| r.group == *old).map(|r| &mut r.group))
            .chain(
                (forgotten.each_mut(|f| f.group.as_ref() == Some(old))).flat_map(|f| &mut f.group),
            )
            .chain((pending.each_mut(|p| p.group == *old)).map(|p| &mut p.group))
            .chain((outbox.each_mut(|q| q.group == *old)).map(|q| &mut q.group));
        for group in groups {
            group.clone_from(new);
            moved = true;
        }
        moved
    }
}

/// Prints how much is kept, and nothing of it (D-071).
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("chats", &self.chats.ids().count())
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

/// An item the core has sent.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    group: GroupKey,
    chat: String,
    /// The item's first event, once it was sent.
    first: Option<EventKey>,
    /// The token MDK took the first event under: an edit of it, a later version of an item or of
    /// the agent's words, names it. `None` for words an older core sent, which MDK took without
    /// a token.
    #[serde(default)]
    first_token: Option<String>,
    version: u64,
    /// The latest version the driver made.
    last: AgentEvent,
    /// The agent's words, sent as a chat message, and what they said when last sent.
    words: Option<String>,
    /// For a turn: the message that started it, carried by every version.
    #[serde(default)]
    started_by: Option<EventKey>,
    /// For the agent's words: the requests they settle, held until the words go out as a new
    /// chat message, which carries them (D-028).
    #[serde(default)]
    held: Vec<String>,
    /// Whether the latest version of it that went out closed it: then a later final version
    /// that is dropped leaves the chat showing it closed, and the core does not close it again.
    #[serde(default)]
    closed_in_chat: bool,
    /// For a subagent's work: the core's name for the subagent's `task` item (D-121).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent: Option<String>,
    /// Where its first event went in a subagent's thread, which every later version names again
    /// (D-133). `None` for one sent in the main chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<Thread>,
    /// Its subagent's thread could not be placed when its first event was tried, as MDK no
    /// longer had the `task` item: it goes in the main chat (D-142).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    main_chat: bool,
    /// For a session item: the latest mid-turn `context`-only edit held back until fill moves by
    /// at least [`CONTEXT_STEP_PERCENT`] percentage points or the turn ends (D-198).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held_session: Option<AgentEvent>,
}

/// Something queued to be sent to a group.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Queued {
    group: GroupKey,
    /// The core's name for this send, the same each time it is tried, across restarts: for an
    /// item, its key and version. With [`Queued::rejected`] and the state file's salt it makes
    /// the token MDK keeps the send under ([`Token::mdk`]), so a send tried again is the one MDK
    /// already has, and goes out once.
    token: String,
    what: Sending,
    /// For a turn's version that settles what the agent's words showed: the send of those words,
    /// so that if MDK refuses them, the version settles nothing (S1).
    #[serde(default)]
    shown_by: Option<String>,
    /// Whether it was handed to MDK at least once.
    #[serde(default)]
    attempted: bool,
    /// How many times MDK took it and dropped it before it went out. Each such try is over for
    /// good, and MDK refuses its token again, so the next try is made under a new one.
    #[serde(default)]
    rejected: u32,
    /// When it was first handed to MDK under its token now, in seconds since 1970 ([`Token`]).
    #[serde(default)]
    tried_at: Option<u64>,
    /// Whether it was handed to MDK under its token now without its item's native message, as a
    /// chat not sent the agent's full activity is (D-136). MDK binds the token to what it was
    /// handed, and refuses it for anything else, so the send is tried again under it as it was
    /// first handed, whoever is in the chat now. `None` before its first try under the token, and
    /// in a state an older core wrote, which left the native message out by who was in the chat
    /// at each try: such a send, tried, is taken as handed in full ([`Conversation::bare`]), and
    /// asked after, never handed again ([`Conversation::handed_otherwise`]).
    #[serde(default)]
    bare: Option<bool>,
    /// Whether it stands in for a send that was dropped: an item's close, or a notice that
    /// settles what a dropped notice settled. Nothing stands in for it in turn, so a group MDK
    /// refuses everything for, as one that is gone, ends the chain there.
    #[serde(default)]
    last_resort: bool,
    /// Whether it is a `failed` notice that tells the chat of a dropped send: one that is dropped
    /// in turn is replaced once, even when it settles nothing, so the chat is told of the gap.
    #[serde(default)]
    tells: bool,
    /// Where it was placed when first handed to MDK under its token now, which MDK may have
    /// taken: every later try under that token, and its receipt, place it the same, whatever
    /// the core has forgotten since (D-142). `None` until then, and from when MDK did not take
    /// it until its next try under that token, which places it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placed: Option<Placed>,
    /// The event MDK said it will be when it took it under its token now, before its engine took
    /// it: a send MDK was handed otherwise than its chat is sent now is not handed to MDK again,
    /// and MDK says no event while its engine has it (#194). `None` until then, and once MDK
    /// dropped a try of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event: Option<EventKey>,
}

/// Where a send was placed: in a subagent's thread, or, with none, in the main chat.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Placed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<Thread>,
}

impl Sending {
    /// The core's name for the item.
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::Item { key, .. } | Self::Words { key, .. } => key,
        }
    }

    /// Whether this is the first event of a session item.
    pub(crate) fn begins_session(&self) -> bool {
        matches!(self, Self::Item { item, .. }
            if item.first.is_none() && matches!(item.event.body(), Body::Session(_)))
    }
}

/// A new session the core settled for want of an effect before it showed (D-087): one that shows
/// later is still the chat's, in the folder it was started in (D-101).
struct Late {
    chat: String,
    folder: Option<PathBuf>,
}

/// Where a forgotten item stood: enough for its next version to follow on.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Forgotten {
    key: String,
    first: Option<EventKey>,
    #[serde(default)]
    first_token: Option<String>,
    version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<Thread>,
    /// Its group: a subagent's work that comes after its `task` item was forgotten still goes in
    /// its thread. `None` from an older core's state file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<GroupKey>,
}

impl Record {
    fn open(&self) -> bool {
        matches!(self.last.header().state, State::Running | State::Waiting)
    }

    /// Leaves out of a finished item what nothing reads again: its native message, and what a
    /// tool printed, ran or changed, or a reasoning said, which can run to megabytes. With them the
    /// state of a busy agent grew to tens of megabytes. What a finished item is kept for stays: its
    /// ids, state and version, which a late request or a later version goes by; its type, which says
    /// which chats are sent it (D-136); and the whole body of every other type, which a later
    /// version of a turn or a session, a Stop or the status item is made from. An open item is left
    /// whole, as closing it sends its body again.
    fn slim(&mut self) {
        if self.open() {
            return;
        }
        let header = self.last.header();
        let (header, body) = match self.last.body() {
            Body::Tool(tool) => (
                Header {
                    text: String::new(),
                    ..header.clone()
                },
                Body::Tool(Tool {
                    kind: tool.kind,
                    name: tool.name.clone(),
                    command: None,
                    cwd: None,
                    exit_code: tool.exit_code,
                    duration_ms: tool.duration_ms,
                    output: None,
                    changes: Vec::new(),
                    query: None,
                    path: None,
                    input: None,
                    error: None,
                }),
            ),
            Body::Reasoning(_) => (
                Header {
                    text: String::new(),
                    ..header.clone()
                },
                Body::Reasoning(Reasoning::default()),
            ),
            _ if self.last.native().is_none() => return,
            body => (header.clone(), body.clone()),
        };
        self.last = AgentEvent::new(header, body, None)
            .expect("an event with no native message repeats no secret");
    }
}

/// A request the driver was handed and that is not settled yet. Kept across a restart, so a core
/// that stopped settles it when it starts again (D-070).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Pending {
    event: EventKey,
    group: GroupKey,
    chat: String,
    /// For a new session: the driver took it, so the chat's saved session is not named again.
    new_session: bool,
    /// For a new session: the folder the driver was handed to start it in, `None` for the
    /// driver's own; the chat's once the new session shows (D-101).
    #[serde(default)]
    folder: Option<PathBuf>,
    /// For a new session that moves the chat to another folder: a session the driver starts for
    /// a prompt meanwhile starts there too (D-101).
    #[serde(default)]
    moves: bool,
    /// For an answer: the item it answers, so a second answer to it is refused.
    #[serde(default)]
    answers: Option<String>,
    /// For a control the driver took: when it is settled if no effect has shown, on the core's
    /// clock (D-087). Not kept across a restart, which settles every request anyway (D-070).
    #[serde(skip)]
    deadline: Option<u64>,
}

/// How long a control the driver took may wait for its effect before the core settles it.
pub const EFFECT_LIMIT_SECS: u64 = 120;

/// How long after a message a Stop that names no item still waits for that message's turn to show
/// ([`Conversation::stop_is_early`]). The core looks at such a Stop again as the turn shows, or on
/// its tick, every 10 seconds, so the Stop is answered after 20 at most.
const TURN_WAIT: Duration = Duration::from_secs(10);

/// How often the core refreshes its liveness status item in the owner's two-person chat (D-197):
/// 15 minutes.
pub const HEARTBEAT_SECS: u64 = 15 * 60;

/// The title of the liveness status item in the owner's two-person chat (D-197).
const STATUS_TITLE: &str = "Agent status";

/// What a send MDK refused is settled with.
const NOT_DELIVERED: &str = "Something the agent sent could not be delivered to the chat.";

/// What a notice says of a send given up without knowing whether it went out.
const NOT_KNOWN: &str = "Something the agent sent may not have been delivered to the chat.";

/// The title of the core's close of an item whose closing version was not delivered.
const CLOSED_TITLE: &str = "Not delivered";

/// Its text.
const CLOSED_TEXT: &str = "This could not be delivered to the chat.";

/// The title of the core's notice that settles what an item a chat is not sent settled (D-136).
const NOT_SHOWN_TITLE: &str = "Done";

/// Its text.
const NOT_SHOWN: &str =
    "The agent acted on this. What it did is shown only where the owner sees all its activity.";

/// What a request the driver took and that had no effect is settled with (D-087).
const NO_EFFECT: &str = "The agent took this, but nothing has come of it.";

/// What the core's session items say of the agent beyond the harness's name (D-175).
#[derive(Clone, Default)]
pub struct AgentInfo {
    /// The harness's version, for the session item the core sends before any session.
    pub version: Option<String>,
    /// The owner's name for this install, such as "laptop".
    pub label: Option<String>,
    /// Whether the session items name the owner.
    pub show_owner: bool,
}

/// The title of the session item the core sends when the agent joins a chat (D-175).
const JOINED_TITLE: &str = "Session";

/// Its text.
const JOINED_TEXT: &str = "No session has started yet.";

/// What the key of the welcome, the agent's words to its owner once (D-192), starts with.
const WELCOME: &str = "welcome/";

/// The conversation: every rule about people, sessions and items.
pub struct Conversation {
    agent: PubKey,
    harness: String,
    rights: Rights,
    info: AgentInfo,
    capabilities: Capabilities,
    /// Which chats, besides the owner's two-person chat, are sent the full activity (D-136).
    activity: FullActivity,
    /// The rule for a chat's folder, when the driver works in one a chat may move (D-101).
    folders: Option<FolderRule>,
    /// Whether the owner may override who may prompt and approve per chat from the chat (D-200).
    allow_chat_rights: bool,
    /// Which messages a group's agent answers where the owner has not chosen (D-204).
    answers: Answers,
    /// Whether the core checks for newer releases where the owner has not chosen (D-210).
    update_check: bool,
    /// What runs, which the update check looks for newer releases of (D-210).
    programs: Vec<Program>,
    /// What is known of each chat is here too, all of it, saved or not ([`crate::chats`]).
    saved: Saved,
    /// The new sessions the driver took and the core settled before they showed, by request,
    /// until each shows or the driver stops: only a running driver can still show one.
    late: HashMap<String, Late>,
    /// Whether only a restart ends a turn that the harness does not stop (D-247).
    restarts: bool,
    /// If so, the Stops the driver was handed, by request, until each has its effect.
    stops: BTreeMap<String, Stop>,
    /// The core's id for each prompt, back to its event, so a turn can name what started it.
    messages: HashMap<String, EventKey>,
    /// A bug put back for the simulator: what the agent's words settle is ignored.
    #[cfg(feature = "sim-bugs")]
    bug_settles_only_from_items: bool,
    /// A bug put back for the simulator: an item is known only once its send went out.
    #[cfg(feature = "sim-bugs")]
    pub(crate) bug_known_once_sent: bool,
}

impl Conversation {
    /// A conversation for `agent`, whose driver drives `harness` and says it can do
    /// `capabilities`, taking up what was `saved` before a restart.
    pub fn new(
        agent: PubKey,
        harness: impl Into<String>,
        rights: Rights,
        capabilities: Capabilities,
        mut saved: Saved,
    ) -> Self {
        if saved.values.salt.is_empty() {
            saved.values.salt = salt();
        }
        saved.chats.start_again();
        Self {
            agent,
            harness: harness.into(),
            rights,
            info: AgentInfo::default(),
            capabilities,
            activity: FullActivity::default(),
            folders: None,
            allow_chat_rights: true,
            answers: Answers::default(),
            update_check: false,
            programs: Vec::new(),
            saved,
            late: HashMap::new(),
            restarts: false,
            stops: BTreeMap::new(),
            messages: HashMap::new(),
            #[cfg(feature = "sim-bugs")]
            bug_settles_only_from_items: false,
            #[cfg(feature = "sim-bugs")]
            bug_known_once_sent: false,
        }
    }

    /// Sends the agent's full activity to the chats `activity` names too, besides the owner's
    /// two-person chat with it (D-136).
    pub fn with_activity(mut self, activity: FullActivity) -> Self {
        self.activity = activity;
        self
    }

    /// Sets whether the owner may override who may prompt and approve per chat from the chat
    /// (D-200). On by default.
    pub fn with_chat_rights(mut self, allow: bool) -> Self {
        self.allow_chat_rights = allow;
        self
    }

    /// Answers `answers` in each group whose owner has not chosen otherwise (D-204). Mentions and
    /// replies by default (D-075).
    pub fn with_answers(mut self, answers: Answers) -> Self {
        self.answers = answers;
        self
    }

    /// Checks for newer releases of `programs` where the owner has not chosen otherwise when
    /// `standing` is true (D-210). Off by default.
    pub fn with_update_check(mut self, standing: bool, programs: Vec<Program>) -> Self {
        self.update_check = standing;
        self.programs = programs;
        self
    }

    /// Says `info` of the agent in its session items (D-175).
    pub fn with_info(mut self, info: AgentInfo) -> Self {
        self.info = info;
        self
    }

    /// Offers each chat a folder setting, by `rule`: for a driver that works in a folder of its own,
    /// which a chat may move (D-101).
    ///
    /// A folder a chat chose earlier is checked again by `rule`, since the owner may have changed
    /// the settings: one no longer allowed, or no longer there, is the chat's no more, and nor is
    /// its session there, so the chat's next prompt starts a session in the driver's own folder.
    pub fn with_folders(mut self, rule: FolderRule) -> Self {
        let allowed = |folder: &PathBuf| {
            let still = (folder.to_str()).and_then(|f| rule.check(f, rule.default_folder()).ok());
            still.as_ref() == Some(folder)
        };
        let not_allowed: Vec<String> = (self.saved.chats.ids())
            .filter(|chat| chat.folder.as_ref().is_some_and(|folder| !allowed(folder)))
            .map(|chat| chat.id.clone())
            .collect();
        for chat in not_allowed {
            let chat = self.named_mut(&chat);
            (chat.folder, chat.session) = (None, None);
        }
        self.folders = Some(rule);
        self
    }

    /// Every group id this conversation holds state or configuration for, so the core can check
    /// whether MDK replaced any of them via `ReInit`.
    pub fn known_groups(&self) -> Vec<GroupKey> {
        let mut groups: BTreeSet<GroupKey> = self.saved.chats.known().cloned().collect();
        groups.extend(self.activity.listed_groups().iter().cloned());
        groups.extend(self.saved.items.values().map(|r| r.group.clone()));
        groups.extend((self.saved.forgotten.values()).filter_map(|f| f.group.clone()));
        groups.extend(self.saved.pending.values().map(|p| p.group.clone()));
        groups.extend(self.saved.outbox.values().map(|q| q.group.clone()));
        groups.into_iter().collect()
    }

    /// Moves all state and configuration for `old` to `new` after a `ReInit` ciphersuite upgrade,
    /// preserving the opaque `chat_id` (and therefore the chat's session, folder, rights, answers,
    /// activity level, and liveness status). Returns whether anything changed.
    pub fn rebind_group(&mut self, old: &GroupKey, new: &GroupKey) -> bool {
        if old == new {
            return false;
        }
        let moved = self.saved.rebind(old, new);
        self.activity.rebind(old, new) || moved
    }

    /// Moves the chat in `old` to `new`, as [`Conversation::rebind_group`]. If the core took `new`
    /// for a chat by itself before, the chat goes on in the items of the core's own that it has
    /// there: MDK puts what was sent in the old group before them, and apps go by the newest. The
    /// status notice there is the chat's from now on (D-199), and one edit shows the chat's current
    /// session in the session item there (D-175).
    pub(crate) fn move_chat(&mut self, old: &GroupKey, new: &GroupKey) {
        let session = |talk: &Self| {
            let chat = talk.saved.chats.named(new)?;
            talk.current_session(&chat.id)
        };
        // Read before the move: nothing says after it which group an item went out in.
        let own_session = session(self).filter(|key| joined_item(&self.saved.items[key]));
        let own_status = self.saved.status_key(new).cloned();
        self.rebind_group(old, new);
        if let Some(own) = own_status {
            let now = self.saved.status_key(new).cloned();
            if now.as_deref().is_none_or(|now| self.gives_way(now, &own)) {
                // Nothing more is sent of the one that is left, not even what MDK was handed: as no
                // chat's status any more, it would not be kept from others who join (D-199).
                (self.saved.outbox).retain(|q| Some(q.what.key()) != now.as_deref());
                let chat = self.chat_id(new);
                self.named_mut(&chat).status = Some(own);
            }
        }
        if let Some(own) = own_session {
            if let Some(now) = session(self) {
                if self.gives_way(&now, &own) {
                    self.change_places(&now, &own);
                    let last = self.saved.items[&now].last.clone();
                    self.queue_versions(&now, new, last, Vec::new(), None);
                }
            } else {
                let chat = self.chat_id(new);
                self.named_mut(&chat).current = Some(own);
            }
        }
    }

    /// Whether the chat goes on in the place of `own`, one of the core's own items, and not in that
    /// of the one named `now`: not if it never gets `own`, nor if `now` is still to come, as it is
    /// the newest then. What is queued of the one that is left is dropped, where it may be.
    fn gives_way(&mut self, now: &str, own: &str) -> bool {
        if now == own {
            return false;
        }
        // One that names no session is the core's own too: the chat needs no two that MDK never got.
        let record = &self.saved.items[now];
        let wanted = record.last.header().session.is_some() || self.stays(now);
        let to_come = record.first.is_none() && wanted;
        if self.stays(own) && !to_come {
            self.drop_unsent(now);
            return true;
        }
        self.drop_unsent(own);
        // What MDK was handed of `own` goes before one that is still to come.
        let at = self.saved.outbox.position(|q| q.what.key() == own);
        if let Some(queued) = at.and_then(|at| self.saved.outbox.remove(&at)) {
            self.saved.outbox.push_front(queued);
        }
        false
    }

    /// Puts the session item named `now` in the place that `own`, one of the core's own, has in the
    /// chat, and `own` in its place.
    fn change_places(&mut self, now: &str, own: &str) {
        self.drop_unsent(own);
        let known = "an item the core knows";
        let mut other = self.saved.items.remove(own).expect(known);
        let record = self.saved.items.get_mut(now).expect(known);
        std::mem::swap(&mut record.first, &mut other.first);
        std::mem::swap(&mut record.first_token, &mut other.first_token);
        // They go on above all that either place has shown: the highest version counts.
        record.version = record.version.max(other.version);
        other.version = record.version;
        self.saved.items.insert(own.to_string(), other);
        // What MDK was handed for a place goes with it: MDK takes nothing else under its token.
        for queued in (self.saved.outbox).each_mut(|q| [now, own].contains(&q.what.key())) {
            if let Sending::Item { key, .. } = &mut queued.what {
                *key = String::from(if key == now { own } else { now });
            }
        }
    }

    /// Whether the chat has the item named `key`, or gets it whatever [`Self::drop_unsent`] drops.
    fn stays(&self, key: &str) -> bool {
        self.saved.items[key].first.is_some()
            || (self.saved.outbox.values()).any(|q| q.what.key() == key && !unsent(q))
    }

    /// Drops what is queued of the item named `key` and may be ([`unsent`]).
    fn drop_unsent(&mut self, key: &str) {
        (self.saved.outbox).retain(|q| q.what.key() != key || !unsent(q));
    }

    /// The folder a chat's sessions work in: the one it chose, or else the driver's own. `None`
    /// when the driver states no folder.
    pub fn chat_folder(&self, chat: &ChatId) -> Option<PathBuf> {
        let rule = self.folders.as_ref()?;
        Some((self.chosen_folder(chat)).unwrap_or_else(|| rule.default_folder().to_path_buf()))
    }

    /// The folder a chat chose for its sessions, if it chose one (D-101).
    pub fn chosen_folder(&self, chat: &ChatId) -> Option<PathBuf> {
        self.folders.as_ref()?;
        self.saved.chats.by_id(&chat.0)?.folder.clone()
    }

    /// Puts back, for the simulator, the bug that read settles only from items, never from the
    /// agent's words (`docs/design/verification.md`).
    #[cfg(feature = "sim-bugs")]
    pub fn settles_only_from_items(&mut self, on: bool) {
        self.bug_settles_only_from_items = on;
    }

    /// What to keep across a restart.
    pub fn saved(&self) -> &Saved {
        &self.saved
    }

    /// The same, for what a running core keeps of itself, and to save it.
    pub(crate) fn saved_mut(&mut self) -> &mut Saved {
        &mut self.saved
    }

    /// After a restart: closes as interrupted every item a stopped core left open, and settles as
    /// failed every request it left unsettled (D-070).
    pub fn recover(&mut self) -> Vec<Act> {
        self.ended()
    }

    /// The driver stopped: closes every item still open, and settles every request still open as
    /// failed (D-058, D-070).
    pub fn ended(&mut self) -> Vec<Act> {
        // Requests first, so an answer whose item closes now is settled as failed (D-070), not
        // by the net for an item that stopped waiting.
        let mut acts = Vec::new();
        self.late.clear();
        let pending: Vec<String> = self.saved.pending.keys().cloned().collect();
        for request in pending {
            acts.extend(self.refuse(&request, Refusal::new(Reason::Failed)));
        }
        acts.extend(self.close_open());
        acts
    }

    /// A chat message arrived.
    pub fn heard(&mut self, heard: Heard) -> Vec<Act> {
        if heard.author == self.agent || !self.first_time(&heard.chat.group, &heard.event) {
            return Vec::new();
        }
        self.note_place(&heard.chat, &heard.author);
        let addressed = heard.chat.direct
            || heard.mentions_agent
            || heard
                .reply_to
                .as_ref()
                .is_some_and(|q| q.author == self.agent);
        // In a group the owner set to answer every message, a message for nobody in particular
        // is the agent's too when its author may prompt there, and never another agent's
        // (D-175, D-204).
        let every = !addressed
            && self.answers_in(&heard.chat.group) == Answers::EveryMessage
            && !self.is_agent(&heard.chat.group, &heard.author);
        if !addressed && !every {
            return Vec::new();
        }
        let chat = self.chat(&heard.chat);
        let mut accepted = Vec::new();
        let mut skipped = Vec::new();
        for file in heard.incoming_files {
            if accepted.len() >= MAX_INBOUND_FILES_PER_MESSAGE {
                skipped.push((file, "too many attachments on one message"));
                continue;
            }
            match self.capabilities.files_in {
                FilesIn::None => skipped.push((file, "this agent does not accept files")),
                FilesIn::Images if !file.media_type.starts_with("image/") => {
                    skipped.push((file, "this agent accepts images only"));
                }
                FilesIn::Images | FilesIn::Any => accepted.push(file),
            }
        }
        let mut text = heard.text;
        for (file, why) in skipped {
            if !text.is_empty() {
                text.push('\n');
            }
            let name = excerpt_field(&file.name, 200);
            let kind = excerpt_field(&file.media_type, 200);
            text.push_str(&format!("[attachment not passed: {name} ({kind}); {why}]"));
        }
        // Check authorization on the final prompt text (including any appended skipped-file
        // notes) so untrusted attachment metadata can never smuggle a `Position::Anywhere`
        // approval directive past `needed_for` (D-032, D-047).
        let right = needed_for(&text, &self.capabilities.approval_commands);
        if !self.holds(&heard.chat.group, &heard.author, right) {
            // Another agent is told nothing: a notice could start the two answering each other
            // without end (D-175). Nor is someone who did not address the agent (D-204).
            if !addressed || self.is_agent(&heard.chat.group, &heard.author) {
                return Vec::new();
            }
            let notice = self.notice(&heard.chat.group, &chat, "not_allowed", not_allowed(right));
            return vec![self.send_notice(
                &heard.chat.group,
                notice,
                Some(heard.event),
                Vec::new(),
            )];
        }
        let message = self.make_id("m");
        self.messages.insert(message.clone(), heard.event.clone());
        let reply_to = heard.reply_to.map(|q| Quoted {
            message: self.message_id_for(&q.event),
            text: q.text,
            author: self.person(&q.author, q.author_name),
        });
        // One to resume (D-065), so none that shows and has had no turn yet.
        let session = (self.saved.chats.named(&heard.chat.group)).and_then(|c| c.session.clone());
        let prompt = Prompt {
            message: MessageId(message),
            text,
            chat,
            sender: self.person(&heard.author, heard.author_name),
            reply_to,
            attachments: heard.attachments,
            session,
            // The program says both as it hands the prompt over, which may wait first.
            reactions: Vec::new(),
            owners_chat: false,
        };
        let prompt = self.prompt_now(&heard.chat.group, &prompt);
        if accepted.is_empty() {
            vec![Act::Prompt(prompt)]
        } else {
            vec![Act::PromptWithFiles {
                prompt,
                group: heard.chat.group,
                event: heard.event,
                files: accepted,
            }]
        }
    }

    /// `prompt`, heard in `group`, for the chat as it is now, since it may have waited to be handed
    /// over. The chat goes by another id if it moved to a group with a session of its own, and
    /// that session is the one to resume then. The driver may have taken a prompt for the chat, and
    /// has its session (D-065). And the folder is the one the chat works in now, or moves to
    /// (D-101).
    pub(crate) fn prompt_now(&self, group: &GroupKey, prompt: &Prompt) -> Prompt {
        let mut prompt = prompt.clone();
        let Some(named) = self.saved.chats.named(group) else {
            return prompt;
        };
        if prompt.chat.id.0 != named.id {
            prompt.chat.id = ChatId(named.id.clone());
            prompt.session.clone_from(&named.session);
        }
        if self.progress(group).is_some_and(|chat| chat.taken) {
            prompt.session = None;
        }
        prompt.chat.folder =
            (self.moving_to(&named.id)).or_else(|| self.chosen_folder(&prompt.chat.id));
        prompt
    }

    /// Someone reacted to one of the agent's messages in `group` (D-237). It starts nothing, and
    /// nobody is told anything: it waits for the chat's next prompt. One from someone who may not
    /// prompt here is passed over.
    pub fn reacted(&mut self, group: &GroupKey, author: &PubKey, reaction: HeldReaction) {
        if self.first_time(group, &reaction.event) && self.holds(group, author, Right::Prompt) {
            self.hold_reactions(group, [reaction]);
        }
    }

    /// What was reacted to the agent's messages in `group` and waits for the chat's next prompt,
    /// oldest first.
    pub fn reactions(&self, group: &GroupKey) -> &[HeldReaction] {
        (self.saved.chats.get(group)).map_or(&[], |chat| &chat.reactions)
    }

    /// Holds `reactions` too for the next prompt in `group`.
    pub(crate) fn hold_reactions(
        &mut self,
        group: &GroupKey,
        reactions: impl IntoIterator<Item = HeldReaction>,
    ) {
        self.saved.chats.entry(group).hold_reactions(reactions);
    }

    /// Puts into `prompt`, which goes to the driver now, what was reacted in `group` since the last
    /// one, `shown` as the chat shows it now, but for what is from someone who may no longer prompt
    /// here. Nothing is held any longer: what was comes back.
    pub(crate) fn pass_on_reactions(
        &mut self,
        group: &GroupKey,
        shown: Vec<HeardReaction>,
        prompt: &mut Prompt,
    ) -> Vec<HeldReaction> {
        for reaction in shown {
            if self.holds(group, &reaction.author, Right::Prompt) {
                prompt.reactions.push(Reaction {
                    emoji: reaction.emoji,
                    by: self.person(&reaction.author, reaction.author_name),
                    text: reaction.text,
                });
            }
        }
        std::mem::take(&mut self.saved.chats.entry(group).reactions)
    }

    /// The chat that `heard` is a control for, if the driver has to be ready for it first
    /// ([`marmot_agent_driver::Driver::ready`]). An answer and a Stop never wait. Nor does what the
    /// core does itself, such as a setting of its own, or does not pass on, such as what its sender
    /// may not ask for. Nor can anything be under way in a chat the core gave no id yet.
    pub(crate) fn control_for(&self, heard: &HeardRequest) -> Option<ChatId> {
        let asked = heard.asked.as_ref().ok()?;
        let for_driver = match asked {
            Asked::NewSession | Asked::Own { .. } => true,
            Asked::Set { setting, .. } => CoreSetting::named(setting).is_none(),
            Asked::Choice { .. } | Asked::Questions { .. } | Asked::Interrupt => false,
        };
        let group = &heard.chat.group;
        let id = &self.saved.chats.named(group)?.id;
        let passed_on = for_driver
            && !heard.late()
            && self.holds(group, &heard.author, self.right_for(id, asked));
        passed_on.then(|| ChatId(id.clone()))
    }

    /// Whether `asked` is a Stop that names no item, and comes right behind a message that the
    /// driver took and whose turn has yet to show. It is for that turn, so it waits for it
    /// (D-244), though not for long: a message can start none.
    pub(crate) fn stop_is_early(&self, asked: &HeardRequest) -> bool {
        let group = &asked.chat.group;
        asked.target.is_none()
            && matches!(asked.asked, Ok(Asked::Interrupt))
            && !asked.late()
            && self.holds(group, &asked.author, Right::Prompt)
            && (self.progress(group).and_then(|chat| chat.starting.as_ref()))
                .is_some_and(|(_, since)| since.elapsed() < TURN_WAIT)
            && (self.saved.chats.named(group)).is_some_and(|chat| !self.has_open_turn(&chat.id))
    }

    /// Tells a chat why one or more inbound attachments could not reach the harness.
    pub fn attachment_notice(
        &mut self,
        group: &GroupKey,
        chat: &Chat,
        about: Option<EventKey>,
        detail: &str,
    ) -> Act {
        let notice = self.notice(group, chat, "failed", detail.into());
        self.send_notice(group, notice, about, Vec::new())
    }

    /// The driver took a prompt, or refused it. A refused prompt is not sent again (D-037); the
    /// person is told.
    pub fn prompted(&mut self, prompt: &Prompt, result: Result<(), Refusal>) -> Vec<Act> {
        match result {
            Ok(()) => {
                self.note_taken(&prompt.chat.id.0);
                if let Some(group) = self.group_of(&prompt.chat.id.0) {
                    let now = (prompt.message.clone(), Instant::now());
                    self.progress_mut(&group).starting = Some(now);
                }
                Vec::new()
            }
            Err(refusal) => {
                let Some(group) = self.group_of(&prompt.chat.id.0) else {
                    return Vec::new();
                };
                let about = self.messages.get(&prompt.message.0).cloned();
                let notice = self.notice(
                    &group,
                    &prompt.chat,
                    reason_word(refusal.reason),
                    not_delivered(&refusal),
                );
                vec![self.send_notice(&group, notice, about, Vec::new())]
            }
        }
    }

    /// An answer or a control arrived (D-027, D-028, D-039).
    pub fn asked(&mut self, heard: HeardRequest) -> Vec<Act> {
        if heard.author == self.agent || !self.first_time(&heard.chat.group, &heard.event) {
            return Vec::new();
        }
        self.note_place(&heard.chat, &heard.author);
        let chat = self.chat(&heard.chat);
        if heard.late() {
            return Vec::new();
        }
        // The right comes first: someone without it is told only that, and nothing of the item
        // the request names, whether it exists, waits or was answered (S6).
        let asked = match &heard.asked {
            Ok(asked) => asked.clone(),
            // What cannot be read cannot say which right it needs, and every action needs one of
            // the two: either is enough to be told why it was not read (D-032, D-140).
            Err(unreadable) => {
                let holds = |right| self.holds(&heard.chat.group, &heard.author, right);
                if !holds(Right::Prompt) && !holds(Right::Approve) {
                    return self.not_allowed(&heard, &chat, Right::Prompt);
                }
                let reason = match unreadable {
                    Unreadable::UnknownAction => Reason::NotSupported,
                    Unreadable::Invalid => Reason::Invalid,
                };
                return self.refuse_now(&heard, &chat, Refusal::new(reason));
            }
        };
        if let Asked::Set { setting, value } = &asked
            && let Some(core) = CoreSetting::named(setting)
        {
            return self.set_core_setting(&heard, &chat, core, value);
        }
        let right = self.right_for(&chat.id.0, &asked);
        if !self.holds(&heard.chat.group, &heard.author, right) {
            return self.not_allowed(&heard, &chat, right);
        }
        let target_key = heard
            .target
            .as_ref()
            .and_then(|t| self.item_by_first(&heard.chat.group, t));
        if heard.target.is_some() && target_key.is_none() {
            return self.refuse_now(&heard, &chat, Refusal::new(Reason::UnknownItem));
        }
        let answering = matches!(asked, Asked::Choice { .. } | Asked::Questions { .. });
        let session_control = matches!(
            asked,
            Asked::Set { .. } | Asked::Own { .. } | Asked::NewSession
        );
        let current_session = session_control
            && target_key.is_some()
            && self.current_session(&chat.id.0) == target_key;
        let answers = target_key.clone().filter(|_| answering);
        // Until the core learns that an item went out, its record has no thread: it goes in this one.
        let target = target_key.map(|key| Record {
            thread: self.thread_of(&key),
            ..self.saved.items[&key].clone()
        });
        // A Stop in a subagent's thread stops that subagent and those it started (D-149).
        let subagent = (target.as_ref())
            .filter(|_| matches!(asked, Asked::Interrupt))
            .and_then(|record| self.stops_one(record));
        // One that points at an item acts only while the item is live, and an answer only while
        // its item is waiting and nobody has answered it first (D-028). A Stop of one subagent
        // acts while any of what it stops still works, which only the driver knows: a subagent
        // that ended can have started one that still works (D-123).
        if let Some(record) = target.as_ref().filter(|_| subagent.is_none()) {
            let waiting = record.last.header().state == State::Waiting;
            let refusal = if answering && self.saved.pending.values().any(|p| p.answers == answers)
            {
                Some(Reason::AlreadyAnswered)
            } else if answering && !waiting {
                Some(Reason::NotWaiting)
            } else if !record.open() && !current_session {
                // `set`, `own` and `new_session` act on the chat's current session item whatever
                // its state, including the core's joined item and an ended session (D-175, D-190).
                Some(Reason::NothingToDo)
            } else {
                None
            };
            if let Some(reason) = refusal {
                return self.refuse_now(&heard, &chat, Refusal::new(reason));
            }
        }
        let by = self.person(&heard.author, heard.author_name.clone());
        let request = RequestId(self.make_id("r"));
        let act = match self.translate(&heard, &asked, &chat, target.as_ref(), &request, by) {
            Ok(act) => act,
            Err(refusal) => return self.refuse_now(&heard, &chat, refusal),
        };
        self.note_stop(&heard, &chat.id.0, &act);
        let moving = matches!(&asked, Asked::Set { setting, .. } if self.moves_folder(setting));
        let new_session = matches!(asked, Asked::NewSession) || moving;
        let folder = match &act {
            Act::Control(Control {
                action: Action::NewSession { chat, .. },
                ..
            }) => chat.folder.clone(),
            _ => None,
        };
        self.saved.pending.insert(
            request.0.clone(),
            Pending {
                event: heard.event,
                group: heard.chat.group,
                chat: chat.id.0,
                new_session,
                folder,
                moves: moving,
                answers,
                deadline: None,
            },
        );
        vec![act]
    }

    /// The subagent a Stop that points at `record` stops alone, with those it started, to a
    /// driver that can stop one (D-123, D-149): a subagent's own `task` item names that subagent,
    /// and any other item the subagent it belongs to, when it went in that subagent's thread.
    /// `None` stops the whole turn: for an item of no subagent's, a task that is not a subagent's,
    /// and an item shown in the main chat, as a subagent's approval in a chat not sent the agent's
    /// full activity, where the chat sees only the turn (D-136).
    fn stops_one(&self, record: &Record) -> Option<ItemId> {
        let caps = &self.capabilities;
        if !(caps.subagents && caps.stop_subagent) {
            return None;
        }
        let header = record.last.header();
        match record.last.body() {
            Body::Task(task) if task.kind == "subagent" => Some(header.item.clone()),
            _ => header.subagent.clone().filter(|_| record.thread.is_some()),
        }
    }

    /// The driver request a request becomes, or why it cannot be one.
    #[expect(clippy::too_many_lines, reason = "#506: split it before you change it")]
    fn translate(
        &self,
        heard: &HeardRequest,
        asked: &Asked,
        chat: &Chat,
        target: Option<&Record>,
        request: &RequestId,
        by: Person,
    ) -> Result<Act, Refusal> {
        let subagent = target.and_then(|record| self.stops_one(record));
        let target = target.map(|record| &record.last);
        let control = |action| {
            Act::Control(Control {
                request: request.clone(),
                by: by.clone(),
                action,
            })
        };
        let session_of = |target: Option<&AgentEvent>| {
            target
                .and_then(|t| t.header().session.clone())
                .or_else(|| self.session(&chat.id.0).cloned())
                .ok_or(Refusal::new(Reason::NothingToDo))
        };
        Ok(match asked {
            Asked::Choice { choice } => {
                let target = target.filter(|t| matches!(t.body(), Body::Approval(_)));
                let target = target.ok_or(Refusal::new(Reason::UnknownItem))?;
                let answer = Answer {
                    request: request.clone(),
                    item: target.header().item.clone(),
                    by: by.clone(),
                    given: Given::Choice(choice.clone()),
                };
                Act::Answer(answer)
            }
            Asked::Questions { questions } => {
                let target = target.ok_or(Refusal::new(Reason::UnknownItem))?;
                let Body::Question(question) = target.body() else {
                    return Err(Refusal::new(Reason::UnknownItem));
                };
                // A secret is answered only where nobody else reads it (D-041).
                let secret = question.questions().iter().any(|q| q.secret);
                if secret && heard.chat.members > 2 {
                    return Err(Refusal {
                        reason: Reason::NotSupported,
                        detail: Some("A secret answer is taken only in a two-person chat. Answer it at the terminal.".into()),
                        unanswered: false,
                        ended: false,
                    });
                }
                let replies = questions
                    .iter()
                    .map(|q| Reply {
                        question: q.question.clone(),
                        options: q.options.clone(),
                        text: q.text.clone(),
                    })
                    .collect();
                let answer = Answer {
                    request: request.clone(),
                    item: target.header().item.clone(),
                    by: by.clone(),
                    given: Given::Questions(replies),
                };
                Act::Answer(answer)
            }
            Asked::Interrupt => {
                let turn = match target {
                    Some(t) => t.header().turn.clone(),
                    None => self.open_turn(&chat.id.0),
                };
                let turn = turn.ok_or(Refusal::new(Reason::NothingToDo))?;
                control(Action::Interrupt { turn, subagent })
            }
            Asked::NewSession => {
                let session = match target {
                    Some(t) => t.header().session.clone(),
                    None => self.session(&chat.id.0).cloned(),
                };
                let chat = chat.clone();
                control(Action::NewSession { chat, session })
            }
            Asked::Set { setting, value } if self.moves_folder(setting) => {
                // It applies from the chat's next session, so it starts one there (D-101).
                let rule = self.folders.as_ref().expect("a driver with a folder");
                let current = self.chat_folder(&chat.id).expect("a driver with a folder");
                let folder = rule.check(value, &current)?;
                let session = match target {
                    Some(t) => t.header().session.clone(),
                    None => self.session(&chat.id.0).cloned(),
                };
                let chat = Chat {
                    folder: Some(folder),
                    ..chat.clone()
                };
                control(Action::NewSession { chat, session })
            }
            Asked::Set { setting, value } => {
                let session = session_of(target)?;
                control(Action::Set {
                    session,
                    setting: setting.clone(),
                    value: value.clone(),
                })
            }
            Asked::Own { id } => {
                let session = session_of(target)?;
                control(Action::Own {
                    session,
                    id: id.clone(),
                })
            }
        })
    }

    /// The driver took an answer or a control, or refused it, at `now` on the core's clock, in
    /// seconds. A refusal settles it with a notice that says why (D-028).
    pub fn requested(
        &mut self,
        request: &RequestId,
        result: Result<(), Refusal>,
        now: u64,
    ) -> Vec<Act> {
        match result {
            Ok(()) => {
                let limit = self.effect_limit(&request.0);
                if let Some(pending) = self.saved.pending.get_mut(&request.0) {
                    // An answer keeps its place until its item stops waiting, so a second answer
                    // is still refused (D-028); only a control is settled for want of an effect.
                    if pending.answers.is_none() {
                        pending.deadline = Some(now + limit);
                    }
                    if pending.new_session {
                        let chat = pending.chat.clone();
                        self.note_taken(&chat);
                    }
                }
                Vec::new()
            }
            Err(refusal) => {
                self.stops.remove(&request.0);
                self.refuse(&request.0, refusal)
            }
        }
    }

    /// Whether a control the driver took waits past its deadline at `now`, so that
    /// [`Self::overdue`] would settle one.
    pub fn is_overdue(&self, now: u64) -> bool {
        (self.saved.pending.iter()).any(|(request, p)| self.is_due(request, p.deadline, now))
    }

    /// The time is `now` on the core's clock, in seconds: settles with a notice one control the
    /// driver took whose effect has not shown by its deadline, as when a setting is set to the
    /// value it already had and the harness shows nothing (D-087). One at a time, so each is saved
    /// as settled before the next: call again until it gives nothing. A Stop can be different: its
    /// chat may be told more, or the harness restarted ([`stops`], D-247).
    pub fn overdue(&mut self, now: u64) -> Vec<Act> {
        let late = self
            .saved
            .pending
            .iter()
            .find(|(request, p)| self.is_due(request, p.deadline, now))
            .map(|(request, _)| request.clone());
        let Some(request) = late else {
            return Vec::new();
        };
        if let Some(acts) = self.not_stopped(&request) {
            return acts;
        }
        // A new session the harness starts after all is still the chat's, in its folder: it is
        // kept, to be known when it shows (D-101).
        if let Some(pending) = self.saved.pending.get(&request)
            && pending.new_session
        {
            let late = Late {
                chat: pending.chat.clone(),
                folder: pending.folder.clone(),
            };
            self.late.insert(request.clone(), late);
        }
        self.settle_pending(&request, "no_effect", NO_EFFECT.into())
    }

    /// An event from the driver.
    #[expect(clippy::too_many_lines, reason = "#506: split it before you change it")]
    pub fn emitted(&mut self, emitted: Emitted) -> Vec<Act> {
        let header = emitted.event.header().clone();
        let chat = emitted
            .chat
            .as_ref()
            .map(|c| c.0.clone())
            .or_else(|| self.chat_of_session(header.session.as_ref()));
        let Some(chat) = chat else {
            return Vec::new();
        };
        self.moved(&chat, &emitted);
        for request in &emitted.settles {
            self.stops.remove(&request.0);
        }
        let emitted = self.show_folder(&chat, emitted);
        let Some(group) = self.group_of(&chat) else {
            return Vec::new();
        };
        let emitted = self.show_rights(&chat, &group, emitted);
        let key = format!("{chat}/{}", header.item.as_str());
        // A session that has not ended is the chat's now, as the first one is in place of the
        // core's own (D-175).
        if matches!(emitted.event.body(), Body::Session(_)) && header.state != State::Done {
            self.named_mut(&chat).current = Some(key.clone());
        }
        let shows = header.session.is_some() && self.session(&chat) == header.session.as_ref();
        let known = self.saved.chats.entry(&group);
        if matches!(emitted.event.body(), Body::Session(_)) && header.session.is_some() {
            match header.state {
                // The session has ended, as a new session ends the one before: it is no longer
                // the chat's to resume (D-065).
                State::Done if shows => known.set_session(None, false),
                // One the core closed because something stopped is closed as cancelled, and stays
                // the chat's, if it was.
                State::Done | State::Cancelled => {}
                _ if shows => {}
                // One that shows while a message waits for the driver has held none, and a harness
                // need not keep such a one, also if somebody asked for it (D-244).
                _ => {
                    let unused = known.progress.held.iter().any(|held| !held.fetching);
                    known.set_session(header.session.clone(), unused);
                }
            }
        } else if shows && header.turn.is_some() {
            // The harness works in it, so it has it.
            known.set_session(header.session.clone(), false);
        }
        let session = header.session.as_ref().map(|s| s.as_str().to_string());
        let number = (self.saved.numbers).get_or_insert_with(session.unwrap_or_default(), || 0);
        *number = header.seq.max(*number);
        let started_by = match emitted.event.body() {
            Body::Turn(_) => emitted
                .prompts
                .first()
                .and_then(|m| self.messages.get(&m.0).cloned()),
            _ => None,
        };
        // The turn of the chat's last message shows: a Stop may have waited for it, unread.
        let progress = self.progress_mut(&group);
        let shows = |(message, _): &mut (MessageId, _)| emitted.prompts.contains(message);
        progress.behind |= progress.starting.take_if(shows).is_some();
        // The subagent whose work it is, by its `task` item, from a driver whose harness tells
        // them apart (D-124).
        let subagent = (header.subagent.as_ref())
            .filter(|_| self.capabilities.subagents)
            .map(|task| format!("{chat}/{}", task.as_str()));
        let turn_open =
            matches!(emitted.event.body(), Body::Session(_)) && self.has_open_turn(&chat);
        let full_activity = self.full_activity(&group);
        // Borrowed once, so the item and the rest of the state can be held together.
        let saved = &mut self.saved;
        let record = saved.items.get_or_insert_with(key.clone(), || {
            let at = saved.forgotten.position(|f| f.key == key);
            let (first, first_token, version, thread) =
                match at.and_then(|at| saved.forgotten.remove(&at)) {
                    Some(f) => (f.first, f.first_token, f.version, f.thread),
                    None => (None, None, 0, None),
                };
            Record {
                group: group.clone(),
                chat: chat.clone(),
                first,
                first_token,
                version,
                last: emitted.event.clone(),
                words: None,
                started_by: None,
                held: Vec::new(),
                closed_in_chat: false,
                subagent: None,
                thread,
                main_chat: false,
                held_session: None,
            }
        });
        if record.first.is_none() && record.subagent.is_none() {
            record.subagent = subagent;
        }
        // Hold mid-turn `context`-only session edits until fill moves by a coarse step or the
        // turn ends, so a burst of updates does not flood the encrypted group chat (D-198).
        if record.version > 0
            && emitted.settles.is_empty()
            && turn_open
            && should_hold_context_edit(&record.last, &emitted.event)
        {
            record.held_session = Some(emitted.event);
            return Vec::new();
        }
        let was_waiting = record.last.header().state == State::Waiting;
        record.held_session = None;
        record.last = emitted.event.clone();
        if record.started_by.is_none() {
            record.started_by = started_by;
        }
        let open = record.open();
        // Not queued to a chat that is not sent the agent's full activity. The item is kept all
        // the same, so a Stop finds a subagent's turn by it (D-117). A chat the core has not
        // read yet is decided when the send is taken.
        let settles_here = (emitted.settles.iter())
            .any(|r| (saved.pending.get(&r.0)).is_some_and(|p| p.group == group));
        if full_activity == Some(false) && !activity::for_every_chat(&emitted.event, settles_here) {
            let requests: Vec<String> = emitted.settles.iter().map(|r| r.0.clone()).collect();
            let acts = self.settle_for_hidden(&chat, &group, header.turn.as_ref(), &requests);
            self.keep_track(key, open);
            return acts;
        }
        // What the turn's next version settles: what words sent as an edit name, since an edit
        // cannot carry tags; what words that do not change name; and what is over the most one
        // event carries.
        let mut by_turn = Vec::new();
        let mut words = None;
        #[allow(unused_mut)]
        let mut named = emitted.settles.as_slice();
        #[cfg(feature = "sim-bugs")]
        if self.bug_settles_only_from_items {
            named = &[];
        }
        if let Body::Message(message) = emitted.event.body() {
            for request in named {
                let ours = (saved.pending.get(&request.0)).is_some_and(|p| p.group == group);
                if ours && !record.held.contains(&request.0) {
                    record.held.push(request.0.clone());
                }
            }
            let text = message_text(&header, message);
            if !text.is_empty() && record.words.as_deref() != Some(text.as_str()) {
                record.words = Some(text.clone());
                // A new chat message carries what the words settle.
                let mut held = std::mem::take(&mut record.held);
                let first_words =
                    record.first.is_none() && !(saved.outbox.values()).any(|q| q.what.key() == key);
                let remark = message.phase == Some(marmot_agent_events::body::Phase::Commentary);
                let settles = if first_words {
                    // As many as MDK takes in a chat message, sized by the event ids their tags
                    // carry; the turn carries the rest. What is no longer pending settles nothing.
                    held.retain(|r| (saved.pending.get(r)).is_some_and(|p| p.group == group));
                    let events: Vec<EventKey> = held
                        .iter()
                        .map(|r| saved.pending[r].event.clone())
                        .collect();
                    let fit = carrier::words_settles_fit(header.turn.as_ref(), remark, &events);
                    by_turn = held.split_off(fit);
                    take_pending(&mut saved.pending, &group, &held)
                } else {
                    by_turn = held;
                    Vec::new()
                };
                words = Some(Sending::Words {
                    key: key.clone(),
                    text,
                    turn: header.turn.clone(),
                    remark,
                    edit: record.first.clone(),
                    settles,
                    thread: None,
                });
            } else if !open {
                // The words are final and go out no more: what they name is not lost.
                by_turn = std::mem::take(&mut record.held);
            }
        }
        let mut acts: Vec<Act> = Vec::new();
        if let Some(words) = words {
            acts.push(self.queue(&group, words, None));
        }
        if matches!(emitted.event.body(), Body::Message(_)) {
            if !by_turn.is_empty() {
                // Shown by words still to go out: if MDK refuses them, the turn shows nothing.
                let words = (self.saved.outbox.values().rev())
                    .find(|q| q.what.key() == key && matches!(q.what, Sending::Words { .. }))
                    .map(|q| q.token.clone());
                let turn = header.turn.as_ref();
                acts.extend(self.settle_by_turn(&key, &chat, &group, turn, by_turn, words));
            }
        } else {
            let requests: Vec<String> = emitted.settles.iter().map(|r| r.0.clone()).collect();
            let settles = take_pending(&mut self.saved.pending, &group, &requests);
            acts.extend(self.queue_versions(&key, &group, emitted.event.clone(), settles, None));
        }
        // An answer the driver took whose item stopped waiting without naming it had no effect,
        // and is settled now rather than when the driver stops (D-087).
        if was_waiting && header.state != State::Waiting {
            let unsettled: Vec<String> = (self.saved.pending.iter())
                .filter(|(_, p)| p.answers.as_deref() == Some(key.as_str()))
                .map(|(request, _)| request.clone())
                .collect();
            for request in unsettled {
                acts.extend(self.settle_pending(&request, "no_effect", NO_EFFECT.into()));
            }
        }
        self.keep_track(key, open);
        if matches!(emitted.event.body(), Body::Turn(_)) && !open && !self.has_open_turn(&chat) {
            acts.extend(self.flush_held_sessions(&chat, &group));
        }
        acts
    }

    /// Whether a main-chat turn is currently open in `chat` (subagent turns do not count).
    fn has_open_turn(&self, chat: &str) -> bool {
        self.saved.items.values().any(|r| {
            r.chat == chat
                && r.subagent.is_none()
                && matches!(r.last.body(), Body::Turn(_))
                && r.open()
        })
    }

    /// Flushes any mid-turn `context`-only session edits held for `chat` once its turn ends (D-198).
    fn flush_held_sessions(&mut self, chat: &str, group: &GroupKey) -> Vec<Act> {
        let keys: Vec<String> = self
            .saved
            .items
            .iter()
            .filter(|(_, r)| r.chat == chat && r.held_session.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        let mut acts = Vec::new();
        for key in keys {
            let Some(record) = self.saved.items.get_mut(&key) else {
                continue;
            };
            let Some(held) = record.held_session.take() else {
                continue;
            };
            record.last = held.clone();
            acts.extend(self.queue_versions(&key, group, held, Vec::new(), None));
        }
        acts
    }

    /// Notes whether an item is finished, and may be forgotten, or open again.
    fn keep_track(&mut self, key: String, open: bool) {
        if open {
            // Open again: it is not finished, and is not forgotten while it is open.
            if let Some(at) = self.saved.finished.position(|k| *k == key) {
                self.saved.finished.remove(&at);
            }
        } else {
            self.finished(key);
        }
    }

    /// Notes, from a message or a request heard in `place`, whether it is the owner's two-person
    /// chat with the agent: a direct chat, of two accounts, that the owner writes in (D-136).
    fn note_place(&mut self, place: &Where, author: &PubKey) {
        self.progress_mut(&place.group).direct = Some(place.direct);
        let owners = place.direct && *author == self.rights.owner;
        self.set_owners(&place.group, owners);
    }

    /// Notes who is in `group` now, as MDK says: `two`, its two accounts when MDK marks it a
    /// two-person chat, or `None`. It is the owner's two-person chat with the agent only when
    /// they are the agent and the owner (D-136). The program calls this before it takes each
    /// send for the group with [`Conversation::next_send`], each try again included, and so
    /// after a restart too: a chat that is not sent the agent's full activity now has what is
    /// queued of it held back, and every item sent without its native message.
    pub fn members_now(&mut self, group: &GroupKey, two: Option<&[PubKey]>) {
        self.progress_mut(group).direct = Some(two.is_some());
        let owners = activity::owners_chat(&self.agent, &self.rights.owner, two);
        self.set_owners(group, owners);
    }

    fn set_owners(&mut self, group: &GroupKey, owners: bool) {
        self.progress_mut(group).owners = Some(owners);
        if !owners {
            // The welcome and liveness status go only to the owner's two-person chat, whatever
            // the settings send the agent's full activity to (D-192, D-197). One MDK was handed
            // is asked after ([`Conversation::handed_otherwise`]).
            let dropped = self.queued_where(|q| {
                q.group == *group
                    && q.tried_at.is_none()
                    && (welcome(q) || self.is_status_key(q.what.key()))
            });
            for at in dropped.into_iter().rev() {
                let q = self.saved.outbox.remove(&at).expect("found");
                self.rollback_status_version(&q);
            }
        }
        if !self.sent_everything(group) {
            self.hold_back(group);
        }
    }

    /// Whether `queued` is owner-chat-only (the welcome or the core's liveness status item), and
    /// its chat, as MDK last said, is not the owner's two-person chat (D-192, D-197).
    fn owner_only_misplaced(&self, queued: &Queued) -> bool {
        (welcome(queued) || self.is_status_key(queued.what.key()))
            && self.owners(&queued.group) != Some(true)
    }

    /// Whether `key` is one of the core's own liveness status items (D-197).
    fn is_status_key(&self, key: &str) -> bool {
        let item = self.saved.items.get(key);
        let chat = item.and_then(|item| self.saved.chats.by_id(&item.chat));
        chat.is_some_and(|chat| chat.status.as_deref() == Some(key))
    }

    /// Rolls back a status item's version when an unsent update is dropped before MDK takes it,
    /// keeping version numbers contiguous if the chat later becomes the owner's two-person chat
    /// again (S3).
    fn rollback_status_version(&mut self, queued: &Queued) {
        if let Sending::Item { key, item } = &queued.what
            && self.is_status_key(key)
            && let Some(record) = self.saved.items.get_mut(key)
            && record.version == item.version
        {
            record.version -= 1;
        }
    }

    /// Whether the group is sent the agent's full activity.
    fn sent_everything(&self, group: &GroupKey) -> bool {
        self.full_activity(group) == Some(true)
    }

    /// Whether the group is sent the agent's full activity, as far as the core knows: as the
    /// owner set its chat (D-206), or else, at `default`, the owner's two-person chat with it, as
    /// MDK last said, and the groups the settings list (D-136). `None` for a chat at `default`
    /// whose members the core has not read yet, which is decided when its send is taken.
    fn full_activity(&self, group: &GroupKey) -> Option<bool> {
        match self.activity_level(group) {
            Some(level) => Some(level == Level::Full),
            None if self.activity.includes(group) => Some(true),
            None => self.owners(group),
        }
    }

    /// The level the owner set `group`'s chat to, or `None` at `default` (D-206).
    fn activity_level(&self, group: &GroupKey) -> Option<Level> {
        self.saved.chats.named(group)?.activity
    }

    /// Whether a queued send is the agent's full activity, by the type of its item: one of the
    /// core's own, with no item kept for it, is not, nor is its liveness status, which keeps its
    /// own rule (D-199, D-206), and a harness's notice is not when it settles something (D-136).
    fn full_activity_only(&self, queued: &Queued) -> bool {
        let key = queued.what.key();
        let Some(record) = self
            .saved
            .items
            .get(key)
            .filter(|_| !self.is_status_key(key))
        else {
            return false;
        };
        let settles = match &queued.what {
            Sending::Item { item, .. } => !item.settles.is_empty(),
            Sending::Words { settles, .. } => !settles.is_empty(),
        };
        !activity::for_every_chat(&record.last, settles)
    }

    /// Takes out of what is queued for `group`, which is not sent the agent's full activity, each
    /// send of that activity that MDK was never handed, and settles what it would have settled by
    /// the next version of its turn, or else of the chat's session (D-028, D-136). One MDK was
    /// handed (`tried_at`) may have gone with its answer lost, or MDK may keep it to post: it
    /// stays, and the program learns what became of it by asking MDK, holding it back only if MDK
    /// never took it ([`Conversation::handed_otherwise`], [`Conversation::not_kept`]). Held back
    /// as if it had never gone, it would settle its requests twice, and an item whose first event
    /// it was would start again (ActivityHoldBack.tla, H1 and H2). An item of it the chat was already sent stays as
    /// it was last sent.
    fn hold_back(&mut self, group: &GroupKey) {
        let held = self.queued_where(|q| {
            q.group == *group && q.tried_at.is_none() && self.full_activity_only(q)
        });
        for at in held {
            let queued = self.saved.outbox.remove(&at).expect("found");
            self.settle_held(group, queued);
        }
    }

    /// The queued send named `token`, to be changed.
    fn queued_mut(&mut self, token: &str) -> Option<&mut Queued> {
        self.saved.outbox.each_mut(|q| q.token == token).next()
    }

    /// Where each queued send is that is as `which` asks, oldest first.
    fn queued_where(&self, which: impl Fn(&Queued) -> bool) -> Vec<i64> {
        let queued = (self.saved.outbox.iter()).filter(|(_, q)| which(q));
        queued.map(|(at, _)| *at).collect()
    }

    /// Whether the send named `token` was handed to MDK otherwise than its chat is sent now, as
    /// read last ([`Conversation::members_now`]): the agent's full activity, which the chat is no
    /// longer sent, or an item with its native message or without, as the chat was sent then
    /// (D-136). MDK binds the token to what it was handed, and posts what it keeps to whoever is
    /// in the chat then. The program never hands such a send to MDK again: it asks MDK what became
    /// of it, takes the event MDK names ([`Conversation::event_of`]), waits while MDK keeps it
    /// queued, and tells the chat of one MDK no longer knows that it may not have been delivered
    /// (D-109); if MDK never took it, see [`Conversation::not_kept`].
    pub fn handed_otherwise(&self, token: &str) -> bool {
        (self.saved.outbox.values())
            .find(|q| q.token == token)
            .is_some_and(|q| {
                let everything = self.sent_everything(&q.group);
                // An older core noted no form: it may have been handed either way (#181).
                let unknown = q.bare.is_none();
                q.tried_at.is_some()
                    && ((!everything && self.full_activity_only(q))
                        || self.owner_only_misplaced(q)
                        || (Self::native(q) && (unknown || self.bare(q) == everything)))
            })
    }

    /// MDK does not have the send named `token`, which [`Conversation::handed_otherwise`] says
    /// was handed to it otherwise than its chat is sent now. The agent's full activity is held
    /// back now, as [`Conversation::members_now`] holds back the rest; anything else goes as the
    /// chat is sent now, which MDK has nothing under the token to hold it to.
    pub fn not_kept(&mut self, token: &str) {
        let Some(at) = self.saved.outbox.position(|q| q.token == token) else {
            return;
        };
        let group = self.saved.outbox[&at].group.clone();
        // Owner-chat-only sends (welcome, liveness status) are dropped if the chat grew (D-192,
        // D-197).
        if self.owner_only_misplaced(&self.saved.outbox[&at]) {
            let dropped = self.saved.outbox.remove(&at).expect("found");
            self.rollback_status_version(&dropped);
            return;
        }
        let everything = self.sent_everything(&group);
        if everything || !self.full_activity_only(&self.saved.outbox[&at]) {
            self.saved.outbox.get_mut(&at).expect("found").bare = Some(!everything);
            return;
        }
        let queued = self.saved.outbox.remove(&at).expect("found");
        self.settle_held(&group, queued);
    }

    /// What a send held back from `group` settled, settled by the next version of its turn, or
    /// else of the chat's session, or else by a notice of the core's own.
    fn settle_held(&mut self, group: &GroupKey, queued: Queued) {
        let key = queued.what.key().to_string();
        let settles = match queued.what {
            Sending::Item { item, .. } => item.settles,
            Sending::Words { settles, .. } => settles,
        };
        let Some(record) = self.saved.items.get(&key) else {
            return;
        };
        if settles.is_empty() {
            return;
        }
        let (chat, turn) = (record.chat.clone(), record.last.header().turn.clone());
        match self.carrier_of(&chat, turn.as_ref()) {
            Some(by) => {
                let last = self.saved.items[&by].last.clone();
                self.queue_versions(&by, group, last, settles, None);
            }
            None => self.settle_unshown(group, &chat, settles),
        }
    }

    /// Settles requests that an item the chat is not sent settled, when the chat has neither its
    /// turn nor its session to carry them: by a notice of the core's own.
    fn settle_unshown(&mut self, group: &GroupKey, chat: &str, settles: Vec<EventKey>) {
        let chat = Chat {
            id: ChatId(chat.into()),
            group: true,
            name: None,
            folder: None,
        };
        for settles in settles.chunks(SETTLES_MAX) {
            let made = self.notice(group, &chat, "not_shown", NOT_SHOWN.into());
            let header = Header {
                title: NOT_SHOWN_TITLE.into(),
                ..made.header().clone()
            };
            let body = Body::Notice(Notice {
                kind: NoticeKind::Warning,
                duration_ms: None,
                reason: Some("not_shown".into()),
                liveness: None,
            });
            let event = AgentEvent::new(header, body, None).expect("a notice repeats no secret");
            self.send_notice(group, event, None, settles.to_vec());
        }
    }

    /// The item of `chat` whose next version carries what an item the chat is not sent settles:
    /// its turn, or else the chat's session.
    fn carrier_of(&self, chat: &str, turn: Option<&TurnId>) -> Option<String> {
        (self.turn_item(chat, turn)).or_else(|| self.session_item(chat))
    }

    /// The item of `chat` that is the turn `turn`.
    fn turn_item(&self, chat: &str, turn: Option<&TurnId>) -> Option<String> {
        let turn = turn?;
        (self.saved.items.iter())
            .find(|(_, r)| {
                r.chat == chat
                    && matches!(r.last.body(), Body::Turn(_))
                    && r.last.header().turn.as_ref() == Some(turn)
            })
            .map(|(key, _)| key.clone())
    }

    /// Settles `requests` that an item the chat is not sent names (D-136): by the next version of
    /// the turn it belongs to, or else of the chat's session, the same as the last, so the person
    /// who asked sees them settled by what came of them. With neither in the chat, they are left
    /// to the net that settles every request (D-058, D-087).
    fn settle_for_hidden(
        &mut self,
        chat: &str,
        group: &GroupKey,
        turn: Option<&TurnId>,
        requests: &[String],
    ) -> Vec<Act> {
        if !(requests.iter()).any(|r| self.saved.pending.get(r).is_some_and(|p| p.group == *group))
        {
            return Vec::new();
        }
        let Some(key) = self.carrier_of(chat, turn) else {
            return Vec::new();
        };
        let settles = take_pending(&mut self.saved.pending, group, requests);
        let last = self.saved.items[&key].last.clone();
        self.queue_versions(&key, group, last, settles, None)
    }

    /// Where a file the agent asks to send goes (D-090): the chat's group, and the chat's running
    /// turn, which tags it as the agent's words are tagged. `None` for a chat the core does not know.
    pub fn file_place(&self, chat: &ChatId) -> Option<(GroupKey, Option<TurnId>)> {
        let group = self.group_of(&chat.0)?;
        Some((group, self.open_turn(&chat.0)))
    }

    /// A file the agent asked to send was not sent: the chat is told why, in a refused notice
    /// that names no path (D-071, D-077, D-090).
    pub fn file_refused(&mut self, chat: &ChatId, refusal: &Refusal) -> Vec<Act> {
        let Some(group) = self.group_of(&chat.0) else {
            return Vec::new();
        };
        let text = match &refusal.detail {
            Some(detail) => format!("The agent's file was not sent. {detail}"),
            None => format!("The agent's file was not sent. {}", plain(refusal.reason)),
        };
        let chat = Chat {
            id: chat.clone(),
            group: true,
            name: None,
            folder: None,
        };
        let notice = self.notice(&group, &chat, reason_word(refusal.reason), text);
        vec![self.send_notice(&group, notice, None, Vec::new())]
    }

    /// Settles `requests` that the agent's words named and could not carry: by the next version of
    /// the words' turn, the same as the last and carrying what it settles, queued after the words.
    /// `shown_by` is the send of the words that show the effect, when it is still queued: if MDK
    /// refuses it, the turn's version settles nothing, and the requests are settled as failed.
    /// When the core has no such turn, they are held for the words' next new message, or for the
    /// net when the driver stops.
    fn settle_by_turn(
        &mut self,
        words: &str,
        chat: &str,
        group: &GroupKey,
        turn: Option<&TurnId>,
        requests: Vec<String>,
        shown_by: Option<String>,
    ) -> Vec<Act> {
        let Some(key) = self.turn_item(chat, turn) else {
            if let Some(record) = self.saved.items.get_mut(words) {
                record.held.extend(requests);
            }
            return Vec::new();
        };
        let settles = take_pending(&mut self.saved.pending, group, &requests);
        if settles.is_empty() {
            return Vec::new();
        }
        let last = self.saved.items[&key].last.clone();
        self.queue_versions(&key, group, last, settles, shown_by)
    }

    /// Queues the next version of the item named `key`, with `event`, settling `settles`: as
    /// many versions, each the same, as it takes to carry them, at most [`SETTLES_MAX`] each, so
    /// every one fits (S7). `shown_by` is the send that shows their effect, if it is not this one.
    fn queue_versions(
        &mut self,
        key: &str,
        group: &GroupKey,
        event: AgentEvent,
        settles: Vec<EventKey>,
        shown_by: Option<String>,
    ) -> Vec<Act> {
        let mut chunks: Vec<Vec<EventKey>> =
            settles.chunks(SETTLES_MAX).map(<[_]>::to_vec).collect();
        if chunks.is_empty() {
            chunks.push(Vec::new());
        }
        let mut acts = Vec::new();
        for settles in chunks {
            let record = self
                .saved
                .items
                .get_mut(key)
                .expect("an item the core knows");
            record.version += 1;
            let what = Sending::Item {
                key: key.to_string(),
                item: Box::new(Item {
                    event: event.clone(),
                    version: record.version,
                    first: record.first.clone(),
                    started_by: record.started_by.clone(),
                    settles,
                    thread: None,
                }),
            };
            acts.push(self.queue(group, what, shown_by.clone()));
        }
        acts
    }

    /// MDK refused the send named `token`, and will refuse it again, or the core gave it up. When
    /// it was an edit of words whose message is gone (`gone`), the words go as a new message
    /// instead. Anything else is dropped, and the chat is told in a `failed` notice that settles,
    /// as failed, what it settled, and what a turn's version queued to settle for it would have
    /// (S1). When it was an item's closing version, with nothing later queued for the item and
    /// no earlier close of it in the chat, the item is closed in the chat all the same, by a
    /// version of the core's own (S2). When it was a notice that settled requests, or a `failed`
    /// notice that told of a dropped send, a `failed` notice takes its place, settling what it
    /// settled (L1, S3). What stands in for a dropped send is as small as the core can make it,
    /// leaving out the session and turn the driver chose when they are what is too large, so MDK
    /// has no size to refuse again, and is the last: when it is dropped too, as in a group that is
    /// gone, nothing takes its place, so nothing loops. Everything is queued for the same group.
    pub fn refused(&mut self, token: &str, gone: bool) {
        self.dropped(token, gone, NOT_DELIVERED);
    }

    /// MDK refused the send named `token`, an edit, because the first event it names is gone:
    /// the group's messages disappeared since it went, or it reached no one and was deleted. MDK
    /// did not take this edit. The agent's words go out as a new message, as when their message
    /// was removed ([`Conversation::refused`]). An item's version goes out as a new first event,
    /// under the same name, and every version after it edits that one: the item has no first event
    /// in the chat until it goes. Its version goes on rising. The caller saves this before the send
    /// is tried again.
    pub fn first_gone(&mut self, token: &str) {
        let Some(queued) = self.saved.outbox.values().find(|q| q.token == token) else {
            return;
        };
        if matches!(queued.what, Sending::Words { .. }) {
            self.dropped(token, true, NOT_DELIVERED);
            return;
        }
        let key = queued.what.key().to_string();
        if let Some(record) = self.saved.items.get_mut(&key) {
            record.first = None;
            record.first_token = None;
        }
        for queued in self.saved.outbox.each_mut(|q| q.what.key() == key) {
            if let Sending::Item { item, .. } = &mut queued.what {
                item.first = None;
            }
            // MDK did not take it: it is placed again.
            queued.placed = None;
        }
    }

    /// MDK refused the send named `token`, a subagent's words in its thread, because it no longer
    /// has the thread's `task` item to place them by: the group's messages disappeared since it
    /// went, and MDK did not take the words. They go in the main chat, as the agent's words, and
    /// stay there in every later version (D-142). The caller saves this before the send is tried
    /// again.
    pub fn thread_gone(&mut self, token: &str) {
        let Some(queued) = self.queued_mut(token) else {
            return;
        };
        // MDK did not take it: it is placed again, in the main chat.
        queued.placed = None;
        let key = queued.what.key().to_string();
        if let Some(record) = self.saved.items.get_mut(&key)
            && record.first.is_none()
        {
            record.main_chat = true;
        }
    }

    /// The send named `token` is given up without knowing whether it went out: MDK no longer
    /// knows its token, and trying it again could send it twice. It is dropped as a refused one
    /// is ([`Conversation::refused`]), and the chat's notice says it may not have been delivered.
    pub fn lost(&mut self, token: &str) {
        self.dropped(token, false, NOT_KNOWN);
    }

    fn dropped(&mut self, token: &str, gone: bool, text: &str) {
        let Some(at) = self.saved.outbox.position(|q| q.token == token) else {
            return;
        };
        let key = self.saved.outbox[&at].what.key().to_string();
        if gone && matches!(self.saved.outbox[&at].what, Sending::Words { .. }) {
            if let Some(record) = self.saved.items.get_mut(&key) {
                record.first = None;
                record.first_token = None;
            }
            let queued = self.saved.outbox.get_mut(&at).expect("found");
            if let Sending::Words { edit, .. } = &mut queued.what {
                *edit = None;
            }
            // MDK did not take it: it is placed again.
            queued.placed = None;
            return;
        }
        let queued = self.saved.outbox.remove(&at).expect("found");
        if !queued.last_resort {
            self.stand_in_for(token, queued, text);
        }
        self.forget_old();
    }

    /// What goes in place of a dropped send that was not itself a last resort.
    fn stand_in_for(&mut self, token: &str, queued: Queued, text: &str) {
        let key = queued.what.key().to_string();
        let notice = key.starts_with("notice/");
        let item = matches!(queued.what, Sending::Item { .. });
        let mut settles = match queued.what {
            Sending::Item { item, .. } => item.settles,
            Sending::Words { settles, .. } => settles,
        };
        // A turn's version that was to settle what these words showed shows nothing now.
        for later in (self.saved.outbox).each_mut(|q| q.shown_by.as_deref() == Some(token)) {
            if let Sending::Item { item, .. } = &mut later.what {
                settles.append(&mut item.settles);
            }
        }
        if item && !notice {
            self.close_undelivered(&key, &queued.group);
        }
        // A notice that settled nothing only told the chat something: it is not told again,
        // unless what it told of was a dropped send, which the chat is told of once more.
        if notice && settles.is_empty() && !queued.tells {
            return;
        }
        let chat = (self.saved.items.get(&key).map(|r| r.chat.clone()))
            .or_else(|| (self.saved.chats.named(&queued.group)).map(|chat| chat.id.clone()))
            .unwrap_or_default();
        let chat = Chat {
            id: ChatId(chat),
            group: true,
            name: None,
            folder: None,
        };
        let mut chunks: Vec<Vec<EventKey>> =
            settles.chunks(SETTLES_MAX).map(<[_]>::to_vec).collect();
        if chunks.is_empty() {
            chunks.push(Vec::new());
        }
        for settles in chunks {
            // Without the chat's session, which the driver chose and which may be what made the
            // dropped send too large: nothing the notice needs.
            let event = self.notice(&queued.group, &chat, "failed", text.into());
            let header = Header {
                session: None,
                ..event.header().clone()
            };
            let event = AgentEvent::new(header, event.body().clone(), None)
                .expect("a notice repeats no secret");
            let what = notice_item(event, None, settles);
            // In place of a notice, the last resort; in place of anything else, a notice like any.
            self.queue_as(&queued.group, what, None, notice);
            if let Some(queued) = self.saved.outbox.each_mut(|_| true).next_back() {
                queued.tells = true;
            }
        }
    }

    /// Closes in the chat the item named `key`, whose closing version was dropped: when the core
    /// holds it closed, the chat does not already show it closed, and nothing later of it is
    /// queued, its next version is queued, in its final state, as small as it can be: its ids,
    /// state and version, a `warning` notice in place of its body, with no native message and
    /// settling nothing. When its session or turn id, which the driver chose, would make even
    /// that too large, they are left out: the item's id, first event, version and state stay.
    fn close_undelivered(&mut self, key: &str, group: &GroupKey) {
        let Some(record) = self.saved.items.get(key) else {
            return;
        };
        if record.open()
            || record.closed_in_chat
            || (self.saved.outbox.values()).any(|q| q.what.key() == key)
        {
            return;
        }
        let header = Header {
            title: CLOSED_TITLE.into(),
            text: CLOSED_TEXT.into(),
            ..record.last.header().clone()
        };
        let body = Body::Notice(Notice {
            kind: NoticeKind::Warning,
            duration_ms: None,
            reason: Some("not_delivered".into()),
            liveness: None,
        });
        let event = AgentEvent::new(header.clone(), body.clone(), None)
            .expect("a notice repeats no secret");
        let mut item = Item {
            event,
            version: record.version + 1,
            // As it will go: naming the item's first event, filled in when it is sent.
            first: Some(
                record
                    .first
                    .clone()
                    .unwrap_or_else(|| EventKey("0".repeat(64))),
            ),
            started_by: record.started_by.clone(),
            settles: Vec::new(),
            thread: None,
        };
        if crate::carrier::item(&item).is_err() {
            let header = Header {
                session: None,
                turn: None,
                ..header
            };
            item.event = AgentEvent::new(header, body, None).expect("a notice repeats no secret");
        }
        item.first = record.first.clone();
        let record = self.saved.items.get_mut(key).expect("found");
        record.version = item.version;
        let what = Sending::Item {
            key: key.to_string(),
            item: Box::new(item),
        };
        self.queue_as(group, what, None, true);
    }

    /// The send named `token` is about to be handed to MDK, `now` (seconds since 1970), once the
    /// caller has saved this: what MDK takes is on disk first, with the token it is taken under,
    /// when it was first tried, and whether it went without its item's native message. Where it
    /// goes is chosen now, and kept for every try under its token (D-142); so is its form, since
    /// MDK binds a token to the request it was first given. A send MDK did not take and that is
    /// placed again under the same token, as a new first event or message, has its new place
    /// chosen now, and the time its token was first tried, and its form, stay. Whether anything
    /// changed by it.
    pub fn attempting(&mut self, token: &str, now: u64) -> bool {
        let Some(at) = self.saved.outbox.position(|q| q.token == token) else {
            return false;
        };
        let queued = &self.saved.outbox[&at];
        if queued.tried_at.is_some() && queued.placed.is_some() && queued.bare.is_some() {
            return false;
        }
        let thread = queued
            .placed
            .is_none()
            .then(|| self.thread_of(queued.what.key()));
        let bare = queued.bare.is_none().then(|| self.bare(queued));
        let queued = self.saved.outbox.get_mut(&at).expect("found");
        queued.attempted = true;
        queued.tried_at.get_or_insert(now);
        if let Some(thread) = thread {
            queued.placed = Some(Placed { thread });
        }
        if let Some(bare) = bare {
            queued.bare = Some(bare);
        }
        true
    }

    /// MDK took the send named `token` and dropped it before it went out: nothing of it went,
    /// and its next try is made under a new token. How many times that has happened to it, to be
    /// saved before it is tried again.
    pub fn rejected(&mut self, token: &str) -> u32 {
        match self.queued_mut(token) {
            Some(queued) => {
                queued.rejected += 1;
                queued.tried_at = None;
                queued.placed = None;
                queued.bare = None;
                queued.event = None;
                queued.rejected
            }
            None => 0,
        }
    }

    /// MDK took the send named `token` under its token now and said it will be `event`, before
    /// its engine took it. Whether that is new.
    pub fn took(&mut self, token: &str, event: EventKey) -> bool {
        let Some(queued) = self.queued_mut(token) else {
            return false;
        };
        let new = queued.event.as_ref() != Some(&event);
        queued.event = Some(event);
        new
    }

    /// The event MDK said the send named `token` will be, when it took it under its token now.
    pub fn event_of(&self, token: &str) -> Option<EventKey> {
        let queued = self.saved.outbox.values().find(|q| q.token == token)?;
        queued.event.clone()
    }

    /// Everything queued for `group`, oldest first, each with its token, as
    /// [`Conversation::next_send`] gives it.
    pub fn queued(&self, group: &GroupKey) -> Vec<(Token, Sending)> {
        (self.saved.outbox.values())
            .filter(|q| q.group == *group)
            .map(|q| self.as_sent(q))
            .collect()
    }

    /// How many sends are queued, in all groups.
    pub fn sends_queued(&self) -> usize {
        self.saved.outbox.len()
    }

    /// The next thing to send to `group`, and the token that names this send each time it is
    /// tried. An item's first event is filled in now, from the version before it that went out,
    /// so a later version always names it, and the agent's words become an edit once their first
    /// message has gone. `None` when nothing is queued for the group.
    pub fn next_send(&self, group: &GroupKey) -> Option<(Token, Sending)> {
        let queued = self.saved.outbox.values().find(|q| q.group == *group)?;
        Some(self.as_sent(queued))
    }

    /// The send of the item that `asked` may name, when the conversation knows no item by that
    /// event: the oldest of the chat's group, if MDK was handed it and no answer named its event. A
    /// group's sends go one after the other, so it can be no other.
    pub fn may_name(&self, asked: &HeardRequest) -> Option<Token> {
        let group = &asked.chat.group;
        let oldest = self.saved.outbox.values().find(|q| q.group == *group)?;
        let in_doubt = oldest.tried_at.is_some() && oldest.event.is_none();
        let known = self.item_by_first(group, asked.target.as_ref()?).is_some();
        (in_doubt && !known).then(|| self.as_sent(oldest).0)
    }

    fn as_sent(&self, queued: &Queued) -> (Token, Sending) {
        let mut what = queued.what.clone();
        let place = match &queued.placed {
            Some(placed) => placed.thread.clone(),
            None => self.thread_of(what.key()),
        };
        match &mut what {
            Sending::Item { item, .. } => item.thread = place,
            Sending::Words { thread, .. } => *thread = place,
        }
        let record = self.saved.items.get(what.key());
        let mut edits = None;
        if let Some(first) = record.and_then(|r| r.first.clone()) {
            // An edit names the token its first event went under. MDK keeps no edit of a thread
            // message under a token: a later version of a subagent's words in its thread is MDK's
            // plain edit, which names none (D-142).
            let comment =
                matches!(what, Sending::Words { .. }) && record.is_some_and(|r| r.thread.is_some());
            edits = record
                .filter(|_| !comment)
                .and_then(|r| r.first_token.clone());
            match &mut what {
                Sending::Item { item, .. } => item.first = Some(first),
                Sending::Words { edit, settles, .. } => {
                    *edit = Some(first);
                    // Never: words carry what they settle only when they are the first message.
                    settles.clear();
                }
            }
        }
        // A chat that is not sent the agent's full activity is sent an item's shown fields, not
        // its native message, which can hold what the chat is not sent (D-136). A send tried
        // again under its token goes as MDK was first handed it, which is what MDK keeps.
        if self.bare(queued)
            && let Sending::Item { item, .. } = &mut what
            && item.event.native().is_some()
        {
            item.event = carrier::rebuild(&item.event, item.event.body().clone());
        }
        let token = Token {
            send: queued.token.clone(),
            mdk: self.mdk_token(queued),
            edits,
            tried_at: queued.tried_at,
        };
        (token, what)
    }

    /// Whether the send `queued` goes without its item's native message: as it was first handed
    /// to MDK under its token, or else as its chat is sent now. One an older core handed to MDK,
    /// which noted no form, is taken as handed in full, as it was in the owner's chat, where the
    /// full activity went (#181).
    fn bare(&self, queued: &Queued) -> bool {
        (queued.bare)
            .unwrap_or_else(|| queued.tried_at.is_none() && !self.sent_everything(&queued.group))
    }

    /// Whether `queued` carries a native message that only a chat sent the full activity is sent.
    fn native(queued: &Queued) -> bool {
        matches!(&queued.what, Sending::Item { item, .. } if item.event.native().is_some())
    }

    /// The token MDK keeps the send `queued` under, for its try now: made from the state file's
    /// salt, the send's name and how many of its tries MDK dropped, so it is the same each time
    /// the send is tried until MDK drops a try, and never one MDK holds for another send. A
    /// digest, since a name holds the item id the driver chose, whatever its length, and MDK
    /// takes at most 128 bytes.
    fn mdk_token(&self, queued: &Queued) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for part in [self.saved.values.salt.as_bytes(), queued.token.as_bytes()] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part);
        }
        digest.update(queued.rejected.to_le_bytes());
        format!("marmot-agent-1-{}", hex::encode(digest.finalize()))
    }

    /// The groups something is queued for, in the order of their oldest send.
    pub fn queued_groups(&self) -> Vec<GroupKey> {
        let mut groups: Vec<GroupKey> = Vec::new();
        for queued in self.saved.outbox.values() {
            if !groups.contains(&queued.group) {
                groups.push(queued.group.clone());
            }
        }
        groups
    }

    /// The oldest send queued for the item named `key` went out, and `event` is its id. The first
    /// event of an item is what its later versions name.
    pub fn sent(&mut self, key: &str, event: EventKey) {
        let mut closed = None;
        let mut token = None;
        let mut placed = None;
        if let Some(at) = self.saved.outbox.position(|q| q.what.key() == key) {
            token = Some(self.mdk_token(&self.saved.outbox[&at]));
            let queued = self.saved.outbox.remove(&at).expect("found");
            placed = queued.placed.clone();
            if let Sending::Item { item, .. } = &queued.what {
                closed = Some(!matches!(
                    item.event.header().state,
                    State::Running | State::Waiting
                ));
            }
        }
        // Where it was placed when MDK was handed it, which is where it went.
        let thread = placed.map_or_else(|| self.thread_of(key), |p| p.thread);
        if let Some(record) = self.saved.items.get_mut(key) {
            if record.first.is_none() {
                record.first = Some(event);
                record.first_token = token;
                record.thread = thread;
            }
            if let Some(closed) = closed {
                record.closed_in_chat = closed;
            }
        }
        self.stop_told(key);
        self.forget_old();
    }

    /// Where the item named `key` goes in a subagent's thread (D-121): under the first event of its
    /// subagent's `task` item, in the tree that item is in or is the root of. Once its first event
    /// went out, where that went, which its later versions name again (D-133): an item never
    /// moves. `None` for an item of no subagent's, and for one whose subagent's `task` item has
    /// not gone out, as to a chat not sent the agent's full activity (D-136): it goes in the main
    /// chat, as any item does. A group's sends go out in order, and a driver makes a subagent's
    /// `task` item before its work, so that item has gone out by the time its work's does.
    fn thread_of(&self, key: &str) -> Option<Thread> {
        let record = self.saved.items.get(key)?;
        if record.first.is_some() {
            return record.thread.clone();
        }
        // MDK may have its first event already: that went where it was placed then (D-142).
        let queued = self.saved.outbox.values().find(|q| q.what.key() == key);
        if let Some(placed) = queued.and_then(|q| q.placed.as_ref()) {
            return placed.thread.clone();
        }
        if record.main_chat {
            return None;
        }
        let subagent = record.subagent.as_deref()?;
        // The `task` item, or what is kept of it once forgotten.
        let (group, first, thread) = match self.saved.items.get(subagent) {
            Some(task) => (Some(&task.group), &task.first, &task.thread),
            None => {
                let task = (self.saved.forgotten.values()).find(|f| f.key == subagent)?;
                (task.group.as_ref(), &task.first, &task.thread)
            }
        };
        if group != Some(&record.group) {
            return None;
        }
        let parent = first.clone()?;
        let root = (thread.as_ref()).map_or_else(|| parent.clone(), |t| t.root.clone());
        Some(Thread {
            root,
            parent: Some(parent),
            agent: self.agent.clone(),
        })
    }

    /// Queues something to send, and says so. `shown_by` names the send that shows the effect of
    /// what it settles, when that is another.
    fn queue(&mut self, group: &GroupKey, what: Sending, shown_by: Option<String>) -> Act {
        self.queue_as(group, what, shown_by, false)
    }

    /// Queues something to send, as [`Conversation::queue`], and as a last resort when
    /// `last_resort`: nothing stands in for it if it is dropped.
    fn queue_as(
        &mut self,
        group: &GroupKey,
        what: Sending,
        shown_by: Option<String>,
        last_resort: bool,
    ) -> Act {
        let token = match &what {
            Sending::Item { key, item } => format!("{key}@{}", item.version),
            Sending::Words { key, .. } => format!("{key}@{}", self.make_id("w")),
        };
        self.saved.outbox.push_back(Queued {
            group: group.clone(),
            token,
            what,
            shown_by,
            attempted: false,
            rejected: 0,
            tried_at: None,
            bare: None,
            last_resort,
            tells: false,
            placed: None,
            event: None,
        });
        Act::Send {
            group: group.clone(),
        }
    }

    // --------------------------------------------------------------------------------- helpers

    /// Whether `event` is delivered in `group` for the first time. Another chat can have an event
    /// of the same id: MDK makes the id from who sent it, when, and what it says.
    fn first_time(&mut self, group: &GroupKey, event: &EventKey) -> bool {
        let seen = &mut self.progress_mut(group).seen;
        if seen.contains(event) {
            return false;
        }
        seen.push_back(event.clone());
        seen.drain(..seen.len().saturating_sub(SEEN));
        true
    }

    fn make_id(&mut self, prefix: &str) -> String {
        self.saved.values.next += 1;
        format!("{prefix}-{}", self.saved.values.next)
    }

    /// An id for a chat or a person. A gateway keeps conversations, jobs and settings by these for
    /// longer than an agent or its state file lasts, and each state file counts from 1. So they
    /// also hold the start of its salt, and are never ones that another state file gave (D-233).
    fn make_lasting_id(&mut self, prefix: &str) -> String {
        let salt: String = self.saved.values.salt.chars().take(8).collect();
        self.make_id(&format!("{prefix}-{salt}"))
    }

    /// The driver's view of a chat, with the core's id for it (D-036).
    fn chat(&mut self, chat: &Where) -> Chat {
        let id = ChatId(self.chat_id(&chat.group));
        Chat {
            folder: self.chosen_folder(&id),
            id,
            group: !chat.direct,
            name: chat.name.clone(),
        }
    }

    /// The core's id for a group's chat (D-036).
    fn chat_id(&mut self, group: &GroupKey) -> String {
        match self.saved.chats.named(group) {
            Some(chat) => chat.id.clone(),
            None => {
                let id = self.make_lasting_id("c");
                self.saved.chats.name(group, id.clone());
                id
            }
        }
    }

    /// What belongs to `chat`, an id the core gave a chat, to be changed: a change to save.
    fn named_mut(&mut self, chat: &str) -> &mut Named {
        (self.saved.chats.by_id_mut(chat)).expect("an id the core gave")
    }

    /// The session of the chat the core calls `chat` now: the one to resume (D-065), or else one that
    /// shows and has had no turn yet (D-244).
    fn session(&self, chat: &str) -> Option<&SessionId> {
        let chats = &self.saved.chats;
        let unused = || chats.get(chats.group_of(chat)?)?.progress.unused.as_ref();
        chats.by_id(chat)?.session.as_ref().or_else(unused)
    }

    /// What the core has found out of `group`'s chat as it runs, and still has to do there.
    pub(crate) fn progress(&self, group: &GroupKey) -> Option<&Progress> {
        (self.saved.chats.get(group)).map(|chat| &chat.progress)
    }

    /// The same, to be changed: no change of what [`Self::saved`] keeps.
    pub(crate) fn progress_mut(&mut self, group: &GroupKey) -> &mut Progress {
        self.saved.chats.progress_mut(group)
    }

    /// How far `group` is read.
    pub(crate) fn marks(&self, group: &GroupKey) -> Marks {
        let chat = self.saved.chats.get(group);
        chat.map(|chat| chat.marks).unwrap_or_default()
    }

    /// The same, to be changed: a change to save.
    pub(crate) fn marks_mut(&mut self, group: &GroupKey) -> &mut Marks {
        &mut self.saved.chats.entry(group).marks
    }

    /// The same of every chat, with its group.
    pub(crate) fn each_progress(&self) -> impl Iterator<Item = (&GroupKey, &Progress)> {
        (self.saved.chats.iter()).map(|(group, chat)| (group, &chat.progress))
    }

    /// The same of every chat, with its group, to be changed.
    pub(crate) fn each_progress_mut(&mut self) -> impl Iterator<Item = (&GroupKey, &mut Progress)> {
        self.saved.chats.each_progress_mut()
    }

    /// Drops the entries of groups that nothing is known of any more: no change of what
    /// [`Self::saved`] keeps.
    pub(crate) fn drop_empty_chats(&mut self) {
        self.saved.chats.drop_empty();
    }

    /// The groups whose progress `is` as asked for, in order.
    pub(crate) fn groups_where(&self, is: impl Fn(&Progress) -> bool) -> Vec<GroupKey> {
        (self.each_progress())
            .filter(|(_, chat)| is(chat))
            .map(|(group, _)| group.clone())
            .collect()
    }

    /// Notes that the driver took a prompt or a new session for the chat the core calls `chat`
    /// (D-065).
    fn note_taken(&mut self, chat: &str) {
        if let Some(group) = self.group_of(chat) {
            self.progress_mut(&group).taken = true;
        }
    }

    /// Whether `group` is the owner's two-person chat with the agent, as MDK last said; `None` if
    /// the core has not read it yet (D-136).
    fn owners(&self, group: &GroupKey) -> Option<bool> {
        self.progress(group)?.owners
    }

    /// Whether `group` is a direct chat, as MDK last said; `None` if the core has not read it yet
    /// (D-204).
    fn direct(&self, group: &GroupKey) -> Option<bool> {
        self.progress(group)?.direct
    }

    /// The driver's view of a person, with the core's id for them (D-036).
    fn person(&mut self, key: &PubKey, name: String) -> Person {
        let id = match self.saved.people.get(key) {
            Some(id) => id.clone(),
            None => {
                let id = self.make_lasting_id("u");
                self.saved.people.insert(key.clone(), id.clone());
                id
            }
        };
        Person {
            id: PersonId(id),
            name,
        }
    }

    /// The core's id for a message that was not itself a prompt, such as one a prompt replies to.
    fn message_id_for(&mut self, event: &EventKey) -> MessageId {
        let id = self.make_id("m");
        self.messages.insert(id.clone(), event.clone());
        MessageId(id)
    }

    /// Whether the core's id for a person is the owner's.
    pub fn is_owner(&self, person: &PersonId) -> bool {
        self.saved.people.get(&self.rights.owner) == Some(&person.0)
    }

    /// The group behind the core's id for a chat.
    pub fn group_of(&self, chat: &str) -> Option<GroupKey> {
        self.saved.chats.group_of(chat).cloned()
    }

    fn chat_of_session(&self, session: Option<&SessionId>) -> Option<String> {
        let session = session?;
        (self.saved.chats.ids())
            .filter(|chat| chat.session.as_ref() == Some(session))
            .map(|chat| &chat.id)
            .min()
            .cloned()
    }

    /// The item whose first event is `first`: one that went out, or one whose send MDK took and
    /// said will be `first`, which the chat can show before the core learns that it went out.
    fn item_by_first(&self, group: &GroupKey, first: &EventKey) -> Option<String> {
        let taken = (self.saved.outbox.values())
            .find(|q| q.event.as_ref() == Some(first))
            .map(|q| q.what.key());
        #[cfg(feature = "sim-bugs")]
        let taken = taken.filter(|_| !self.bug_known_once_sent);
        (self.saved.items.iter())
            .filter(|(_, r)| r.group == *group)
            .find(|(key, r)| match &r.first {
                Some(sent) => sent == first,
                None => taken == Some(key.as_str()),
            })
            .map(|(key, _)| key.clone())
    }

    /// The chat's running turn, for an interrupt that names no item. Once the turn has ended, the
    /// turn of the newest work still running beside it, such as a subagent's task (D-117).
    fn open_turn(&self, chat: &str) -> Option<TurnId> {
        let newest = |task: bool| {
            (self.saved.items.values())
                .filter(|r| r.chat == chat && r.open())
                .filter(|r| match r.last.body() {
                    Body::Turn(_) => !task,
                    Body::Task(_) => task,
                    _ => false,
                })
                .filter(|r| r.last.header().turn.is_some())
                .max_by_key(|r| r.last.header().seq)
                .and_then(|r| r.last.header().turn.clone())
        };
        newest(false).or_else(|| newest(true))
    }

    /// The folder a move the driver took is starting `chat`'s new session in, before the session
    /// has shown: a session the driver starts for a prompt meanwhile starts there (D-101).
    fn moving_to(&self, chat: &str) -> Option<PathBuf> {
        (self.saved.pending.values())
            .filter(|p| p.chat == chat && p.moves && p.deadline.is_some())
            .find_map(|p| p.folder.clone())
    }

    /// A session item that shows a new session makes the folder it was started in the chat's, as
    /// it makes the session the chat's: both are saved together, and a new session the harness
    /// refuses changes neither (D-101). So does one that shows after the core settled it for want
    /// of an effect (D-087): the harness works there then, and the chat's files come from the
    /// folder it works in. Each is the chat's in the order the driver shows them, so a late move
    /// followed by a plain new session leaves the chat where the plain one runs. Any other item
    /// that names a late one ends the wait for it. While a message waits for the driver, the folder
    /// is saved first, and the session once a turn shows in it (D-244).
    fn moved(&mut self, chat: &str, emitted: &Emitted) {
        let session = matches!(emitted.event.body(), Body::Session(_));
        for request in &emitted.settles {
            let started_in = match self.saved.pending.get(&request.0) {
                Some(p) if p.chat == chat && p.new_session => Some(p.folder.clone()),
                Some(_) => None,
                None => match self.late.get(&request.0) {
                    Some(late) if late.chat == chat => {
                        self.late.remove(&request.0).map(|l| l.folder)
                    }
                    _ => None,
                },
            };
            let Some(folder) = started_in.filter(|_| session && self.folders.is_some()) else {
                continue;
            };
            if let Some(chat) = self.saved.chats.by_id_mut(chat) {
                chat.folder = folder;
            }
        }
    }

    /// Whether a `set` of `setting` moves the chat's folder: the core's own setting, for a driver
    /// that works in a folder a chat may move (D-101).
    fn moves_folder(&self, setting: &str) -> bool {
        setting == FOLDER && self.folders.is_some()
    }

    /// A session item, with the chat's folder among its settings, marked as needing the right to
    /// approve (D-101). A session keeps the folder it started in: once an item has shown it, its
    /// later versions show the same, even after the chat has moved.
    fn show_folder(&self, chat: &str, emitted: Emitted) -> Emitted {
        let Body::Session(session) = emitted.event.body() else {
            return emitted;
        };
        let Some(now) = self.chat_folder(&ChatId(chat.to_string())) else {
            return emitted;
        };
        let header = emitted.event.header();
        let key = format!("{chat}/{}", header.item.as_str());
        let kept = (self.saved.items.get(&key))
            .filter(|r| r.last.header().session == header.session)
            .and_then(|r| match r.last.body() {
                Body::Session(s) => (s.settings.iter())
                    .find(|x| x.id == FOLDER)
                    .and_then(|x| x.value.clone()),
                _ => None,
            });
        let mut session = session.clone();
        session.settings.retain(|s| s.id != FOLDER);
        let mut setting = folder_setting(&now);
        if kept.is_some() {
            setting.value = kept;
        }
        session.settings.push(setting);
        let event = AgentEvent::new(
            header.clone(),
            Body::Session(session),
            emitted.event.native().cloned(),
        )
        .expect("a session item repeats no secret");
        Emitted { event, ..emitted }
    }

    /// The right that `asked` needs in `chat`.
    fn right_for(&self, chat: &str, asked: &Asked) -> Right {
        match asked {
            Asked::Choice { .. } => Right::Approve,
            // A folder changes what the agent can touch (D-101).
            Asked::Set { setting, .. } if self.moves_folder(setting) => Right::Approve,
            Asked::Set { setting, .. } => self.right_to_set(chat, setting),
            _ => Right::Prompt,
        }
    }

    /// The right a setting needs, from the chat's session item (D-043).
    fn right_to_set(&self, chat: &str, setting: &str) -> Right {
        let approve = self.saved.items.values().any(|r| {
            r.chat == chat
                && matches!(r.last.body(), Body::Session(s)
                    if s.settings.iter().any(|x| x.id == setting && x.approve))
        });
        if approve {
            Right::Approve
        } else {
            Right::Prompt
        }
    }

    /// A session item, showing who of the chat's members may prompt and approve, and the owner's
    /// label and key when the owner set them (D-175, D-176). With the members not yet read, the
    /// rights the item last showed, if any.
    fn show_rights(&self, chat: &str, group: &GroupKey, emitted: Emitted) -> Emitted {
        let Body::Session(session) = emitted.event.body() else {
            return emitted;
        };
        let key = format!("{chat}/{}", emitted.event.header().item.as_str());
        let mut session = session.clone();
        self.fill(&mut session, group, self.saved.items.get(&key));
        let event = AgentEvent::new(
            emitted.event.header().clone(),
            Body::Session(session),
            emitted.event.native().cloned(),
        )
        .expect("a session item repeats no secret");
        Emitted { event, ..emitted }
    }

    /// Fills in what the core shows in a session item of `group`'s (D-175, D-176, D-196, D-200,
    /// D-204, D-206, D-207), keeping the rights `last`, its version before, showed while the chat's
    /// members are not known.
    fn fill(&self, session: &mut Session, group: &GroupKey, last: Option<&Record>) {
        let before = last.and_then(|r| match r.last.body() {
            Body::Session(s) => s.rights.clone(),
            _ => None,
        });
        let effective = self.effective_rights(group);
        session.rights = (self.progress(group).and_then(|p| p.members.as_ref()))
            .map(|members| effective.shown(members))
            .or(before);
        session
            .settings
            .retain(|s| CoreSetting::named(&s.id).is_none());
        // Only the core's own settings are the owner's alone, whatever a driver says (D-207).
        for setting in &mut session.settings {
            setting.owner_only = false;
        }
        if self.allow_chat_rights && !self.is_owners_direct(group) {
            let chat_rights = self.chat_rights_for(group);
            session
                .settings
                .push(chat_right_setting_item(Right::Prompt, chat_rights.prompt));
            session
                .settings
                .push(chat_right_setting_item(Right::Approve, chat_rights.approve));
        }
        if self.shows_answers(group) {
            session.settings.push(answers_setting_item(
                self.answers,
                self.chosen_answers(group),
            ));
        }
        // In every chat, the owner's two-person chat included (D-206).
        (session.settings).push(Level::setting(self.activity_level(group)));
        // For the whole agent: in the owner's two-person chat alone (D-203, D-210).
        if self.owners(group) == Some(true) {
            let chosen = self.update_check_chosen();
            (session.settings).push(updates::setting(chosen, self.update_check));
        }
        session.label = self.info.label.clone();
        session.owner = (self.info.show_owner).then(|| self.rights.owner.as_str().to_string());
        session.capabilities = Some(SessionCapabilities {
            interrupt: self.capabilities.interrupt,
            mid_turn: self.capabilities.mid_turn,
            files_in: self.capabilities.files_in,
        });
        // D-197: `context.size` is strictly positive when set; drop malformed zero-size context
        // from any connector so apps never divide by zero.
        session.context = session.context.filter(|c| c.size > 0);
    }

    /// Who is in `group` now, as MDK lists its members, the agent among them. The chat's session
    /// item shows who of them may prompt and approve (D-176): a chat with none yet, as one the
    /// agent has just joined, is sent the core's own now, naming no session (D-175); otherwise
    /// the chat's current one is edited when what it shows has changed, as when someone who
    /// holds a right joined or left, or the settings changed since it went out, and only then.
    pub fn chat_members(&mut self, group: &GroupKey, members: Vec<PubKey>) -> Vec<Act> {
        self.progress_mut(group).members = Some(members);
        let chat = self.chat_id(group);
        let Some(key) = self.current_session(&chat) else {
            return self.join(&chat);
        };
        // Kept, so a session of a state from before stays the chat's once it ends. Not written
        // again when it is there: a write is a change to save, and this runs for every chat.
        let noted = (self.saved.chats.named(group)).and_then(|chat| chat.current.as_ref());
        if noted != Some(&key) {
            self.named_mut(&chat).current = Some(key.clone());
        }
        let record = &self.saved.items[&key];
        let base = record.held_session.as_ref().unwrap_or(&record.last);
        let Body::Session(was) = base.body() else {
            return Vec::new();
        };
        let mut session = was.clone();
        if joined_item(record) {
            // The core's own: what it shows of the settings is the settings now, as a start
            // after the owner changed them has them (D-175).
            if let Some(version) = &self.info.version {
                session.harness_version.clone_from(version);
            }
            if let Some(folder) = self.chat_folder(&ChatId(chat.clone())) {
                session.settings.retain(|s| s.id != FOLDER);
                session.settings.push(folder_setting(&folder));
            }
        }
        self.fill(&mut session, group, None);
        if session == *was {
            return Vec::new();
        }
        let event = AgentEvent::new(
            base.header().clone(),
            Body::Session(session),
            base.native().cloned(),
        )
        .expect("a session item repeats no secret");
        let group = record.group.clone();
        let record = self.saved.items.get_mut(&key).expect("found");
        record.held_session = None;
        record.last = event.clone();
        self.queue_versions(&key, &group, event, Vec::new(), None)
    }

    /// A `set` of a setting the core owns (D-200, D-203, D-204, D-206): only the owner may change one,
    /// and a change edits the chat's session item at once, settling the request (D-028, D-046).
    fn set_core_setting(
        &mut self,
        heard: &HeardRequest,
        chat: &Chat,
        setting: CoreSetting,
        value: &str,
    ) -> Vec<Act> {
        // Never a person who only holds `approve`, and never another agent (D-175, D-203).
        // Checked before inspecting any target item (S6).
        if heard.author != self.rights.owner {
            let text = match setting {
                CoreSetting::Right(_) => {
                    "Only the owner can change who may prompt or approve in a chat."
                }
                CoreSetting::Answers => {
                    "Only the owner can change which messages the agent answers in a chat."
                }
                CoreSetting::Activity => {
                    "Only the owner can change how much of the agent's activity a chat is sent."
                }
                CoreSetting::UpdateCheck => "Only the owner can turn the update check on or off.",
            };
            let notice = self.notice(&heard.chat.group, chat, "not_allowed", text.into());
            return vec![self.send_notice(
                &heard.chat.group,
                notice,
                None,
                vec![heard.event.clone()],
            )];
        }
        let refusal = |reason, detail: &str| Refusal {
            reason,
            detail: Some(detail.into()),
            unanswered: false,
            ended: false,
        };
        if matches!(setting, CoreSetting::Right(_)) && !self.allow_chat_rights {
            return self.refuse_now(
                heard,
                chat,
                refusal(
                    Reason::NotAllowed,
                    "Changing chat rights from the chat is disabled in the agent's settings.",
                ),
            );
        }
        let target_key = heard
            .target
            .as_ref()
            .and_then(|t| self.item_by_first(&heard.chat.group, t));
        if heard.target.is_some() && target_key.is_none() {
            return self.refuse_now(heard, chat, Refusal::new(Reason::UnknownItem));
        }
        if let Some(key) = &target_key {
            let is_current = self.current_session(&chat.id.0).as_ref() == Some(key);
            if !self.saved.items[key].open() && !is_current {
                return self.refuse_now(heard, chat, Refusal::new(Reason::NothingToDo));
            }
        }
        let id = chat.id.0.clone();
        match setting {
            CoreSetting::Right(right) => {
                let Some(who) = ChatWho::parse_setting(value) else {
                    let invalid = refusal(Reason::Invalid, "Choose default, owner, or everyone.");
                    return self.refuse_now(heard, chat, invalid);
                };
                let rights = &mut self.named_mut(&id).rights;
                let mut entry = rights.unwrap_or_default();
                entry.set(right, who);
                *rights = (!entry.is_empty()).then_some(entry);
            }
            CoreSetting::Answers => {
                let Some(chosen) = Answers::parse_setting(value) else {
                    let invalid = refusal(
                        Reason::Invalid,
                        "Choose default, mentions, or every_message.",
                    );
                    return self.refuse_now(heard, chat, invalid);
                };
                self.named_mut(&id).answers = chosen;
            }
            CoreSetting::Activity => {
                let Some(level) = Level::parse_setting(value) else {
                    let invalid = refusal(Reason::Invalid, "Choose default, full, or limited.");
                    return self.refuse_now(heard, chat, invalid);
                };
                self.named_mut(&id).activity = level;
                // A chat no longer sent the full activity has what of it MDK was never handed
                // held back now, as when someone joins the owner's two-person chat; one MDK was
                // handed is asked after when next tried ([`Conversation::handed_otherwise`]). A
                // chat sent it from now is sent nothing held back (D-206).
                if !self.sent_everything(&heard.chat.group) {
                    self.hold_back(&heard.chat.group);
                }
            }
            CoreSetting::UpdateCheck => {
                // A setting for the whole agent, shown in the owner's two-person chat alone.
                if self.owners(&heard.chat.group) != Some(true) {
                    let elsewhere = refusal(
                        Reason::Invalid,
                        "The update check is set in the owner's own chat with the agent.",
                    );
                    return self.refuse_now(heard, chat, elsewhere);
                }
                let Some(chosen) = updates::parse_setting(value) else {
                    let invalid = refusal(Reason::Invalid, "Choose default, on, or off.");
                    return self.refuse_now(heard, chat, invalid);
                };
                self.saved.values.update_check = chosen;
            }
        }
        self.show_core_settings(&heard.chat.group, &id, heard.event.clone())
    }

    /// Edits the chat's current session item to show the settings the core owns as they are now,
    /// settling `request_event` (D-028, D-046).
    fn show_core_settings(
        &mut self,
        group: &GroupKey,
        chat: &str,
        request_event: EventKey,
    ) -> Vec<Act> {
        let Some(key) = self.current_session(chat) else {
            return self.join_settling(chat, vec![request_event]);
        };
        self.named_mut(chat).current = Some(key.clone());
        let record = &self.saved.items[&key];
        let base = record.held_session.as_ref().unwrap_or(&record.last);
        let Body::Session(was) = base.body() else {
            return self.join_settling(chat, vec![request_event]);
        };
        let mut session = was.clone();
        self.fill(&mut session, group, Some(record));
        let event = AgentEvent::new(
            base.header().clone(),
            Body::Session(session),
            base.native().cloned(),
        )
        .expect("a session item repeats no secret");
        let group = record.group.clone();
        let record = self.saved.items.get_mut(&key).expect("found");
        record.held_session = None;
        record.last = event.clone();
        self.queue_versions(&key, &group, event, vec![request_event], None)
    }

    /// The session item the core sends a chat it has none for: the harness and its version, the
    /// chat's folder and its rights, and no session (D-175). It is finished as it is sent, so
    /// nothing closes it when the driver stops; the first session's item takes its place.
    fn join(&mut self, chat: &str) -> Vec<Act> {
        self.join_settling(chat, Vec::new())
    }

    /// Like [`Self::join`], settling `settles` on the item's first version when non-empty.
    fn join_settling(&mut self, chat: &str, settles: Vec<EventKey>) -> Vec<Act> {
        let header = Header {
            harness: self.harness.clone(),
            session: None,
            turn: None,
            subagent: None,
            item: ItemId(self.make_id("core")),
            seq: 1,
            state: State::Done,
            title: JOINED_TITLE.into(),
            text: JOINED_TEXT.into(),
        };
        let body = Body::Session(Session {
            harness_version: self.info.version.clone().unwrap_or_default(),
            ..Session::default()
        });
        let event = AgentEvent::new(header, body, None).expect("a session item repeats no secret");
        let key = format!("{chat}/{}", event.header().item.as_str());
        self.named_mut(chat).current = Some(key.clone());
        let acts = self.emitted(Emitted {
            event,
            chat: Some(ChatId(chat.to_string())),
            prompts: Vec::new(),
            settles: Vec::new(),
        });
        if !settles.is_empty() {
            let mut queued = self.saved.outbox.each_mut(|q| q.what.key() == key);
            if let Some(queued) = queued.next_back()
                && let Sending::Item { item, .. } = &mut queued.what
            {
                item.settles = settles;
            }
        }
        acts
    }

    /// Queues `text`, the welcome, in `group`, which the program found to be the owner's
    /// two-person chat with the agent and said so ([`Conversation::members_now`]), after what is
    /// queued there, its session item among it (D-192): the agent's ordinary words, of no turn,
    /// as an older core would send them too (D-022, D-134). Nothing stands in for it if it is
    /// dropped, and it is dropped unsent if the chat is not the owner's two-person chat when it is
    /// tried.
    pub fn welcome(&mut self, group: &GroupKey, text: &str) -> Vec<Act> {
        let key = format!("{WELCOME}{}", self.make_id("core"));
        let what = Sending::Words {
            key,
            text: text.to_string(),
            turn: None,
            remark: false,
            edit: None,
            settles: Vec::new(),
            thread: None,
        };
        vec![self.queue_as(group, what, None, true)]
    }

    /// Whether the core checks for newer releases: as the owner chose in their two-person chat,
    /// or else as the settings file says (D-210).
    pub fn checks_updates(&self) -> bool {
        (self.update_check_chosen()).unwrap_or(self.update_check)
    }

    /// What the owner chose for the update check, if anything: one choice for the whole agent,
    /// which each of their two-person chats shows (D-210).
    pub fn update_check_chosen(&self) -> Option<bool> {
        self.saved.values.update_check
    }

    /// The release tags the update check looks at, by prefix: the core's, and the connector's
    /// when one runs (D-210).
    pub fn update_tracks(&self) -> Vec<&'static str> {
        updates::tracks(&self.programs)
    }

    /// When the core last asked for the releases, in whole Unix seconds; zero for never.
    pub fn checked_at(&self) -> u64 {
        self.saved.values.checked_at
    }

    /// Notes that the core asks for the releases now, at `at`, in whole Unix seconds.
    pub fn checking(&mut self, at: u64) {
        self.saved.values.checked_at = at;
    }

    /// Keeps `newest`, the newest stable release by tag prefix, which the status notice shows from
    /// its next version on.
    pub fn found_releases(&mut self, newest: BTreeMap<String, String>) {
        self.saved.values.newest = newest;
    }

    /// Forgets the releases the last check found, as the check is off (D-210). Asked on every
    /// tick: with none kept, the state stays as it is.
    pub fn forget_releases(&mut self) {
        if !self.saved.values.newest.is_empty() {
            self.saved.values.newest.clear();
        }
    }

    /// What has a newer stable release than the one running, while the update check is on.
    fn updates(&self) -> Vec<Update> {
        if !self.checks_updates() {
            return Vec::new();
        }
        updates::behind(&self.programs, &self.saved.values.newest)
    }

    /// Whether `group`'s status item shows other updates than there are now: one to edit (D-210).
    /// No item, none to edit: the first version shows them.
    pub fn status_out_of_date(&self, group: &GroupKey) -> bool {
        (self.saved.status(group)).is_some_and(|(_, shown)| shown.updates != self.updates())
    }

    /// Queues a liveness status update for `group`, which the caller has verified is the owner's
    /// two-person chat with the agent and noted via [`Conversation::members_now`] (D-197).
    ///
    /// The first update creates one `notice` item (`kind = "status"`, `state = "done"`) in that
    /// chat; every later update (restart, heartbeat, clean shutdown) edits that same item with a
    /// higher version. Nothing stands in for it if MDK refuses it (`last_resort = true`), and it
    /// is dropped unsent if the chat is no longer the owner's two-person chat when tried.
    ///
    /// When `coalesce` is true (periodic heartbeats), if an update for the same status item is
    /// already queued in the outbox, no duplicate heartbeat is appended.
    pub fn liveness(
        &mut self,
        group: &GroupKey,
        status: LivenessStatus,
        updated_at: u64,
        coalesce: bool,
    ) -> Vec<Act> {
        // Deliberate second layer behind the caller's check: liveness never leaves the owner's
        // two-person chat.
        if self.owners(group) != Some(true) {
            return Vec::new();
        }
        let chat = self.chat_id(group);
        let updates = match self.saved.status(group) {
            // Said also when no connector is left whose release could be looked up: what the chat
            // shows of that stays.
            Some((_, shown)) if status == LivenessStatus::Stopped => shown.updates.clone(),
            _ => self.updates(),
        };
        let (key, item_id) = match self.saved.status_key(group).cloned() {
            Some(key) => {
                if coalesce && self.saved.outbox.values().any(|q| q.what.key() == key) {
                    return Vec::new();
                }
                let item_id = self.saved.items[&key].last.header().item.clone();
                (key, item_id)
            }
            None => {
                let item_id = ItemId(self.make_id("core"));
                let key = format!("{chat}/{}", item_id.as_str());
                (key, item_id)
            }
        };
        let header = Header {
            harness: self.harness.clone(),
            session: None,
            turn: None,
            subagent: None,
            item: item_id,
            seq: 1,
            state: State::Done,
            title: STATUS_TITLE.into(),
            text: status_text(status, &updates),
        };
        let body = Body::Notice(Notice {
            kind: NoticeKind::Status,
            duration_ms: None,
            reason: None,
            liveness: Some(Liveness {
                status,
                updated_at,
                heartbeat_secs: HEARTBEAT_SECS,
                updates,
            }),
        });
        let event = AgentEvent::new(header, body, None).expect("a status notice repeats no secret");
        // Counted, so a connector's own events of no session are numbered after it (D-059).
        (self.saved.numbers).get_or_insert_with(String::new(), || 1);
        let record = (self.saved.items).get_or_insert_with(key.clone(), || Record {
            group: group.clone(),
            chat: chat.clone(),
            first: None,
            first_token: None,
            version: 0,
            last: event.clone(),
            words: None,
            started_by: None,
            held: Vec::new(),
            closed_in_chat: false,
            subagent: None,
            thread: None,
            main_chat: false,
            held_session: None,
        });
        record.last = event.clone();
        record.version += 1;
        let what = Sending::Item {
            key: key.clone(),
            item: Box::new(Item {
                event,
                version: record.version,
                first: record.first.clone(),
                started_by: None,
                settles: Vec::new(),
                thread: None,
            }),
        };
        self.named_mut(&chat).status = Some(key);
        vec![self.queue_as(group, what, None, true)]
    }

    /// The chat's session item now: the one the core noted, or, in a state from before it noted
    /// one, the item of the chat's session.
    fn current_session(&self, chat: &str) -> Option<String> {
        (self.saved.chats.by_id(chat))
            .and_then(|chat| chat.current.clone())
            .filter(|key| self.saved.items.contains_key(key))
            .or_else(|| self.session_item(chat))
    }

    /// The item of the chat's session, while it has one to resume.
    fn session_item(&self, chat: &str) -> Option<String> {
        let session = self.session(chat)?;
        (self.saved.items.iter())
            .find(|(_, r)| {
                r.chat == chat
                    && matches!(r.last.body(), Body::Session(_))
                    && r.last.header().session.as_ref() == Some(session)
            })
            .map(|(key, _)| key.clone())
    }

    /// A member of `group` sent a session item there: another agent, unless it is the owner, who
    /// is never one (D-175).
    pub fn agent_seen(&mut self, group: &GroupKey, member: &PubKey) {
        if *member != self.agent && *member != self.rights.owner {
            (self.saved.chats.entry(group).agents).insert(member.clone());
        }
    }

    /// Whether `person` is another agent in `group`: one that sent a session item there (D-175).
    fn is_agent(&self, group: &GroupKey, person: &PubKey) -> bool {
        (self.saved.chats.get(group)).is_some_and(|chat| chat.agents.contains(person))
    }

    /// Effective rights for `group`, applying any saved per-chat override when enabled (D-200).
    fn effective_rights(&self, group: &GroupKey) -> std::borrow::Cow<'_, Rights> {
        if !self.allow_chat_rights {
            return std::borrow::Cow::Borrowed(&self.rights);
        }
        match (self.saved.chats.named(group)).and_then(|chat| chat.rights.as_ref()) {
            Some(over) if !over.is_empty() => {
                std::borrow::Cow::Owned(self.rights.with_chat(Some(over)))
            }
            _ => std::borrow::Cow::Borrowed(&self.rights),
        }
    }

    /// Which messages the agent answers in `group`: the owner's choice for it, or else the
    /// settings file's (D-204).
    fn answers_in(&self, group: &GroupKey) -> Answers {
        self.chosen_answers(group).unwrap_or(self.answers)
    }

    /// The owner's choice of which messages the agent answers in `group`, if any (D-204).
    fn chosen_answers(&self, group: &GroupKey) -> Option<Answers> {
        self.saved.chats.named(group)?.answers
    }

    /// Whether `group`'s session item shows the `answers` setting: not in a chat MDK marks
    /// direct, where every message is the agent's anyway (D-075, D-204). A named group of two is
    /// a group.
    fn shows_answers(&self, group: &GroupKey) -> bool {
        self.direct(group) != Some(true)
    }

    /// Saved per-chat overrides for `group`, or empty defaults when none are set.
    fn chat_rights_for(&self, group: &GroupKey) -> ChatRights {
        (self.saved.chats.named(group))
            .and_then(|chat| chat.rights)
            .unwrap_or_default()
    }

    /// Whether `group` is known to be the owner's two-person direct chat with this agent.
    /// A named group of two (`direct == Some(false)`) is a group, not the owner's direct chat.
    fn is_owners_direct(&self, group: &GroupKey) -> bool {
        if self.direct(group) == Some(false) {
            return false;
        }
        if let Some(members) = self.progress(group).and_then(|p| p.members.as_ref()) {
            return activity::owners_chat(
                &self.agent,
                &self.rights.owner,
                Some(members.as_slice()),
            );
        }
        self.owners(group).unwrap_or(false)
    }

    /// Whether `person` holds `right` in `group`. Another agent holds one only when the owner
    /// listed it by key, whatever else the settings give (D-175).
    fn holds(&self, group: &GroupKey, person: &PubKey, right: Right) -> bool {
        let rights = self.effective_rights(group);
        if self.is_agent(group, person) {
            rights.lists(person, right)
        } else {
            rights.allows(person, right)
        }
    }

    /// A finished item is kept for a while, to recognise a late request that names it, without
    /// what nothing needs again ([`Record::slim`]).
    fn finished(&mut self, key: String) {
        if let Some(record) = self.saved.items.get_mut(&key) {
            record.slim();
        }
        if !self.saved.finished.values().any(|k| *k == key) {
            self.saved.finished.push_back(key);
        }
        self.forget_old();
    }

    /// Forgets the oldest finished items over [`KEPT`] that may be forgotten: when an item
    /// finishes, and when a send goes, since a version waiting to be sent keeps its item.
    fn forget_old(&mut self) {
        if self.saved.finished.len() <= KEPT {
            return;
        }
        let queued: HashSet<String> = (self.saved.outbox.values())
            .map(|q| q.what.key().to_string())
            .collect();
        while self.saved.finished.len() > KEPT {
            let at = (self.saved.finished).position(|k| self.may_forget(k, &queued));
            let Some(at) = at else {
                break;
            };
            let old = self.saved.finished.remove(&at).expect("found");
            if let Some(record) = self.saved.items.remove(&old) {
                self.saved.forgotten.push_back(Forgotten {
                    key: old,
                    first: record.first,
                    first_token: record.first_token,
                    version: record.version,
                    thread: record.thread,
                    group: Some(record.group),
                });
            }
            while self.saved.forgotten.len() > KEPT {
                self.saved.forgotten.pop_front();
            }
        }
    }

    /// Whether a finished item may be forgotten: not when it is open, nor when it is its chat's
    /// session, which a stop closes and the next prompt resumes (D-065, D-070), nor when it is
    /// the chat's session item now, which a change of rights edits (D-176), nor while a version
    /// of it waits to be sent (it is among `queued`).
    fn may_forget(&self, key: &str, queued: &HashSet<String>) -> bool {
        let Some(record) = self.saved.items.get(key) else {
            return true;
        };
        if record.open() || queued.contains(key) {
            return false;
        }
        let Some(chat) = self.saved.chats.by_id(&record.chat) else {
            return true;
        };
        let session = matches!(record.last.body(), Body::Session(_))
            && record.last.header().session.is_some()
            && chat.session == record.last.header().session;
        let current = chat.current.as_deref() == Some(key);
        let status = chat.status.as_deref() == Some(key);
        !session && !current && !status
    }

    /// Closes every open item as interrupted.
    fn close_open(&mut self) -> Vec<Act> {
        let open: Vec<String> = self
            .saved
            .items
            .iter()
            .filter(|(_, r)| r.open())
            .map(|(k, _)| k.clone())
            .collect();
        // Fold any held mid-turn session edit into `record.last` before closing open items so
        // closing a turn does not flush a redundant running edit right before cancellation.
        for key in &open {
            if let Some(record) = self.saved.items.get_mut(key)
                && let Some(held) = record.held_session.take()
            {
                record.last = held;
            }
        }
        let mut acts = Vec::new();
        for key in open {
            let record = &self.saved.items[&key];
            let mut header = record.last.header().clone();
            header.state = State::Cancelled;
            let closed = AgentEvent::new(header, record.last.body().clone(), None)
                .expect("an event with no native message repeats no secret");
            let chat = ChatId(record.chat.clone());
            acts.extend(self.emitted(Emitted {
                event: closed,
                chat: Some(chat),
                prompts: Vec::new(),
                settles: Vec::new(),
            }));
        }
        acts
    }

    fn refuse(&mut self, request: &str, refusal: Refusal) -> Vec<Act> {
        self.settle_pending(request, reason_word(refusal.reason), not_acted_on(&refusal))
    }

    /// Settles a pending request with a `refused` notice giving `reason` and `text`.
    fn settle_pending(&mut self, request: &str, reason: &str, text: String) -> Vec<Act> {
        let Some(pending) = self.saved.pending.remove(request) else {
            return Vec::new();
        };
        let chat = Chat {
            id: ChatId(pending.chat),
            group: true,
            name: None,
            folder: None,
        };
        let notice = self.notice(&pending.group, &chat, reason, text);
        vec![self.send_notice(&pending.group, notice, None, vec![pending.event])]
    }

    /// Settles a request from someone without `right` with the `not_allowed` notice, which says
    /// nothing else (S6).
    fn not_allowed(&mut self, heard: &HeardRequest, chat: &Chat, right: Right) -> Vec<Act> {
        let notice = self.notice(&heard.chat.group, chat, "not_allowed", not_allowed(right));
        vec![self.send_notice(&heard.chat.group, notice, None, vec![heard.event.clone()])]
    }

    fn refuse_now(&mut self, heard: &HeardRequest, chat: &Chat, refusal: Refusal) -> Vec<Act> {
        let notice = self.notice(
            &heard.chat.group,
            chat,
            reason_word(refusal.reason),
            not_acted_on(&refusal),
        );
        vec![self.send_notice(&heard.chat.group, notice, None, vec![heard.event.clone()])]
    }

    /// A notice the core makes up: why something was not acted on.
    fn notice(&mut self, _group: &GroupKey, chat: &Chat, reason: &str, text: String) -> AgentEvent {
        // A place in the session from 1, as MDK takes it (D-059): with the last its chat showed,
        // so a client that orders a second's items by it shows the notice after them.
        let seq = (self.saved.items.values())
            .filter(|r| r.chat == chat.id.0)
            .map(|r| r.last.header().seq)
            .max()
            .unwrap_or(0)
            .max(1);
        let header = Header {
            harness: self.harness.clone(),
            session: self.session(&chat.id.0).cloned(),
            turn: None,
            subagent: None,
            item: ItemId(self.make_id("core")),
            seq,
            state: State::Done,
            title: "Not acted on".into(),
            text,
        };
        let body = Body::Notice(Notice {
            kind: NoticeKind::Refused,
            duration_ms: None,
            reason: Some(reason.into()),
            liveness: None,
        });
        AgentEvent::new(header, body, None).expect("a notice repeats no secret")
    }

    fn send_notice(
        &mut self,
        group: &GroupKey,
        event: AgentEvent,
        about: Option<EventKey>,
        settles: Vec<EventKey>,
    ) -> Act {
        let what = notice_item(event, about, settles);
        self.queue(group, what, None)
    }
}

/// The chat's folder setting, showing `folder`, which needs the right to approve (D-101).
fn folder_setting(folder: &std::path::Path) -> Setting {
    Setting {
        id: FOLDER.into(),
        label: LABEL.into(),
        value: Some(folder.display().to_string()),
        options: None,
        option_labels: std::collections::BTreeMap::new(),
        approve: true,
        owner_only: false,
    }
}

/// One of the core's per-chat rights settings (`prompt` or `approve`) on a session item (D-200).
fn chat_right_setting_item(right: Right, value: Option<ChatWho>) -> Setting {
    let (id, label) = match right {
        Right::Prompt => (CHAT_PROMPT, "Who may prompt"),
        Right::Approve => (CHAT_APPROVE, "Who may approve"),
    };
    Setting {
        id: id.into(),
        label: label.into(),
        value: Some(ChatWho::setting_value(value).into()),
        options: Some(vec![
            CHAT_DEFAULT.into(),
            CHAT_OWNER.into(),
            CHAT_EVERYONE.into(),
        ]),
        option_labels: std::collections::BTreeMap::new(),
        approve: true,
        owner_only: true,
    }
}

/// A setting the core owns on a chat's session item, which only the owner changes (D-203).
#[derive(Clone, Copy)]
enum CoreSetting {
    /// Who may prompt or who may approve in the chat (D-200).
    Right(Right),
    /// Which messages in a group the agent answers (D-204).
    Answers,
    /// How much of the agent's activity the chat is sent (D-206).
    Activity,
    /// Whether the core checks for newer releases, for the whole agent (D-210).
    UpdateCheck,
}

impl CoreSetting {
    /// The setting the core owns that `id` names, if any.
    fn named(id: &str) -> Option<Self> {
        if id == ANSWERS {
            return Some(Self::Answers);
        }
        if id == ACTIVITY {
            return Some(Self::Activity);
        }
        if id == UPDATE_CHECK {
            return Some(Self::UpdateCheck);
        }
        chat_right_setting(id).map(Self::Right)
    }
}

/// The core's `answers` setting on a group's session item, showing `chosen`, the owner's choice
/// for the chat, if any, and what `default` falls back to, `standing` (D-201, D-204).
fn answers_setting_item(standing: Answers, chosen: Option<Answers>) -> Setting {
    Setting {
        id: ANSWERS.into(),
        label: "Answers in this group".into(),
        value: Some(Answers::setting_value(chosen).into()),
        options: Some(Answers::options()),
        option_labels: Answers::option_labels(standing),
        approve: true,
        owner_only: true,
    }
}

/// The status notice's text: running or stopped, and each newer release by its tag (D-199,
/// D-210), such as "Running · v0.2.0 available".
fn status_text(status: LivenessStatus, updates: &[Update]) -> String {
    let mut text = String::from(match status {
        LivenessStatus::Running => "Running",
        LivenessStatus::Stopped => "Stopped",
    });
    for update in updates {
        text.push_str(&format!(" · {} available", updates::tag(update)));
    }
    text
}

/// Whether `queued` is the welcome (D-192).
fn welcome(queued: &Queued) -> bool {
    queued.what.key().starts_with(WELCOME)
}

/// Whether `queued` can be dropped as if it had never been queued: MDK was never handed it, and it
/// settles no request.
fn unsent(queued: &Queued) -> bool {
    let settles = matches!(&queued.what, Sending::Item { item, .. } if !item.settles.is_empty());
    queued.tried_at.is_none() && !settles
}

/// Whether `record` is the session item the core sends a chat on joining, which names no session
/// (D-175).
fn joined_item(record: &Record) -> bool {
    matches!(record.last.body(), Body::Session(_)) && record.last.header().session.is_none()
}

/// Percentage-point step before a mid-turn `context`-only session edit goes out (D-198).
const CONTEXT_STEP_PERCENT: u128 = 5;

/// Whether `next` is a mid-turn `session` edit whose only change from `last_sent` is `context`
/// moving by less than [`CONTEXT_STEP_PERCENT`] percentage points (D-198).
fn should_hold_context_edit(last_sent: &AgentEvent, next: &AgentEvent) -> bool {
    let (Body::Session(was), Body::Session(now)) = (last_sent.body(), next.body()) else {
        return false;
    };
    let (h_was, h_now) = (last_sent.header(), next.header());
    if h_was.state != State::Running
        || h_now.state != State::Running
        || h_was.title != h_now.title
        || h_was.text != h_now.text
        || h_was.session != h_now.session
    {
        return false;
    }
    if was.context == now.context {
        return false;
    }
    let mut was_without = was.clone();
    let mut now_without = now.clone();
    was_without.context = None;
    now_without.context = None;
    if was_without != now_without {
        return false;
    }
    match (was.context, now.context) {
        (Some(a), Some(b)) if a.size == b.size && a.size > 0 => {
            let pct_a = u128::from(a.used) * 100 / u128::from(a.size);
            let pct_b = u128::from(b.used) * 100 / u128::from(b.size);
            pct_b.abs_diff(pct_a) < CONTEXT_STEP_PERCENT
        }
        (None, Some(b)) if b.size > 0 => {
            let pct_b = u128::from(b.used) * 100 / u128::from(b.size);
            pct_b < CONTEXT_STEP_PERCENT
        }
        _ => false,
    }
}

/// A notice of the core's own, to send: the first and only version of an item of its own.
fn notice_item(event: AgentEvent, about: Option<EventKey>, settles: Vec<EventKey>) -> Sending {
    Sending::Item {
        key: format!("notice/{}", event.header().item.as_str()),
        item: Box::new(Item {
            event,
            version: 1,
            first: None,
            started_by: about,
            settles,
            thread: None,
        }),
    }
}

/// Removes from `pending` each of `requests` that belongs to `group`, and gives their events: what
/// an event in that group settles. A request from another chat is left as it is (S1, S5).
fn take_pending(
    pending: &mut Rows<String, Pending>,
    group: &GroupKey,
    requests: &[String],
) -> Vec<EventKey> {
    let mut events = Vec::new();
    for request in requests {
        if pending.get(request).is_some_and(|p| p.group == *group)
            && let Some(taken) = pending.remove(request)
        {
            events.push(taken.event);
        }
    }
    events
}

/// The text of the agent's words: the plain rendering, which for a message is what it said.
/// None while it runs, or when it is only whitespace, which would be a chat message with nothing
/// to read.
fn message_text(header: &Header, _message: &marmot_agent_events::body::Message) -> String {
    if matches!(header.state, State::Running) || header.text.trim().is_empty() {
        return String::new();
    }
    header.text.clone()
}

fn reason_word(reason: Reason) -> &'static str {
    match reason {
        Reason::NotSupported => "not_supported",
        Reason::Busy => "busy",
        Reason::UnknownItem => "unknown_item",
        Reason::NotWaiting => "not_waiting",
        Reason::AlreadyAnswered => "already_answered",
        Reason::NothingToDo => "nothing_to_do",
        Reason::Invalid => "invalid",
        Reason::Failed => "failed",
        Reason::NotAllowed => "not_allowed",
    }
}

fn not_allowed(right: Right) -> String {
    match right {
        Right::Prompt => "Only people the owner chose can direct this agent.".into(),
        Right::Approve => "Only people the owner chose can approve what this agent does.".into(),
    }
}

fn excerpt_field(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    match clean.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &clean[..end]),
        None => clean,
    }
}

fn plain(reason: Reason) -> &'static str {
    match reason {
        Reason::NotSupported => "The agent cannot do that.",
        Reason::Busy => "The agent is busy. Try again in a moment.",
        Reason::UnknownItem => "The agent does not know that item.",
        Reason::NotWaiting => "That is no longer waiting for an answer.",
        Reason::AlreadyAnswered => "That was already answered.",
        Reason::NothingToDo => "There is nothing to act on.",
        Reason::Invalid => "That does not make sense to the agent.",
        Reason::Failed => "The agent tried and it failed.",
        Reason::NotAllowed => "The agent may not do that.",
    }
}

fn not_acted_on(refusal: &Refusal) -> String {
    match &refusal.detail {
        Some(detail) => format!("{} {detail}", plain(refusal.reason)),
        None => plain(refusal.reason).into(),
    }
}

fn not_delivered(refusal: &Refusal) -> String {
    if refusal.unanswered {
        // The harness may have it; it is still never sent again (D-037, D-129).
        return "Your message may not have been passed to the agent: the connection to it was lost \
                before it answered. It is not sent again."
            .into();
    }
    format!(
        "Your message was not passed to the agent. {}",
        not_acted_on(refusal)
    )
}
