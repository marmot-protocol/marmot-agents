//! Which messages in a group the agent answers (D-075, D-204).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The id of the per-chat answers setting on a session item and in a `set` control (D-204).
pub const ANSWERS: &str = "answers";

/// The setting value that clears a chat's choice and falls back to the settings file.
const DEFAULT: &str = "default";
const MENTIONS: &str = "mentions";
const EVERY_MESSAGE: &str = "every_message";

/// Which messages in a group the agent answers. A direct chat answers every message whatever
/// this says (D-075).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answers {
    /// Only a message that mentions the agent or replies to one of its messages (D-075).
    #[default]
    Mentions,
    /// Every message from someone who may prompt there; mentions and replies as before
    /// (D-204).
    EveryMessage,
}

impl Answers {
    /// The setting value for a chat's choice (`None` falls back to the settings file).
    pub fn setting_value(chosen: Option<Self>) -> &'static str {
        match chosen {
            None => DEFAULT,
            Some(Self::Mentions) => MENTIONS,
            Some(Self::EveryMessage) => EVERY_MESSAGE,
        }
    }

    /// Parses a `set` control's value into a chat's choice, `None` for `default`.
    pub fn parse_setting(value: &str) -> Option<Option<Self>> {
        match value {
            DEFAULT => Some(None),
            MENTIONS => Some(Some(Self::Mentions)),
            EVERY_MESSAGE => Some(Some(Self::EveryMessage)),
            _ => None,
        }
    }

    /// The values the setting offers, in order.
    pub fn options() -> Vec<String> {
        [DEFAULT, MENTIONS, EVERY_MESSAGE]
            .map(String::from)
            .to_vec()
    }

    /// How an app shows each value (D-201), `default` naming what the settings file chose.
    pub fn option_labels(standing: Self) -> BTreeMap<String, String> {
        let default = match standing {
            Self::Mentions => "Default (mentions and replies)",
            Self::EveryMessage => "Default (every message)",
        };
        BTreeMap::from([
            (DEFAULT.into(), default.into()),
            (MENTIONS.into(), "Mentions and replies".into()),
            (EVERY_MESSAGE.into(), "Every message".into()),
        ])
    }
}
