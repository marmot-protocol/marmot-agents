//! The core program, `marmot-agent`: the agent's member of a Marmot group (D-002, D-050).
//!
//! - [`conversation`]: what the core does with each message, answer, control and agent event,
//!   with no connection to anything, so every rule can be tested alone.
//! - `chats`: what the core knows of each chat, and how a chat moves to another group.
//! - [`rights`]: who may prompt and who may approve.
//! - [`answers`]: which messages in a group the agent answers (D-204).
//! - [`activity`]: which chats are sent the agent's full activity (D-136).
//! - [`carrier`]: how items, answers and controls travel in a group (D-076, D-112).
//! - [`marmot`]: the Marmot side, through MDK.
//! - [`run`]: the program loop that joins MDK, a driver and the conversation.
//! - `store`: where what the core keeps is on disk, encrypted (D-249), and `rows`: what of it a
//!   change writes (D-246).
//! - [`socket`]: a driver that is a separate program, on the local socket.
//! - [`config`]: the standing settings (D-073).
//! - [`groups`]: what `marmot-agent groups` prints, the groups the agent is in.
//! - [`files`]: which files the agent may send, and reading them (D-090).
//! - [`chat_folder`]: which folder a chat may move its harness to (D-101).
//! - [`home`]: an agent's account home, copied and put back whole (D-159, D-245).
//! - [`import`]: taking over one of today's connector installs (D-089).
//! - [`welcome`]: the message the agent sends its owner once (D-192).
//! - [`updates`]: the update check, which the owner turns on (D-210).
//! - [`stop`]: how long the program's stop may take (D-220).
//! - [`version`]: which core this is, and how new the stores are that it opens (D-226).

#![cfg_attr(not(test), warn(clippy::too_many_lines))]

// The stand-ins in `tests/common`, which the run loop's own tests use too, name the crate so.
#[cfg(test)]
extern crate self as marmot_agent;

pub mod activity;
pub mod answers;
pub mod carrier;
pub mod chat_folder;
mod chats;
pub mod config;
pub mod conversation;
pub mod files;
pub mod groups;
pub mod home;
pub mod import;
pub mod keys;
pub mod marmot;
pub mod ready;
pub mod rights;
mod rows;
pub mod run;
pub mod socket;
pub mod stop;
mod store;
pub mod updates;
pub mod version;
pub mod welcome;

pub use activity::FullActivity;
pub use answers::Answers;
pub use conversation::{
    Act, AgentInfo, Conversation, Heard, HeardQuote, HeardReaction, HeardRequest, HeldReaction,
    IncomingFile, Saved, Sending, Token, Where,
};
pub use keys::{EventKey, GroupKey, PubKey};
pub use rights::{ChatRights, ChatWho, Right, Rights, Who};
