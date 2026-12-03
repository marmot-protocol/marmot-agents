//! Which of the harness's accounts the agent works under (D-193).
//!
//! An agent can list several logins of its harness. It works under one at a time. When that one
//! reaches a usage limit, the agent moves to the next, and continues every turn the limit stopped
//! (D-194). Between turns it may move to an account whose quota would otherwise reset unused.
//!
//! The choice is a pure function of what the drivers reported, kept in [`Rotation`], and the
//! time, so it is tested on its own:
//! - An account is *usable* when its login works, no limit it reached is still running, and the
//!   last use it reported has no window used up whose reset is still to come. A window's use only
//!   grows until its reset, so an old report still holds: the accounts the agent does not work
//!   under report nothing, and are ranked on what they last reported.
//! - When the current account is not usable, the agent moves to the best usable one, if any.
//! - Otherwise it moves only when no turn is running, at most once an hour, and only when the
//!   current account is nearly used up and another is not, or another's quota resets 12 hours
//!   sooner: that quota is lost at its reset if no one uses it. Every move sends the session's
//!   whole context again, which the harness's cache no longer holds, so the agent stays put
//!   otherwise.
//! - The best account is the one whose weekly quota resets soonest, among those with at least a
//!   tenth of every window left; then the soonest five-hour reset; then the next in the settings'
//!   order after the current one. With nothing reported, that is round-robin.

use marmot_agent_driver::{Quota, Window};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How long a limit lasts when the harness does not say: the agent looks again then.
pub const UNKNOWN_LIMIT_SECS: u64 = 30 * 60;
/// How long a report that the plan may not be used counts for: unlike a window's use, it can
/// change at any time.
pub const FRESH_SECS: u64 = 30 * 60;
/// The least time between two moves the agent chooses itself.
pub const MOVE_GAP_SECS: u64 = 60 * 60;
/// How much sooner another account's quota must reset for the agent to move to it.
pub const SOONER_SECS: u64 = 12 * 60 * 60;
/// The share of a window used from which an account counts as nearly used up.
pub const NEARLY_USED_PERCENT: f64 = 90.0;
/// How long the agent waits for running turns to end before it moves off an account that
/// reached its limit: then it ends them, and continues them on the next account.
pub const DRAIN_SECS: u64 = 5 * 60;
/// A window's length when nothing is known of it: a week, so it ranks last.
const WEEK_SECS: u64 = 7 * 24 * 60 * 60;
/// The shortest window, in minutes, that counts as the weekly one: shorter ones are the
/// five-hour kind.
const LONG_WINDOW_MINUTES: u64 = 24 * 60;

/// What the agent knows of its accounts, kept across restarts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rotation {
    /// The account the agent works under now: one of the settings' names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// What each account reported, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, Standing>,
    /// Goes up each time the account the agent works under becomes usable: by a move, or when
    /// the limit it reached is over. A turn is continued at most once in each (D-194).
    #[serde(default)]
    pub epoch: u64,
    /// When the agent last moved by its own choice, in seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_at: Option<u64>,
    /// The turns a usage limit or a move stopped, still to continue, by the core's chat id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owed: BTreeMap<String, Owed>,
}

/// What an account reported.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Standing {
    /// Until when the usage limit it reached lasts, in seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited_until: Option<u64>,
    /// Whether its login stopped working.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logged_out: bool,
    /// Its use, as last reported.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SavedWindow>,
    /// Whether it may still be used on the plan's ordinary terms, as last reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable: Option<bool>,
    /// When whether it may be used was last reported, in seconds since the Unix epoch: a report
    /// of its windows alone does not renew the word.
    #[serde(default)]
    pub read_at: u64,
}

/// One window of an account's use, as kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub minutes: u64,
    pub used_percent: f64,
    pub resets_at: u64,
}

/// A turn to continue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    /// The epoch the continuation was last sent in: it is not sent again in that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tried_in: Option<u64>,
    /// Whether the turn was stopped by a move, not by a limit: a command may have been cut off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

impl Standing {
    /// Takes in what the harness reported of the account's use, read at `now`. A report with
    /// nothing in it changes nothing (D-193).
    pub fn reported(&mut self, quota: &Quota, now: u64) {
        if quota.is_empty() {
            return;
        }
        if !quota.windows.is_empty() {
            self.windows = quota.windows.iter().map(SavedWindow::from).collect();
        }
        if quota.usable.is_some() {
            self.usable = quota.usable;
            self.read_at = now;
        }
    }

