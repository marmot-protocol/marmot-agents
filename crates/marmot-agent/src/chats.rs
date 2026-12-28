//! What the core knows of each chat, in one place: one map, with an entry for each group.
//!
//! The core calls a chat by an id of its own (D-036), which never changes. Its group does change
//! when MDK gives it a new ciphersuite: a new group then takes the place of the old one (`ReInit`).
//! Whatever is known of one chat alone therefore belongs in its [`ChatState`], and the move is one
//! step, [`Chats::rebind`]. Items, requests, sends and files under way are kept elsewhere and name
//! their group: `Saved::rebind` in [`crate::conversation`] and `Core::rebind_group` in
//! [`crate::run`] take them along.

use crate::activity::Level;
use crate::answers::Answers;
use crate::conversation::HeldReaction;
use crate::keys::{EventKey, GroupKey, PubKey};
use crate::rights::ChatRights;
use crate::rows::{Part, Rows};
use crate::run::Again;
use marmot_agent_driver::{MessageId, Prompt};
use marmot_agent_events::SessionId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

/// How many reactions a chat holds for its next prompt: the latest (D-237).
const REACTIONS_HELD: usize = 16;

/// What the core knows of a group's chat.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ChatState {
    /// What belongs to the core's id for the chat; `None` until the core first needs the id. Only
    /// [`Chats`] sets it, which keeps where each id is.
    #[serde(skip_serializing_if = "Option::is_none")]
    named: Option<Named>,
    /// The members of the group that have sent a session item there: other agents (D-175).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) agents: BTreeSet<PubKey>,
    /// How far the group is read.
    #[serde(skip_serializing_if = "Marks::none")]
    pub(crate) marks: Marks,
    /// What was reacted to the agent's messages and waits for the chat's next prompt, oldest first
    /// (D-237).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) reactions: Vec<HeldReaction>,
    /// What a running core has found out of the chat, and what it still has to do there.
    #[serde(skip)]
    pub(crate) progress: Progress,
}

/// How far a group is read.
#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Marks {
    /// The place in storage order of the last message read in the group: its read mark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) read: Option<i64>,
    /// For a group the core had no read mark for when it started, as on an imported account's
    /// first run or after a lost state file, the second the core had subscribed in then: what
    /// arrived in it by that second is its history, marked read and never handed on, in this run
    /// and every one after (L3, D-111). Saved before the core waits for anything, so it holds after
    /// a restart too, also one that comes before the group is read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) history: Option<u64>,
}

impl Marks {
    fn none(&self) -> bool {
        *self == Self::default()
    }
}

/// What belongs to the core's id for a chat, and goes with it to another group.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Named {
    /// The core's id for the chat (D-036).
    pub(crate) id: String,
    /// The chat's session, the one to resume (D-065).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session: Option<SessionId>,
    /// The folder the chat chose for its sessions, resolved (D-101). A chat that chose none works
    /// in the driver's own folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) folder: Option<PathBuf>,
    /// The chat's session item now: the last one that showed a session that has not ended, or else
    /// the core's own, sent when the agent joined (D-175).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) current: Option<String>,
    /// The owner's two-person chat's liveness status item key (D-197): kept across restarts so the
    /// core edits the same status item on start, heartbeat, and clean shutdown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<String>,
    /// The chat's overrides for who may prompt and approve (D-200).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rights: Option<ChatRights>,
    /// Which messages the owner chose for answers in the group (D-204).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) answers: Option<Answers>,
    /// How much of the agent's activity the owner set the chat to be sent; `None` at `default`
    /// (D-206).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) activity: Option<Level>,
}

