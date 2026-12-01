//! What a driver tells the core about the account its harness works under: its usage limits and
//! how much of them is used. The core chooses the account; a driver only reports what its harness
//! says. Nothing here holds a token: a harness keeps its own login (D-191).

use crate::ChatId;

/// News of the account the harness works under.
#[derive(Clone, Debug, PartialEq)]
pub enum AccountNote {
    /// The account reached a usage limit, and the harness will not try again by itself. The
    /// turn running in `chat`, if it names one, stopped on it.
    Limited {
        /// The chat whose turn stopped.
        chat: Option<ChatId>,
        /// When the limit ends, in seconds since the Unix epoch, when the harness says.
        until: Option<u64>,
    },
    /// How much of the account's limits is used, as the harness last said.
    Quota(Quota),
    /// The harness's login no longer works: someone has to log in again.
    LoggedOut,
}

/// How much of an account's limits is used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quota {
    /// Each window the harness counts use in, such as five hours and a week.
    pub windows: Vec<Window>,
    /// Whether the harness may still be used on the plan's ordinary terms, when it says.
    pub usable: Option<bool>,
}

/// One window of an account's use.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    /// How long the window is, in minutes.
    pub minutes: u64,
    /// How much of it is used, from 0 to 100.
    pub used_percent: f64,
    /// When it starts again, in seconds since the Unix epoch.
    pub resets_at: u64,
}

impl Quota {
    /// Whether the quota says anything: a harness can report a window with no length or reset,
    /// and such a report must not hide what was known (D-191).
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.usable.is_none()
    }

    /// The latest reset among the windows used up: the limit lasts until all of them reset.
    pub fn limited_until(&self) -> Option<u64> {
        (self.windows.iter())
            .filter(|w| w.used_percent >= 100.0)
            .map(|w| w.resets_at)
            .max()
    }
}

/// Where a prompt comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Origin {
    /// A person's message.
    #[default]
    Person,
    /// The core, continuing a turn that a usage limit or an account switch stopped (D-192). A
    /// driver sends its text as it is, with no sender's name, and shows the turn as the agent's.
    Core,
}
