//! One agent event: the parts every item type shares.

use crate::State;
use crate::body::Body;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::fmt;

/// Declares an id that is text on the wire and its own type in Rust, so that the id of a turn
/// cannot be passed where the id of an item is wanted.
macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(pub String);

        // The harness made the id, so it is not printed (D-071).
        crate::opaque_debug!($name);

        impl $name {
            /// The id as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_string())
            }
        }

        impl From<String> for $name {
            fn from(id: String) -> Self {
                Self(id)
            }
        }
    };
}

id!(
    /// The harness's own id for a session.
    SessionId
);
id!(
    /// The id of a turn.
    TurnId
);
id!(
    /// The id of an item. It stays the same for the life of the item: an event with an id that
    /// was sent before replaces the earlier one.
    ItemId
);

/// What a driver sends for every step of an agent's work.
///
/// An item changes by being sent again. A tool call is sent when it starts, with the state
/// `running`, and again when it finishes, with the state `done` and its output. Both events have
/// the same `item`.
///
/// On the wire the item type is `type` and its own fields are `body`. Here the two are one value,
/// [`Body`], so a type cannot be paired with another type's fields.
///
/// An event cannot be changed once it is built, because one rule ties its parts together: a
/// question item that has a secret question carries a native message only while it is waiting
/// for an answer (D-056). An event that breaks the rule cannot be built, and cannot be read from JSON.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(try_from = "Unchecked")]
pub struct AgentEvent {
    #[serde(flatten)]
    header: Header,
    #[serde(flatten)]
    body: Body,
    #[serde(skip_serializing_if = "Option::is_none")]
    native: Option<Native>,
}

impl AgentEvent {
    /// An event. `native` is the harness's own message. An event the driver makes up itself has
    /// none: nothing arrives from a harness when the driver closes an item the harness never
    /// closed.
    ///
    /// It is refused if it could repeat the answer to a secret question. While such a question
    /// is waiting and unanswered, the harness's message is the request, which holds no answer.
    /// Otherwise it may be the response, which does. So a question item with a secret question
    /// must come with no native message unless its state is `waiting` and it records no answer.
    ///
    /// The types cannot read a native message. A driver that hands over the response and calls
    /// the item waiting and unanswered is not caught here; that is for the driver's own tests.
    pub fn new(header: Header, body: Body, native: Option<Native>) -> Result<Self, RepeatsSecret> {
        if let Body::Question(question) = &body {
            let secret = question.questions().iter().any(|q| q.secret);
            let still_asking = header.state == State::Waiting && question.answer().is_none();
            if secret && native.is_some() && !still_asking {
                return Err(RepeatsSecret);
            }
        }
        Ok(Self {
            header,
            body,
            native,
        })
    }

    /// The parts every item shares.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The item type and the fields that belong to it.
    pub fn body(&self) -> &Body {
        &self.body
    }

    /// The harness's own message, when the event has one.
    pub fn native(&self) -> Option<&Native> {
        self.native.as_ref()
    }
}

/// The parts every item shares, whatever its type.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Header {
    /// Which harness produced the event.
    pub harness: String,
    /// The harness's session. A harness can produce an event before it has named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// The turn the event belongs to. A session item and some notices belong to none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnId>,
    /// For the work of a subagent: the `task` item that is that subagent's row, in the same
    /// session (D-121, D-142). The core puts the event in that subagent's thread. A top-level
    /// subagent's own `task` item names none; a nested one's names the subagent that started it.
    /// Only a driver whose harness tells its subagents apart sets it (D-124).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<ItemId>,
    /// The item this event creates or replaces.
    pub item: ItemId,
    /// The event's place among the events of its session, from 1, in the order the driver
    /// produced them (D-059).
    pub seq: u64,
    /// Where the item stands.
    pub state: State,
    /// A few words: "Running a command", "Allow this command?".
    pub title: String,
    /// The plain rendering, readable on its own by a client that does not know the item type.
    pub text: String,
}

impl Header {
    /// The parts that say what an item is and where it stands. It names no session, turn or
    /// subagent, and has no number yet (`seq` is 0): whoever makes the event adds those.
    pub fn new(harness: &str, item: &str, state: State, title: &str, text: &str) -> Self {
        Self {
            harness: harness.into(),
            session: None,
            turn: None,
            subagent: None,
            item: item.into(),
            seq: 0,
            state,
            title: title.into(),
            text: text.into(),
        }
    }
}

/// An event would have carried a native message that could repeat the answer to a secret
/// question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepeatsSecret;

impl fmt::Display for RepeatsSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a secret question carries a native message only while it is waiting")
    }
}

impl std::error::Error for RepeatsSecret {}

/// An event as it is read from JSON, before the rule above is checked.
#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct Unchecked {
    #[serde(flatten)]
    header: Header,
    #[serde(flatten)]
    body: Body,
    #[serde(default)]
    native: Option<Native>,
}

impl TryFrom<Unchecked> for AgentEvent {
    type Error = RepeatsSecret;

    fn try_from(read: Unchecked) -> Result<Self, RepeatsSecret> {
        Self::new(read.header, read.body, read.native)
    }
}

/// A harness's own message, kept exactly as it arrived.
///
/// A driver must never drop or change it (D-007). The payload is therefore the text of the JSON
/// the harness sent, not a value read from it: spacing, the order of fields and the way a number
/// was written all survive.
///
/// Two things leave it out of an event. A secret question that is no longer waiting carries
/// none (D-056), which [`AgentEvent::new`] holds. And the core leaves it out of an item over 64 KB
/// (D-026, D-057). A driver never leaves it out to fit that limit.
#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Native {
    /// What the harness calls this message, such as `item/completed`.
    pub kind: String,
    /// The message itself.
    pub payload: Box<RawValue>,
}

impl Native {
    /// The harness's own message as it arrived. None for a text that is not JSON, which a driver
    /// that has read the message never holds.
    pub fn new(kind: &str, message: &str) -> Option<Self> {
        Some(Self {
            kind: kind.into(),
            payload: RawValue::from_string(message.into()).ok()?,
        })
    }
}

impl PartialEq for Native {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.payload.get() == other.payload.get()
    }
}

// What an event prints for debugging is where it stands, and nothing anyone said or did: no title
// or text, no fields of the item, no ids the harness made, no native message (D-071).

impl fmt::Debug for AgentEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentEvent")
            .field("header", &self.header)
            .field("body", &self.body)
            .field("native", &self.native)
            .finish()
    }
}

impl fmt::Debug for Header {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Header")
            .field("harness", &self.harness)
            .field("seq", &self.seq)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Native")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}
