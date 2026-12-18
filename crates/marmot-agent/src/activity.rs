//! Which chats are sent the agent's full activity (D-136).
//!
//! The owner's two-person chat with the agent is sent everything the agent does. Every other chat
//! is sent what the people in it need to follow the agent and to answer it: its words, the turn's
//! start and end, its approvals and questions, its errors and its session. Its reasoning, tools,
//! plans, tasks, notices and a subagent's words go to such a chat only when the owner lists it in
//! the settings, or sets `full_activity = "all"`. The core decides this, not a driver (D-004).
//!
//! The owner can set any chat, their own two-person chat included, to one level or the other from
//! the chat's session item, the setting [`ACTIVITY`]; at `default` the rule above applies (D-206).

use crate::keys::{GroupKey, PubKey};
use marmot_agent_events::AgentEvent;
use marmot_agent_events::body::{Body, Setting};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The id of the core's own setting on a chat's session item for how much of the agent's activity
/// the chat is sent, and of a `set` control that changes it (D-206).
pub const ACTIVITY: &str = "activity";

/// Its value that falls back to the rule of D-136 and the settings file.
const DEFAULT: &str = "default";
/// Its value for the agent's full activity.
const FULL: &str = "full";
/// Its value for what every chat is sent.
const LIMITED: &str = "limited";

/// How much of the agent's activity the owner set a chat to be sent (D-206).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Everything the agent does.
    Full,
    /// What every chat is sent: its words and what people need to answer it (D-136).
    Limited,
}

impl Level {
    /// Reads a `set` control's value: `Some(None)` for `default`, `None` for no option.
    pub fn parse_setting(value: &str) -> Option<Option<Self>> {
        match value {
            DEFAULT => Some(None),
            FULL => Some(Some(Self::Full)),
            LIMITED => Some(Some(Self::Limited)),
            _ => None,
        }
    }

    /// The setting as a chat's session item shows it, at `level`, `None` being `default`.
    pub fn setting(level: Option<Self>) -> Setting {
        let value = match level {
            None => DEFAULT,
            Some(Self::Full) => FULL,
            Some(Self::Limited) => LIMITED,
        };
        let labels = [
            (DEFAULT, "Default"),
            (FULL, "Everything"),
            (LIMITED, "Words and requests"),
        ];
        Setting {
            id: ACTIVITY.into(),
            label: "Activity sent".into(),
            value: Some(value.into()),
            options: Some(labels.iter().map(|(v, _)| (*v).into()).collect()),
            option_labels: (labels.iter())
                .map(|(v, l)| ((*v).into(), (*l).into()))
                .collect::<BTreeMap<_, _>>(),
            // For apps that do not read `owner_only` (D-207), as D-200's settings carry.
            approve: true,
            owner_only: true,
        }
    }
}

/// Which chats, besides the owner's two-person chat with the agent, are sent its full activity:
/// the setting `full_activity` (D-136). None by default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Written")]
pub enum FullActivity {
    /// The groups listed, by MDK's group id in hex.
    Groups(Vec<GroupKey>),
    /// Every chat.
    All,
}

impl Default for FullActivity {
    fn default() -> Self {
        Self::Groups(Vec::new())
    }
}

/// The setting as written: the word `all`, or a list of group ids.
#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Word(String),
    Groups(Vec<GroupKey>),
}

impl TryFrom<Written> for FullActivity {
    type Error = &'static str;

    fn try_from(written: Written) -> Result<Self, Self::Error> {
        match written {
            Written::Word(word) if word == "all" => Ok(Self::All),
            Written::Word(_) => Err("`all`, or a list of group ids"),
            Written::Groups(groups) => groups
                .into_iter()
                .map(|group| {
                    let id = group.as_str().trim();
                    let hex = !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit());
                    // As MDK gives it, so a group listed in either case is recognised.
                    hex.then(|| GroupKey(id.to_ascii_lowercase()))
                        .ok_or("a group id in hex")
                })
                .collect::<Result<_, _>>()
                .map(Self::Groups),
        }
    }
}

impl FullActivity {
    /// Whether the owner set `group` to be sent the agent's full activity.
    pub fn includes(&self, group: &GroupKey) -> bool {
        match self {
            Self::All => true,
            Self::Groups(groups) => groups.contains(group),
        }
    }

    /// The groups listed explicitly in `full_activity`, if not `all`.
    pub fn listed_groups(&self) -> &[GroupKey] {
        match self {
            Self::All => &[],
            Self::Groups(groups) => groups,
        }
    }

    /// Carries an explicit listing from a `ReInit` predecessor to its successor so a group listed
    /// in `settings.toml` keeps its setting after a ciphersuite upgrade.
    pub fn rebind(&mut self, old: &GroupKey, new: &GroupKey) -> bool {
        if let Self::Groups(groups) = self
            && groups.contains(old)
            && !groups.contains(new)
        {
            groups.push(new.clone());
            return true;
        }
        false
    }
}

/// Whether a group is the owner's two-person chat with the agent, which is sent everything: `two`,
/// the two accounts MDK keeps for a direct chat, are the agent and its owner, who is someone else
/// (D-136).
pub fn owners_chat(agent: &PubKey, owner: &PubKey, two: Option<&[PubKey]>) -> bool {
    two.is_some_and(|two| {
        two.len() == 2 && agent != owner && two.contains(agent) && two.contains(owner)
    })
}

/// Whether every chat is sent `event`, whatever the owner set, when it `settles` requests from
/// that chat or none: what the people in a chat need to follow the agent and to answer it
/// (D-136).
///
/// - The agent's words are what it says to them, and the turn's start and end show it working.
/// - An approval or a question waits for someone in the chat to answer it, a subagent's too.
/// - An error says why the agent stopped or did not do what was asked.
/// - The session says what can be set and done, which the controls people send need (D-029).
/// - A notice that settles a request says what came of it, such as a refused new session.
///
/// Its reasoning, tools, plans and tasks are how it works, and another notice and a subagent's
/// words are about that work: those are its full activity. What one of those settles is settled
/// by another item.
pub fn for_every_chat(event: &AgentEvent, settles: bool) -> bool {
    match event.body() {
        Body::Turn(_)
        | Body::Approval(_)
        | Body::Question(_)
        | Body::Error(_)
        | Body::Session(_) => true,
        Body::Message(message) => message.parent.is_none() && event.header().subagent.is_none(),
        Body::Notice(_) => settles,
        Body::Reasoning(_) | Body::Tool(_) | Body::Plan(_) | Body::Task(_) => false,
    }
}