    /// The windows as they stand at `now`: a window whose reset has passed counts as unused. Use
    /// only grows until the reset, so what was reported holds until then, however old.
    fn windows_at(&self, now: u64) -> Vec<SavedWindow> {
        (self.windows.iter())
            .map(|w| {
                let mut w = w.clone();
                if w.resets_at <= now {
                    w.used_percent = 0.0;
                    w.resets_at = now + w.minutes * 60;
                }
                w
            })
            .collect()
    }

    /// Whether the agent can work under the account at `now`.
    pub fn usable_at(&self, now: u64) -> bool {
        !self.logged_out
            && self.limited_until.is_none_or(|until| until <= now)
            && !(self.windows_at(now).iter()).any(|w| w.used_percent >= 100.0)
            && self.plan_blocked_until(now).is_none()
    }

    /// When the account can be used again, if it cannot now.
    pub fn usable_from(&self, now: u64) -> Option<u64> {
        if self.logged_out {
            return None;
        }
        let used_up = (self.windows_at(now).iter())
            .filter(|w| w.used_percent >= 100.0)
            .map(|w| w.resets_at)
            .max();
        let limit = self.limited_until.filter(|u| *u > now);
        limit
            .into_iter()
            .chain(used_up)
            .chain(self.plan_blocked_until(now))
            .max()
            .map(|at| at.max(now + 60))
    }

    fn plan_blocked_until(&self, now: u64) -> Option<u64> {
        (self.usable == Some(false))
            .then(|| self.read_at.saturating_add(FRESH_SECS + 1))
            .filter(|until| *until > now)
    }

    /// How the account ranks, lowest first: nearly used up last, then the soonest weekly reset,
    /// then the soonest five-hour reset.
    fn rank(&self, now: u64) -> (bool, u64, u64) {
        let windows = self.windows_at(now);
        let nearly = windows
            .iter()
            .any(|w| w.used_percent >= NEARLY_USED_PERCENT);
        // Each kind is told by its length: an account that reported only its five-hour window
        // has no weekly reset known, and ranks as if it were a week away.
        let (long, short): (Vec<_>, Vec<_>) =
            (windows.iter()).partition(|w| w.minutes >= LONG_WINDOW_MINUTES);
        let reset = |ws: Vec<&SavedWindow>| ws.iter().map(|w| w.resets_at).min();
        let weekly = reset(long).unwrap_or(now + WEEK_SECS);
        let short = reset(short).unwrap_or(now + WEEK_SECS);
        (nearly, weekly, short)
    }
}

impl From<&Window> for SavedWindow {
    fn from(w: &Window) -> Self {
        Self {
            minutes: w.minutes,
            used_percent: w.used_percent,
            resets_at: w.resets_at,
        }
    }
}

/// What the agent is to do about its account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Stay on the current account.
    Stay,
    /// Move to the account named. `forced` when the current one cannot be used.
    Move { to: String, forced: bool },
}

impl Rotation {
    /// Whether nothing is known: an agent with one account, which keeps nothing.
    pub fn is_unused(&self) -> bool {
        *self == Self::default()
    }

    /// The account the agent works under: the one it last chose, or the first listed.
    pub fn current<'a>(&'a self, names: &'a [String]) -> Option<&'a str> {
        match &self.current {
            Some(name) if names.contains(name) => Some(name),
            _ => names.first().map(String::as_str),
        }
    }

    /// What is known of the account named.
    pub fn standing(&self, name: &str) -> Standing {
        self.accounts.get(name).cloned().unwrap_or_default()
    }