/// What a running core has found out of a chat, and what it still has to do there. None of it is
/// kept: a core that starts finds it out again.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Progress {
    /// The last messages and requests handled in the chat, oldest first, so that one delivered
    /// twice acts once.
    pub(crate) seen: VecDeque<EventKey>,
    /// Who is in the group, as MDK last listed its members: what a session item there shows of the
    /// rights (D-176).
    pub(crate) members: Option<Vec<PubKey>>,
    /// Whether the group is the owner's two-person chat with the agent, as MDK last said: read
    /// before each send, and from each message heard. A group not yet read is sent only what every
    /// chat is sent (D-136).
    pub(crate) owners: Option<bool>,
    /// Whether the group is a direct chat, as MDK last said: no name and two accounts. A group not
    /// yet read is taken for a group (D-204).
    pub(crate) direct: Option<bool>,
    /// Whether the driver has taken a prompt or a new session for the chat since it started
    /// (D-065).
    pub(crate) taken: bool,
    /// The last message the driver took for the chat, and when, until the turn it started shows.
    pub(crate) starting: Option<(MessageId, Instant)>,
    /// A session that showed while a message of the chat waited for the driver, until a turn shows
    /// in it, which makes it the chat's to resume (D-244). The chat has none to resume meanwhile.
    pub(crate) unused: Option<SessionId>,
    /// For an owner's two-person chat this core is tracking liveness for, when its next heartbeat
    /// is due on the core's monotonic clock (D-197).
    pub(crate) next_heartbeat: Option<Instant>,
    /// Whether more is stored after the group's mark than one turn of the core's loop reads: it is
    /// read on from its mark in the next turn, so a long catch-up holds up nothing else.
    pub(crate) behind: bool,
    /// When MDK could not read the group for a moment: when to read it again from its mark.
    /// Nothing more of it is read until then, so what comes after the message that could not be
    /// read never goes ahead of it.
    pub(crate) unread: Option<Again>,
    /// The prompts that wait to be handed over, in the order their messages were stored. Nothing
    /// more is read in the group while one waits, so there are two only when both the old and the
    /// new group of a chat that moved had one ([`Chats::rebind`]).
    pub(crate) held: Vec<Held>,
    /// For a pending invitation whose last decision failed: when to try again, and how long it
    /// waited last.
    pub(crate) invite: Option<Again>,
    /// When the group's last send failed: when to try again, and how long it waited last.
    pub(crate) retry: Option<(Instant, Duration)>,
    /// Whether MDK has queued the group's next send, and has not taken it into its engine yet.
    pub(crate) queued: bool,
    /// How many sends the group made in this turn of the core's loop.
    pub(crate) drained: usize,
    /// When the core learned that the first event of the group's last session item went out: that of
    /// the next one goes out some time after it ([`crate::run::SESSIONS_APART`]).
    pub(crate) session_at: Option<Instant>,
}

/// A prompt that waits to be handed over: for its files (D-197), or for the driver, which has to
/// open the chat's session first or to end a turn there (D-244). The group's read mark stays before
/// its message until then, so a core that stops meanwhile leaves it to the next.
#[derive(Clone, PartialEq)]
pub(crate) struct Held {
    /// The place of its message in storage order.
    pub(crate) order: i64,
    /// Its message.
    pub(crate) event: EventKey,
    /// The prompt, with the files that are there. Who it is for is looked up again as it is handed
    /// over ([`crate::conversation::Conversation::prompt_now`]).
    pub(crate) prompt: Prompt,
    /// Whether its files are still to be downloaded.
    pub(crate) fetching: bool,
    /// What the chat is told of its files, if one could not be passed on.
    pub(crate) failure: Option<&'static str>,
}

/// The chats the core knows, by group: in order, so the core goes over them the same way every
/// time.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Chats {
    by_group: Rows<GroupKey, ChatState>,
    /// The group of each id in `by_group`, so that finding a chat by its id takes no walk over all
    /// of them.
    groups: HashMap<String, GroupKey>,
    /// What belongs to the ids that lost their group to another id, in a move ([`Chats::rebind`]):
    /// items can still name them.
    gave_way: Rows<String, Named>,
}

