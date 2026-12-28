//! A Stop that the harness does not carry out (D-247).
//!
//! With some harnesses only a restart ends such a turn, which their driver says
//! ([`Driver::restart_ends_turns`](marmot_agent_driver::Driver::restart_ends_turns)). One harness can
//! run every chat, so a restart ends the turns of them all. Only the owner can ask for it, with a
//! second Stop, once the chat has been told what that does.
//!
//! Both go through the net for a control that has no effect (D-087). It gives the first Stop a while,
//! and then tells the chat. It gives the second none, and then has the harness given up. So whatever
//! the harness said by then is read first, as for any control (D-156). If the turn has ended after
//! all, no other chat loses its own. If only what the first Stop was for has ended, such as a
//! subagent, the second is a first one.
//!
//! None of this is saved, as a core that starts again leaves no turn open.

use super::{Act, Conversation, EFFECT_LIMIT_SECS, HeardRequest, notice_item, take_pending};
use crate::carrier::SETTLES_MAX;
use crate::keys::{EventKey, GroupKey};
use marmot_agent_driver::{Action, Chat, ChatId, Control};
use marmot_agent_events::body::{Body, Notice, NoticeKind};
use marmot_agent_events::{AgentEvent, Header, ItemId, TurnId};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::time::Instant;

/// How long a Stop may have no effect before the chat is told, where only a restart ends the turn.
/// In the recordings Codex took a tenth of a second at most to end a turn.
pub const STOP_LIMIT_SECS: u64 = 15;

/// What the chat is told then: the title and the text of a notice.
const NOT_STOPPED: (&str, &str) = (
    "Not stopped yet",
    "The agent has not stopped yet. A second Stop from its owner restarts it, which also ends what \
     it is doing in other chats.",
);

/// What each chat is told in which the restart ends something.
const RESTARTED: (&str, &str) = (
    "Restarted",
    "The agent did not stop when it was told to, so its owner restarted it. That ended what it was \
     doing here. It does not go on by itself. The next message to it continues the session.",
);

/// A Stop that the driver was handed, until its effect shows.
pub(super) struct Stop {
    chat: String,
    turn: TurnId,
    /// The one subagent that it stops, if it does not stop the whole turn (D-149).
    subagent: Option<ItemId>,
    /// If the owner sent it: when, at the earliest.
    sent_by_owner: Option<Instant>,
    /// The notice that told the chat that it had no effect, by its key.
    notice: Option<String>,
    /// When that notice went out.
    told: Option<Instant>,
}

impl Conversation {
    /// Whether the owner's second Stop restarts the harness (D-247), for a driver that says that
    /// only a restart ends a turn that its harness does not stop. Off by default.
    pub fn with_restarts(mut self, restarts: bool) -> Self {
        self.restarts = restarts;
        self
    }

    /// Notes the Stop that `act` hands to the driver for `heard` in `chat`, if it is one.
    pub(super) fn note_stop(&mut self, heard: &HeardRequest, chat: &str, act: &Act) {
        let Act::Control(Control {
            request,
            action: Action::Interrupt { turn, subagent },
            ..
        }) = act
        else {
            return;
        };
        if !self.restarts {
            return;
        }
        // Its age is in whole seconds, so it can be up to one second older.
        let age = Duration::from_secs(heard.age_secs + 1);
        let by_owner = heard.author == self.rights.owner;
        let stop = Stop {
            chat: chat.into(),
            turn: turn.clone(),
            subagent: subagent.clone(),
            sent_by_owner: by_owner.then(|| Instant::now().checked_sub(age)).flatten(),
            notice: None,
            told: None,
        };
        self.stops.insert(request.0.clone(), stop);
    }

    /// Whether `request` is the owner's second Stop: sent after the chat was told of a first one that
    /// still has no effect, and for at least as much, the whole turn or the same subagent. One that
    /// was sent before the chat was told and comes late, as the second of a double tap can, is not.
    fn is_second(&self, request: &str) -> bool {
        let Some(second) = self.stops.get(request) else {
            return false;
        };
        self.stops.values().any(|first| {
            first.chat == second.chat
                && first.turn == second.turn
                && (second.subagent.is_none() || first.subagent == second.subagent)
                && (first.told.zip(second.sent_by_owner)).is_some_and(|(told, sent)| told <= sent)
        })
    }

    /// How many seconds a control that the driver took may wait for its effect (D-087).
    pub(super) fn effect_limit(&self, request: &str) -> u64 {
        if self.stops.contains_key(request) {
            STOP_LIMIT_SECS
        } else {
            EFFECT_LIMIT_SECS
        }
    }

