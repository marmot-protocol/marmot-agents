//! What a driver keeps of the chats it is not ready for ([`Driver::ready`](crate::Driver::ready)).

use crate::{ChatId, MessageId, Next, Prompt, Reason, Refusal};
use std::collections::HashMap;
use std::time::Instant;

/// A chat that waits for the harness.
#[derive(Debug)]
pub struct Wait {
    /// The chat.
    pub chat: ChatId,
    /// When the harness has had long enough: from then on it counts as broken.
    pub due: Instant,
    /// The message that waits, when it is one.
    message: Option<MessageId>,
}

/// The chats that wait for the harness, in the order the core asked about them, each until the
/// driver has the core ask again ([`Output::AskAgain`](crate::Output::AskAgain)). And why the
/// driver will refuse a message for which it could not make its chat ready.
#[derive(Debug, Default)]
pub struct Waits {
    waits: Vec<Wait>,
    refused: HashMap<ChatId, (MessageId, Refusal)>,
}

impl Waits {
    /// The chat of `next` waits, until `due` at most. False when it waits already: nothing is
    /// started a second time for it.
    pub fn begin(&mut self, next: Next<'_>, due: Instant) -> bool {
        let chat = next.chat();
        if self.waits.iter().any(|wait| wait.chat == *chat) {
            return false;
        }
        let message = match next {
            Next::Prompt(prompt) => Some(prompt.message.clone()),
            Next::Control(_) => None,
        };
        self.waits.push(Wait {
            chat: chat.clone(),
            due,
            message,
        });
        true
    }

    /// The chats that wait, in the order the core asked about them.
    pub fn iter(&self) -> impl Iterator<Item = &Wait> {
        self.waits.iter()
    }

    /// The chat waits no longer. Those the core asked about after it have until `due` now, their
    /// whole time again: a harness that opens one session after the other comes to them only now.
    /// Those before it keep their time, as the harness has passed them over.
    pub fn end(&mut self, chat: &ChatId, due: Instant) {
        let Some(at) = self.waits.iter().position(|wait| wait.chat == *chat) else {
            return;
        };
        self.waits.remove(at);
        for later in &mut self.waits[at..] {
            later.due = due;
        }
    }

    /// The chat has until `due` from now on: what the harness has to do for it begins only now.
    pub fn renew(&mut self, chat: &ChatId, due: Instant) {
        if let Some(wait) = self.waits.iter_mut().find(|wait| wait.chat == *chat) {
            wait.due = due;
        }
    }

    /// The message that waits in the chat will be refused with `refusal`. A control that waits
    /// there is not: it had no part in what failed.
    pub fn refuse(&mut self, chat: &ChatId, refusal: Refusal) {
        let wait = self.waits.iter().find(|wait| wait.chat == *chat);
        if let Some(message) = wait.and_then(|wait| wait.message.clone()) {
            self.refused.insert(chat.clone(), (message, refusal));
        }
    }

    /// Whether the message will be refused.
    pub fn refuses(&self, prompt: &Prompt) -> bool {
        (self.refused.get(&prompt.chat.id)).is_some_and(|(message, _)| *message == prompt.message)
    }

    /// What to refuse the message with, now that the driver is handed it.
    pub fn refusal(&mut self, prompt: &Prompt) -> Option<Refusal> {
        if !self.refuses(prompt) {
            return None;
        }
        let (_, refusal) = self.refused.remove(&prompt.chat.id)?;
        Some(refusal)
    }