impl ChatState {
    /// Takes in what is known of the chat in `old`, the group that this one took the place of, and
    /// gives back what belongs to the id that lost its group by it, if one did.
    ///
    /// It takes `old` apart by name. So a new field of a chat does not compile until it is said
    /// here what a move does with it.
    fn join(&mut self, old: ChatState) -> Option<Named> {
        let ChatState {
            named,
            agents,
            marks: Marks { read, history },
            reactions,
            progress,
        } = old;
        let Progress {
            seen,
            members,
            owners,
            direct,
            taken,
            starting,
            unused,
            next_heartbeat,
            behind,
            unread,
            held,
            invite,
            retry,
            queued,
            drained,
            session_at,
        } = progress;
        self.agents.extend(agents);
        // MDK gives the old group's messages with the new one's, in one order: the later mark is
        // past all that was read of either. Of two times, the earlier holds.
        self.marks.read = self.marks.read.max(read);
        self.marks.history = self.marks.history.into_iter().chain(history).min();
        // What was reacted in the old group came first too.
        let later = std::mem::replace(&mut self.reactions, reactions);
        self.hold_reactions(later);
        let own = &mut self.progress;
        own.next_heartbeat = own.next_heartbeat.into_iter().chain(next_heartbeat).min();
        // What either group handled, the chat has. The old group's came first.
        own.seen = seen.into_iter().chain(own.seen.drain(..)).collect();
        own.queued |= queued;
        // The driver may know what waits by an id that loses its group here: it is asked again.
        own.held.extend(held);
        own.held.sort_by_key(|held| held.order);
        own.behind |= behind || !own.held.is_empty();
        // What the new group has of its own stays.
        own.members = own.members.take().or(members);
        own.owners = own.owners.or(owners);
        own.direct = own.direct.or(direct);
        own.unread = own.unread.or(unread);
        own.invite = own.invite.or(invite);
        own.retry = own.retry.or(retry);
        if own.drained == 0 {
            own.drained = drained;
        }
        // Of two times that something waits for, the later holds.
        own.session_at = own.session_at.max(session_at);
        // The chat keeps the id it had, and so its session, folder and settings, unless the new
        // group has a session of its own already.
        let has_session =
            own.unused.is_some() || (self.named.as_ref()).is_some_and(|n| n.session.is_some());
        if named.is_none() || has_session {
            return named;
        }
        (own.taken, own.starting, own.unused) = (taken, starting, unused);
        std::mem::replace(&mut self.named, named)
    }

    /// Holds `reactions` for the chat's next prompt, after those it holds: of all of them the latest
    /// [`REACTIONS_HELD`].
    pub(crate) fn hold_reactions(&mut self, reactions: impl IntoIterator<Item = HeldReaction>) {
        self.reactions.extend(reactions);
        let over = self.reactions.len().saturating_sub(REACTIONS_HELD);
        self.reactions.drain(..over);
    }

    /// The chat's session is `session` now: to resume, or else, as an `unused` one, only once a turn
    /// shows in it (D-244).
    pub(crate) fn set_session(&mut self, session: Option<SessionId>, unused: bool) {
        let (resume, unused) = if unused {
            (None, session)
        } else {
            (session, None)
        };
        self.named.as_mut().expect("an id the core gave").session = resume;
        self.progress.unused = unused;
    }
}

impl Chats {
    /// What is known of `group`'s chat.
    pub(crate) fn get(&self, group: &GroupKey) -> Option<&ChatState> {
        self.by_group.get(group)
    }

    /// The same, to be changed: a new entry for a group nothing is known of.
    pub(crate) fn entry(&mut self, group: &GroupKey) -> &mut ChatState {
        (self.by_group).get_or_insert_with(group.clone(), ChatState::default)
    }

    /// What a running core has found out of `group`'s chat, to be changed: nothing to save.
    pub(crate) fn progress_mut(&mut self, group: &GroupKey) -> &mut Progress {
        let entries = self.by_group.unnoted();
        &mut entries.entry(group.clone()).or_default().progress
    }

    /// The same of every chat, with its group.
    pub(crate) fn each_progress_mut(&mut self) -> impl Iterator<Item = (&GroupKey, &mut Progress)> {
        let entries = self.by_group.unnoted().iter_mut();
        entries.map(|(group, chat)| (group, &mut chat.progress))
    }

    /// The groups something is known of, in order: not each that has an entry, as [`Self::entry`]
    /// makes one for any group.
    pub(crate) fn known(&self) -> impl Iterator<Item = &GroupKey> {
        (self.by_group.iter())
            .filter(|(_, chat)| **chat != ChatState::default())
            .map(|(group, _)| group)
    }