    /// Whether a control has had its time at `now`. It has a `deadline` once the driver took it. The
    /// owner's second Stop is given no time, for as long as the first still has no effect. It is due
    /// from when the driver took it, and what the harness said before that is read first.
    pub(super) fn is_due(&self, request: &str, deadline: Option<u64>, now: u64) -> bool {
        let Some(deadline) = deadline else {
            return false;
        };
        let taken = deadline.saturating_sub(self.effect_limit(request));
        now >= deadline || (now >= taken && self.is_second(request))
    }

    /// The Stop `request` has had no effect in its time: the chat is told, or the harness restarted
    /// if it is the owner's second. `None` if `request` is no Stop, or a restart would not help.
    pub(super) fn not_stopped(&mut self, request: &str) -> Option<Vec<Act>> {
        let stop = self.stops.get(request)?;
        if self.is_second(request) {
            return Some(self.restart());
        }
        // The chat is told once for all that wait for the same, such as a double tap.
        let same: Vec<String> = (self.stops.iter())
            .filter(|(request, other)| {
                let what = |stop: &Stop| (stop.turn.clone(), stop.subagent.clone());
                self.saved.pending.contains_key(*request)
                    && other.chat == stop.chat
                    && what(other) == what(stop)
                    && !self.is_second(request)
            })
            .map(|(request, _)| request.clone())
            .take(SETTLES_MAX)
            .collect();
        let chat = stop.chat.clone();
        let group = self.saved.pending.get(request)?.group.clone();
        let settles = take_pending(&mut self.saved.pending, &group, &same);
        let refused = Notice {
            reason: Some("no_effect".into()),
            ..Notice::new(NoticeKind::Refused)
        };
        let (key, act) = self.tell(&chat, &group, refused, NOT_STOPPED, settles);
        for request in &same {
            if let Some(stop) = self.stops.get_mut(request) {
                stop.notice = Some(key.clone());
            }
        }
        Some(vec![act])
    }

    /// The send named `key` went out. If it told a chat of a Stop, the chat knows from now on.
    pub(super) fn stop_told(&mut self, key: &str) {
        for stop in self.stops.values_mut() {
            if stop.notice.as_deref() == Some(key) {
                stop.told = Some(Instant::now());
            }
        }
    }

    /// Has the harness given up, and tells each chat why where it is at work or a Stop still waits.
    /// The notices are saved first, and go out before what the driver closes. Its Stops go with it, so
    /// none of them can ask for this again.
    fn restart(&mut self) -> Vec<Act> {
        let stops = std::mem::take(&mut self.stops);
        let mut chats: BTreeMap<String, (GroupKey, Vec<String>)> = BTreeMap::new();
        for record in self.saved.items.values().filter(|record| record.open()) {
            if matches!(record.last.body(), Body::Turn(_) | Body::Task(_)) {
                let new = || (record.group.clone(), Vec::new());
                chats.entry(record.chat.clone()).or_insert_with(new);
            }
        }
        for (request, pending) in self.saved.pending.iter() {
            if stops.contains_key(request) {
                let new = || (pending.group.clone(), Vec::new());
                let (_, waiting) = chats.entry(pending.chat.clone()).or_insert_with(new);
                waiting.push(request.clone());
            }
        }
        let mut acts = vec![Act::GiveUp];
        for (chat, (group, mut waiting)) in chats {
            waiting.truncate(SETTLES_MAX); // what is left is settled as the driver ends
            let settles = take_pending(&mut self.saved.pending, &group, &waiting);
            let notice = Notice::new(NoticeKind::Warning);
            acts.push(self.tell(&chat, &group, notice, RESTARTED, settles).1);
        }
        acts
    }

    /// Queues a notice of the core's own with a title of its own, and gives its key too.
    fn tell(
        &mut self,
        chat: &str,
        group: &GroupKey,
        notice: Notice,
        (title, text): (&str, &str),
        settles: Vec<EventKey>,
    ) -> (String, Act) {
        let chat = Chat {
            id: ChatId(chat.into()),
            group: true,
            name: None,
            folder: None,
        };
        let made = self.notice(group, &chat, "", text.into());
        let header = Header {
            title: title.into(),
            ..made.header().clone()
        };
        let event = AgentEvent::new(header, Body::Notice(notice), None);
        let event = event.expect("a notice repeats no secret");
        let what = notice_item(event, None, settles);
        let key = what.key().to_string();
        (key, self.queue(group, what, None))
    }
}