    /// The harness has gone, or was given up. Each message that `tell` picks will be refused as
    /// failed, so that its chat is told: the next harness could fail on it the same way, and so on
    /// without end (D-180). Every other chat waits here no longer, and the core keeps what it has
    /// for the next driver (D-139).
    pub fn ended(&mut self, tell: impl Fn(&Wait) -> bool) {
        for wait in std::mem::take(&mut self.waits) {
            if let Some(message) = wait.message.clone()
                && tell(&wait)
            {
                let refusal = Refusal::new(Reason::Failed);
                (self.refused).insert(wait.chat.clone(), (message, refusal));
                self.waits.push(wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Chat, Person};
    use std::time::Duration;

    fn prompt(chat: &str, message: &str) -> Prompt {
        Prompt {
            message: message.into(),
            text: String::new(),
            chat: Chat {
                id: chat.into(),
                group: false,
                name: None,
                folder: None,
            },
            sender: Person {
                id: "u-1".into(),
                name: "Alice".into(),
            },
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            session: None,
            owners_chat: true,
        }
    }

    fn waiting(waits: &Waits) -> Vec<(&str, Instant)> {
        waits.iter().map(|w| (w.chat.as_str(), w.due)).collect()
    }

    // A harness that opens one session after the other comes to a chat only once it is done with
    // those before it. Catches a harness given up at work because many chats need it at once, and
    // one that never answers a chat and is kept because the others' sessions open.
    #[test]
    fn a_chat_has_its_whole_time_once_those_before_it_are_done() {
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let mut waits = Waits::default();
        for (chat, due) in [("c-1", 60), ("c-2", 61), ("c-3", 62)] {
            assert!(waits.begin(Next::Control(&chat.into()), after(due)));
        }
        waits.end(&"c-2".into(), after(100));
        assert_eq!(waiting(&waits), [("c-1", after(60)), ("c-3", after(100))]);
    }

    // The core may ask as often as it likes: the time a chat has does not start again.
    #[test]
    fn a_chat_that_waits_already_does_not_wait_anew() {
        let (start, minute) = (Instant::now(), Duration::from_secs(60));
        let mut waits = Waits::default();
        assert!(waits.begin(Next::Prompt(&prompt("c-1", "m-1")), start));
        assert!(!waits.begin(Next::Prompt(&prompt("c-1", "m-1")), start + minute));
        assert_eq!(waiting(&waits), [("c-1", start)]);
        waits.end(&"c-1".into(), start);
        assert!(waits.begin(Next::Prompt(&prompt("c-1", "m-1")), start + minute));
    }

    // One refusal for one message: not for the next in its chat, nor for a control that waits.
    #[test]
    fn only_the_message_that_waited_is_refused_and_once() {
        let now = Instant::now();
        let mut waits = Waits::default();
        let (first, next) = (prompt("c-1", "m-1"), prompt("c-1", "m-2"));
        waits.begin(Next::Prompt(&first), now);
        waits.refuse(&"c-1".into(), Refusal::new(Reason::NotSupported));
        waits.end(&"c-1".into(), now);
        assert_eq!(waits.refusal(&next), None);
        let refused = waits.refusal(&first).map(|refusal| refusal.reason);
        assert_eq!(refused, Some(Reason::NotSupported));
        assert_eq!(waits.refusal(&first), None);

        waits.begin(Next::Control(&"c-1".into()), now);
        waits.refuse(&"c-1".into(), Refusal::new(Reason::Failed));
        assert!(!waits.refuses(&first) && !waits.refuses(&next));
    }

    // As the harness goes, a chat is told of the messages that are to blame, and the core keeps the
    // rest for the next driver, which it is not told to ask again about.
    #[test]
    fn as_the_harness_goes_only_the_messages_to_tell_of_still_wait() {
        let now = Instant::now();
        let mut waits = Waits::default();
        let (told, kept) = (prompt("c-1", "m-1"), prompt("c-2", "m-2"));
        waits.begin(Next::Prompt(&told), now);
        waits.begin(Next::Prompt(&kept), now);
        waits.begin(Next::Control(&"c-3".into()), now);
        waits.ended(|wait| wait.chat != kept.chat.id);
        assert_eq!(waiting(&waits), [("c-1", now)]);
        assert!(waits.refuses(&told) && !waits.refuses(&kept));
    }
}