    /// Every chat, with its group.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&GroupKey, &ChatState)> {
        self.by_group.iter()
    }

    /// What belongs to the id of `group`'s chat, once it has one.
    pub(crate) fn named(&self, group: &GroupKey) -> Option<&Named> {
        self.get(group)?.named.as_ref()
    }

    /// Gives `group`'s chat its id, a new one.
    pub(crate) fn name(&mut self, group: &GroupKey, id: String) {
        self.groups.insert(id.clone(), group.clone());
        self.entry(group).named = Some(Named {
            id,
            ..Named::default()
        });
    }

    /// The group whose chat the core calls `id`.
    pub(crate) fn group_of(&self, id: &str) -> Option<&GroupKey> {
        self.groups.get(id)
    }

    /// What belongs to each id the core gave a chat, those that lost their group included.
    pub(crate) fn ids(&self) -> impl Iterator<Item = &Named> {
        (self.by_group.values())
            .filter_map(|chat| chat.named.as_ref())
            .chain(self.gave_way.values())
    }

    /// What belongs to `id`, an id the core gave a chat.
    pub(crate) fn by_id(&self, id: &str) -> Option<&Named> {
        match self.groups.get(id) {
            Some(group) => self.named(group),
            None => self.gave_way.get(id),
        }
    }

    /// The same, to be changed.
    pub(crate) fn by_id_mut(&mut self, id: &str) -> Option<&mut Named> {
        match self.groups.get(id) {
            Some(group) => self.by_group.get_mut(group)?.named.as_mut(),
            None => self.gave_way.get_mut(id),
        }
    }

    /// Moves the chat in `old` to `new`, the group that took its place (`ReInit`). Whether anything
    /// was known of `old`.
    pub(crate) fn rebind(&mut self, old: &GroupKey, new: &GroupKey) -> bool {
        let Some(chat) = (self.by_group.remove(old)).filter(|c| *c != ChatState::default()) else {
            return false;
        };
        if let Some(gave_way) = self.entry(new).join(chat) {
            self.groups.remove(&gave_way.id);
            self.gave_way.insert(gave_way.id.clone(), gave_way);
        }
        if let Some(id) = self.named(new).map(|n| n.id.clone()) {
            self.groups.insert(id, new.clone());
        }
        true
    }

    /// Drops the entries of groups that nothing is known of any more.
    pub(crate) fn drop_empty(&mut self) {
        self.by_group.retain(|chat| *chat != ChatState::default());
    }

    /// Forgets what an earlier core found out of the chats as it ran.
    pub(crate) fn start_again(&mut self) {
        for (_, progress) in self.each_progress_mut() {
            *progress = Progress::default();
        }
        self.drop_empty();
    }

    /// What is kept of the chats: a row for each group, and one for each id that lost its group.
    pub(crate) fn parts(&mut self) -> [&mut dyn Part; 2] {
        let Self {
            by_group,
            groups: _,
            gave_way,
        } = self;
        [by_group, gave_way]
    }

    /// Notes where each id is, once the rows are read.
    pub(crate) fn find_groups(&mut self) {
        let ids = (self.by_group.iter()).filter_map(|(group, chat)| {
            let named = chat.named.as_ref()?;
            Some((named.id.clone(), group.clone()))
        });
        self.groups = ids.collect();
    }
}

/// The chats as the state file of a core from before 0.3 has them: a map for each thing kept, by
/// group or by the core's chat id.
#[derive(Deserialize)]
pub(crate) struct InFile {
    chats: BTreeMap<GroupKey, String>,
    sessions: BTreeMap<String, SessionId>,
    #[serde(default)]
    folders: BTreeMap<String, PathBuf>,
    #[serde(default)]
    current: BTreeMap<String, String>,
    #[serde(default)]
    status: BTreeMap<String, String>,
    #[serde(default)]
    agents: BTreeMap<GroupKey, BTreeSet<PubKey>>,
    #[serde(default)]
    chat_rights: BTreeMap<String, ChatRights>,
    #[serde(default)]
    chat_answers: BTreeMap<String, Answers>,
    #[serde(default)]
    activity: BTreeMap<String, Level>,
}