    /// Chooses the account to work under at `now`, from `names` in the settings' order. `idle`
    /// when no turn is running.
    pub fn choose(&self, names: &[String], now: u64, idle: bool) -> Choice {
        let Some(current) = self.current(names) else {
            return Choice::Stay;
        };
        let at = names.iter().position(|n| n == current).unwrap_or(0);
        // The others in turn after the current one, which breaks ties: round-robin.
        let after = |name: &str| {
            let i = names.iter().position(|n| n == name).unwrap_or(0);
            (i + names.len() - at - 1) % names.len()
        };
        let mut usable: Vec<&String> = (names.iter())
            .filter(|n| self.standing(n).usable_at(now))
            .collect();
        usable.sort_by_key(|n| {
            let (nearly, weekly, short) = self.standing(n).rank(now);
            (nearly, weekly / 3600, short / 3600, after(n))
        });
        let mine = self.standing(current);
        if !mine.usable_at(now) {
            return match usable.first() {
                Some(best) => Choice::Move {
                    to: (*best).clone(),
                    forced: true,
                },
                None => Choice::Stay,
            };
        }
        if !idle || self.moved_at.is_some_and(|t| now < t + MOVE_GAP_SECS) {
            return Choice::Stay;
        }
        let (mine_nearly, mine_weekly, _) = mine.rank(now);
        // An earlier entry in the same ranked hour may miss the exact reset threshold.
        let best = usable.into_iter().filter(|n| *n != current).find(|n| {
            let (nearly, weekly, _) = self.standing(n).rank(now);
            !nearly && (mine_nearly || mine_weekly.saturating_sub(weekly) >= SOONER_SECS)
        });
        match best {
            Some(best) => Choice::Move {
                to: best.clone(),
                forced: false,
            },
            None => Choice::Stay,
        }
    }

    /// When an account the agent cannot use now first becomes usable: when to choose again.
    pub fn next_usable(&self, names: &[String], now: u64) -> Option<u64> {
        (names.iter())
            .filter_map(|n| self.standing(n).usable_from(now))
            .min()
    }

    /// Notes a move to `to` at `now`; `chosen` when the agent chose it, not a limit.
    pub fn moved(&mut self, to: &str, now: u64, chosen: bool) {
        self.current = Some(to.to_string());
        self.epoch += 1;
        // A limit already over begins no other epoch under it.
        let standing = self.accounts.entry(to.to_string()).or_default();
        if standing.limited_until.is_some_and(|u| u <= now) {
            standing.limited_until = None;
        }
        if chosen {
            self.moved_at = Some(now);
        }
    }

    /// Notes that the account named reached its limit, until `until` or, if the harness did not
    /// say, a while.
    pub fn limited(&mut self, name: &str, until: Option<u64>, now: u64) {
        let standing = self.accounts.entry(name.to_string()).or_default();
        let until = until.filter(|u| *u > now);
        standing.limited_until = Some(until.unwrap_or(now + UNKNOWN_LIMIT_SECS));
    }