impl From<InFile> for Chats {
    fn from(file: InFile) -> Self {
        let InFile {
            chats,
            sessions,
            folders,
            current,
            status,
            agents,
            chat_rights,
            chat_answers,
            activity,
        } = file;
        let mut ids: BTreeMap<String, Named> = BTreeMap::new();
        fn of(ids: &mut BTreeMap<String, Named>, id: String) -> &mut Named {
            let named = ids.entry(id.clone()).or_default();
            named.id = id;
            named
        }
        for (id, session) in sessions {
            of(&mut ids, id).session = Some(session);
        }
        for (id, folder) in folders {
            of(&mut ids, id).folder = Some(folder);
        }
        for (id, item) in current {
            of(&mut ids, id).current = Some(item);
        }
        for (id, item) in status {
            of(&mut ids, id).status = Some(item);
        }
        for (id, rights) in chat_rights {
            of(&mut ids, id).rights = Some(rights);
        }
        for (id, answers) in chat_answers {
            of(&mut ids, id).answers = Some(answers);
        }
        for (id, level) in activity {
            of(&mut ids, id).activity = Some(level);
        }
        let mut read = Self::default();
        for (group, id) in chats {
            of(&mut ids, id.clone());
            read.entry(&group).named = ids.remove(&id);
        }
        for (group, agents) in agents {
            read.entry(&group).agents = agents;
        }
        // The rest belongs to ids with no group.
        read.gave_way = ids.into();
        read.find_groups();
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rights::ChatWho;

    /// A prompt that waits, whose message was stored as number `n`.
    fn held(n: u8) -> Held {
        let person = marmot_agent_driver::Person {
            id: marmot_agent_driver::PersonId("u-1".into()),
            name: "Owner".into(),
        };
        Held {
            order: n.into(),
            event: EventKey(format!("event-{n}")),
            prompt: Prompt {
                message: MessageId(format!("m-{n}")),
                text: "hello".into(),
                chat: marmot_agent_driver::Chat {
                    id: marmot_agent_driver::ChatId(format!("c-{n}")),
                    group: false,
                    name: None,
                    folder: None,
                },
                sender: person,
                reply_to: None,
                reactions: Vec::new(),
                attachments: Vec::new(),
                session: None,
                owners_chat: false,
            },
            fetching: n == 1,
            failure: None,
        }
    }

    fn reaction(n: u8) -> HeldReaction {
        HeldReaction {
            event: EventKey(format!("reaction-{n}")),
            target: EventKey(format!("sent-{n}")),
        }
    }

    /// A chat of which everything is known, each thing with another value for another `n`. It names
    /// every field, so a new one is filled here too before the tests compile.
    fn full(n: u8, start: Instant) -> ChatState {
        let at = start + Duration::from_secs(n.into());
        let wait = Duration::from_millis(n.into());
        ChatState {
            named: Some(Named {
                id: format!("c-{n}"),
                session: Some(SessionId::from(format!("session-{n}").as_str())),
                folder: Some(format!("/work/{n}").into()),
                current: Some(format!("c-{n}/session")),
                status: Some(format!("c-{n}/status")),
                rights: Some(ChatRights {
                    prompt: Some(ChatWho::Everyone),
                    approve: Some(ChatWho::Owner),
                }),
                answers: Some(Answers::EveryMessage),
                activity: Some(Level::Limited),
            }),
            agents: [PubKey(format!("agent-{n}"))].into(),
            marks: Marks {
                read: Some(n.into()),
                history: Some(n.into()),
            },
            reactions: vec![reaction(n)],
            progress: Progress {
                seen: [EventKey(format!("event-{n}"))].into(),
                members: Some(vec![PubKey(format!("member-{n}"))]),
                owners: Some(n == 1),
                direct: Some(n == 1),
                taken: true,
                starting: Some((MessageId(format!("m-{n}")), at)),
                unused: Some(SessionId::from(format!("unused-{n}").as_str())),
                next_heartbeat: Some(at),
                behind: true,
                unread: Some(Again { at: Some(at), wait }),
                held: vec![held(n)],
                invite: Some(Again { at: None, wait }),
                retry: Some((at, wait)),
                queued: true,
                drained: n.into(),
                session_at: Some(at),
            },
        }
    }

    /// Moves `old` to a group of which `new` is known: what is known of that group then, and what
    /// belongs to the id that lost its group. Nothing is left under the old group, and each id is
    /// found where it is.
    fn moved(old: ChatState, new: ChatState) -> (ChatState, Vec<Named>) {
        let (from, to) = (GroupKey::from("old"), GroupKey::from("new"));
        let mut chats = Chats::default();
        for (group, chat) in [(&from, old), (&to, new)] {
            let id = chat.named.as_ref().map(|n| n.id.clone());
            chats.groups.extend(id.map(|id| (id, group.clone())));
            *chats.entry(group) = chat;
        }
        assert!(chats.rebind(&from, &to));
        assert!(!chats.rebind(&from, &to), "nothing is left to move");
        for named in chats.ids() {
            assert!(chats.by_id(&named.id) == Some(named));
        }
        let id = chats.named(&to).map(|n| n.id.clone());
        assert_eq!(
            chats.groups,
            id.map(|id| (id, to.clone())).into_iter().collect()
        );
        assert!(chats.by_group.keys().eq([&to]));
        let chat = chats.by_group.remove(&to).unwrap();
        (chat, chats.gave_way.values().cloned().collect())
    }

    // A chat that MDK moves to a new group (`ReInit`) is there as it was. Catches a field that the
    // move leaves behind, also one that is not saved, which the state file's tests do not see.
    #[test]
    fn all_that_is_known_of_a_chat_goes_to_its_new_group() {
        let start = Instant::now();
        let (chat, gave_way) = moved(full(1, start), ChatState::default());
        assert!(chat == full(1, start));
        assert!(gave_way.is_empty());
    }

    // The core can know the new group before it hears of the move. Then each thing known of both
    // follows its rule. Catches a rule turned round, which reads a message twice or never, or gives
    // the chat the session of another.
    #[test]
    fn what_is_known_of_the_new_group_already_is_joined_with_the_chat() {
        let start = Instant::now();
        for (old, new) in [(1, 2), (2, 1)] {
            let seen = [old, new].map(|n: u8| EventKey(format!("event-{n}")));
            let reactions = [old, new].map(reaction);
            let (old, mut new) = (full(old, start), full(new, start));
            (new.progress.taken, new.progress.behind) = (false, false);
            let mut both = new.clone();
            both.agents = ["agent-1", "agent-2"].map(PubKey::from).into();
            both.marks.read = Some(2);
            both.marks.history = Some(1);
            both.reactions = reactions.into();
            both.progress.seen = seen.into();
            both.progress.next_heartbeat = full(1, start).progress.next_heartbeat;
            both.progress.session_at = full(2, start).progress.session_at;
            both.progress.behind = true;
            both.progress.held = vec![held(1), held(2)];

            // A new group with a session of its own keeps its id, and what belongs to that: with one
            // to resume, or with one that shows and has had no turn yet.
            for to_resume in [true, false] {
                let (mut new, mut both) = (new.clone(), both.clone());
                for chat in [&mut new, &mut both] {
                    if to_resume {
                        chat.progress.unused = None;
                    } else {
                        chat.named.as_mut().unwrap().session = None;
                    }
                }
                let (chat, gave_way) = moved(old.clone(), new);
                assert!(chat == both, "{to_resume}");
                assert!(gave_way == [old.named.clone().unwrap()]);
            }

            // Without one the chat keeps its own id, and with it whether the driver has its session.
            new.named.as_mut().unwrap().session = None;
            new.progress.unused = None;
            both.named.clone_from(&old.named);
            both.progress.taken = true;
            both.progress.starting.clone_from(&old.progress.starting);
            both.progress.unused.clone_from(&old.progress.unused);
            let (chat, gave_way) = moved(old, new.clone());
            assert!(chat == both);
            assert!(gave_way == [new.named.unwrap()]);
        }
    }

    // Of a group the agent was only invited to, the core knows the mark and the invitation, and no
    // id. Catches a chat that loses its id, and so its session, to such a group.
    #[test]
    fn a_group_with_no_id_yet_is_joined_with_the_chat() {
        let start = Instant::now();
        let chat = full(1, start);
        let mut invited = ChatState::default();
        invited.marks.read = Some(0);
        invited.progress.invite = full(2, start).progress.invite;
        let mut both = chat.clone();
        both.progress.invite = invited.progress.invite;
        assert!(moved(chat.clone(), invited.clone()) == (both, vec![]));
        assert!(moved(invited, chat.clone()) == (chat, vec![]));
    }
}