    /// Whether the account the agent works under is past the limit it reached and usable at
    /// `now`: then the limit is cleared, and a new epoch begins. True if it began. A limit over
    /// while a window is still used up is kept until that window resets too.
    pub fn limit_over(&mut self, names: &[String], now: u64) -> bool {
        let Some(current) = self.current(names).map(String::from) else {
            return false;
        };
        let standing = self.accounts.entry(current).or_default();
        if standing.limited_until.is_some_and(|u| u <= now) && standing.usable_at(now) {
            standing.limited_until = None;
            self.epoch += 1;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const HOUR: u64 = 3600;

    fn names(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("a{i}")).collect()
    }

    fn quota(windows: &[(u64, f64, u64)]) -> Quota {
        Quota {
            windows: (windows.iter())
                .map(|(minutes, used_percent, resets_at)| Window {
                    minutes: *minutes,
                    used_percent: *used_percent,
                    resets_at: *resets_at,
                })
                .collect(),
            usable: None,
        }
    }

    #[test]
    fn with_nothing_known_a_limit_moves_round_robin() {
        let names = names(3);
        let mut rotation = Rotation::default();
        for expected in ["a1", "a2", "a0"] {
            let current = rotation.current(&names).expect("one").to_string();
            rotation.limited(&current, None, NOW);
            let Choice::Move { to, forced: true } = rotation.choose(&names, NOW, false) else {
                panic!("no move from {current}");
            };
            assert_eq!(to, expected);
            rotation.moved(&to, NOW, false);
            // The limit of the one before is over by the next round.
            rotation
                .accounts
                .get_mut(&current)
                .expect("kept")
                .limited_until = Some(NOW);
        }
    }

    #[test]
    fn all_limited_stays_and_says_when_to_look_again() {
        let names = names(2);
        let mut rotation = Rotation::default();
        rotation.limited("a0", Some(NOW + 5 * HOUR), NOW);
        rotation.limited("a1", Some(NOW + 2 * HOUR), NOW);
        assert_eq!(rotation.choose(&names, NOW, true), Choice::Stay);
        assert_eq!(rotation.next_usable(&names, NOW), Some(NOW + 2 * HOUR));
        assert_eq!(
            rotation.choose(&names, NOW + 2 * HOUR, false),
            Choice::Move {
                to: "a1".into(),
                forced: true
            }
        );
    }

    #[test]
    fn quota_about_to_reset_unused_is_spent_first() {
        let names = names(2);
        let mut rotation = Rotation::default();
        let a0 = quota(&[(300, 10.0, NOW + HOUR), (10080, 20.0, NOW + 5 * 24 * HOUR)]);
        let a1 = quota(&[(300, 0.0, NOW + 5 * HOUR), (10080, 40.0, NOW + 6 * HOUR)]);
        for (name, quota) in [("a0", a0), ("a1", a1)] {
            rotation
                .accounts
                .entry(name.into())
                .or_default()
                .reported(&quota, NOW);
        }
        assert_eq!(rotation.choose(&names, NOW, false), Choice::Stay);
        assert_eq!(
            rotation.choose(&names, NOW, true),
            Choice::Move {
                to: "a1".into(),
                forced: false
            }
        );
        rotation.moved("a1", NOW, true);
        rotation.current = Some("a0".into());
        assert_eq!(rotation.choose(&names, NOW + HOUR - 1, true), Choice::Stay);
    }

    #[test]
    fn a_voluntary_move_requires_twelve_full_hours_between_resets() {
        let names = names(2);
        let mine = NOW + 24 * HOUR;
        let mut rotation = Rotation::default();
        rotation
            .accounts
            .entry("a0".into())
            .or_default()
            .reported(&quota(&[(10080, 20.0, mine)]), NOW);
        for (their_reset, decision) in [
            (mine - SOONER_SECS + 1, Choice::Stay),
            (
                mine - SOONER_SECS,
                Choice::Move {
                    to: "a1".into(),
                    forced: false,
                },
            ),
        ] {
            rotation
                .accounts
                .entry("a1".into())
                .or_default()
                .reported(&quota(&[(10080, 20.0, their_reset)]), NOW);
            assert_eq!(rotation.choose(&names, NOW, true), decision);
        }
    }

    #[test]
    fn a_voluntary_move_can_skip_an_ineligible_account_in_the_same_ranked_hour() {
        let names = names(3);
        let mut rotation = Rotation::default();
        for (name, reset) in [
            ("a0", NOW + 24 * HOUR + 30 * 60),
            ("a1", NOW + 12 * HOUR + 59 * 60),
            ("a2", NOW + 12 * HOUR),
        ] {
            rotation
                .accounts
                .entry(name.into())
                .or_default()
                .reported(&quota(&[(10080, 20.0, reset)]), NOW);
        }
        assert_eq!(
            rotation.choose(&names, NOW, true),
            Choice::Move {
                to: "a2".into(),
                forced: false,
            }
        );
    }

    #[test]
    fn the_wake_waits_for_a_fresh_plan_denial_to_expire() {
        let mut standing = Standing {
            usable: Some(false),
            read_at: NOW,
            limited_until: Some(NOW + 27 * 60),
            ..Standing::default()
        };
        let observed_at = NOW + 25 * 60;
        let stale_at = NOW + FRESH_SECS + 1;
        assert_eq!(standing.usable_from(observed_at), Some(stale_at));
        standing.limited_until = None;
        assert_eq!(standing.usable_from(observed_at), Some(stale_at));
        assert_eq!(standing.usable_from(stale_at), None);
    }

    #[test]
    fn an_empty_or_old_report_hides_nothing_and_blocks_nothing() {
        let mut standing = Standing::default();
        standing.reported(&quota(&[(300, 100.0, NOW + HOUR)]), NOW);
        assert!(!standing.usable_at(NOW));
        standing.reported(&Quota::default(), NOW + 10);
        assert!(!standing.usable_at(NOW + 10));
        // Once its reset passed, a window counts as unused.
        assert!(standing.usable_at(NOW + HOUR));
        // An old report still holds until its window resets, as use only grows until then.
        standing.reported(&quota(&[(10080, 100.0, NOW + 9 * HOUR)]), NOW);
        assert!(!standing.usable_at(NOW + FRESH_SECS + 1));
        assert!(standing.usable_at(NOW + 9 * HOUR));
        // A word that the plan may not be used counts only while recent.
        let mut blocked = Standing::default();
        blocked.reported(
            &Quota {
                windows: Vec::new(),
                usable: Some(false),
            },
            NOW,
        );
        assert!(!blocked.usable_at(NOW + FRESH_SECS));
        assert!(blocked.usable_at(NOW + FRESH_SECS + 1));
        // Reports of its windows alone do not renew that word.
        blocked.reported(&quota(&[(300, 10.0, NOW + 4 * HOUR)]), NOW + 20 * 60);
        assert!(blocked.usable_at(NOW + FRESH_SECS + 1));
    }

    // A five-hour reset is never taken for a weekly one.
    #[test]
    fn an_account_with_only_its_short_window_known_ranks_as_a_week_away() {
        let names = names(2);
        let mut rotation = Rotation::default();
        let a0 = quota(&[(300, 10.0, NOW + HOUR), (10080, 20.0, NOW + 2 * 24 * HOUR)]);
        let a1 = quota(&[(300, 0.0, NOW + 2 * HOUR)]);
        (rotation.accounts.entry("a0".into()).or_default()).reported(&a0, NOW);
        (rotation.accounts.entry("a1".into()).or_default()).reported(&a1, NOW);
        assert_eq!(rotation.choose(&names, NOW, true), Choice::Stay);
    }

    // A limit over while a window is still used up begins its epoch at that window's reset.
    #[test]
    fn a_limit_over_under_a_used_up_window_waits_for_its_reset() {
        let names = names(1);
        let mut rotation = Rotation::default();
        rotation.limited("a0", None, NOW);
        let used_up = quota(&[(300, 100.0, NOW + 2 * HOUR)]);
        (rotation.accounts.entry("a0".into()).or_default()).reported(&used_up, NOW + 60);
        assert!(!rotation.limit_over(&names, NOW + UNKNOWN_LIMIT_SECS));
        let stale = NOW + 60 + FRESH_SECS + 1;
        assert!(!rotation.standing("a0").usable_at(stale));
        assert!(!rotation.limit_over(&names, stale));
        assert!(rotation.limit_over(&names, NOW + 2 * HOUR));
        assert!(rotation.standing("a0").usable_at(NOW + 2 * HOUR));
        assert!(!rotation.limit_over(&names, NOW + 2 * HOUR));
        assert_eq!(rotation.epoch, 1);
    }

    // Only the account the agent works under reports its use; another is ranked on what it
    // reported when the agent last worked under it, however long ago.
    #[test]
    fn an_account_left_hours_ago_still_ranks_by_its_reset() {
        let names = names(2);
        let mut rotation = Rotation::default();
        let a0 = quota(&[(300, 10.0, NOW + HOUR), (10080, 20.0, NOW + 5 * 24 * HOUR)]);
        let a1 = quota(&[(300, 0.0, NOW - HOUR), (10080, 40.0, NOW + 6 * HOUR)]);
        (rotation.accounts.entry("a1".into()).or_default()).reported(&a1, NOW - 3 * HOUR);
        (rotation.accounts.entry("a0".into()).or_default()).reported(&a0, NOW);
        assert_eq!(
            rotation.choose(&names, NOW, true),
            Choice::Move {
                to: "a1".into(),
                forced: false
            }
        );
        // And a limit moves to the one whose quota resets soonest, not the next in turn.
        let names = self::names(3);
        rotation.limited("a0", Some(NOW + HOUR), NOW);
        assert_eq!(
            rotation.choose(&names, NOW, false),
            Choice::Move {
                to: "a1".into(),
                forced: true
            }
        );
    }

    #[test]
    fn a_limit_over_begins_a_new_epoch_once() {
        let names = names(1);
        let mut rotation = Rotation::default();
        rotation.limited("a0", Some(NOW + HOUR), NOW);
        assert!(!rotation.limit_over(&names, NOW));
        assert!(rotation.limit_over(&names, NOW + HOUR));
        assert!(!rotation.limit_over(&names, NOW + HOUR + 1));
        assert_eq!(rotation.epoch, 1);
    }

    #[test]
    fn a_limit_in_the_past_counts_as_unknown() {
        let mut rotation = Rotation::default();
        rotation.limited("a0", Some(NOW - 5), NOW);
        assert_eq!(
            rotation.standing("a0").limited_until,
            Some(NOW + UNKNOWN_LIMIT_SECS)
        );
    }

    #[test]
    fn a_logged_out_account_is_never_chosen() {
        let names = names(2);
        let mut rotation = Rotation::default();
        rotation.accounts.entry("a1".into()).or_default().logged_out = true;
        rotation.limited("a0", None, NOW);
        assert_eq!(rotation.choose(&names, NOW, true), Choice::Stay);
        assert_eq!(
            rotation.next_usable(&names, NOW),
            Some(NOW + UNKNOWN_LIMIT_SECS)
        );
    }
}
