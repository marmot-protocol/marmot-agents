//! Codex under one of several accounts (D-191): the home each account's Codex runs in, and what
//! Codex says of the account's limits.
//!
//! Each account keeps its own login in a Codex home of its own. Codex runs in a home made for
//! the account under the agent's own home, a *shadow home*: its login files are links to the
//! account's, so Codex reads and refreshes the account's own login where it lives, and its
//! sessions and settings are links to the agent's Codex home, so a session goes on under any
//! account. The driver never reads a login file.

use marmot_agent_driver::{AccountNote, Quota, Window};
use serde_json::Value;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// The files of an account's login, linked from the shadow home to the account's home.
const LOGIN: &[&str] = &["auth.json", "auth.lock"];

/// What the shadow homes share with the agent's Codex home: the sessions, so a session resumes
/// under another account, and the settings and what the person installed. Each is made in the
/// agent's home first, so the link never points to nothing. What is not here, such as logs and
/// caches of the login, stays each shadow home's own.
const SHARED_DIRS: &[&str] = &[
    "sessions",
    "archived_sessions",
    "skills",
    "prompts",
    "rules",
    "plugins",
    "cache",
];

/// The settings files the shadow homes share, when the agent's Codex home has them.
const SHARED_FILES: &[&str] = &["config.toml", "AGENTS.md"];

/// The variables that would make Codex use a key other than the account's login. They are taken
/// out of Codex's environment.
const CREDENTIALS: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY"];

/// How Codex is started for an account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// The variables set for Codex.
    pub set: Vec<(OsString, OsString)>,
    /// The variables taken out of Codex's environment.
    pub remove: Vec<OsString>,
}

impl Launch {
    /// Codex in `shadow`, a shadow home, with the sessions database in `base`, the agent's Codex
    /// home, which every account shares.
    pub fn in_shadow(shadow: &Path, base: &Path) -> Self {
        Self {
            set: vec![
                ("CODEX_HOME".into(), shadow.as_os_str().to_owned()),
                ("CODEX_SQLITE_HOME".into(), base.as_os_str().to_owned()),
            ],
            remove: CREDENTIALS.iter().map(OsString::from).collect(),
        }
    }
}

/// Makes, or brings up to date, the shadow home `shadow` for the account whose login is in
/// `account`, sharing `base`, the agent's Codex home. A file in the shadow home that is in the
/// way of a link is replaced; a directory is left alone, and fails.
pub fn shadow_home(shadow: &Path, account: &Path, base: &Path) -> io::Result<()> {
    std::fs::create_dir_all(shadow)?;
    for dir in SHARED_DIRS {
        std::fs::create_dir_all(base.join(dir))?;
        link(&base.join(dir), &shadow.join(dir))?;
    }
    for file in SHARED_FILES {
        let target = base.join(file);
        let place = shadow.join(file);
        if target.exists() {
            link(&target, &place)?;
        } else if is_link(&place) {
            std::fs::remove_file(&place)?;
        }
    }
    for file in LOGIN {
        link(&account.join(file), &shadow.join(file))?;
    }
    Ok(())
}

fn is_link(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
}

/// Puts a link to `target` at `place`, unless one is there already.
fn link(target: &Path, place: &Path) -> io::Result<()> {
    match std::fs::read_link(place) {
        Ok(to) if to == target => return Ok(()),
        Ok(_) => std::fs::remove_file(place)?,
        Err(_) if place.symlink_metadata().is_ok_and(|m| m.is_file()) => {
            std::fs::remove_file(place)?;
        }
        Err(_) => {}
    }
    std::os::unix::fs::symlink(target, place)
}

/// The shadow home of the account named `name`, under `dir`.
pub fn shadow_of(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// What a message from Codex says of the account, if anything: a usage limit reached, the
/// account's use, or a login that no longer works.
pub fn note(message: &Value) -> Option<AccountNote> {
    match message["method"].as_str()? {
        "account/rateLimits/updated" => {
            let quota = quota(&message["params"]["rateLimits"]);
            (!quota.is_empty()).then_some(AccountNote::Quota(quota))
        }
        "error" => {
            let params = &message["params"];
            if params["willRetry"].as_bool() == Some(true) {
                return None;
            }
            match error_kind(&params["error"]["codexErrorInfo"])? {
                "usageLimitExceeded" => Some(AccountNote::Limited {
                    chat: None,
                    until: None,
                }),
                "unauthorized" => Some(AccountNote::LoggedOut),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The kind of a Codex error: a word, or an object whose one key is the kind.
fn error_kind(info: &Value) -> Option<&str> {
    match info {
        Value::String(kind) => Some(kind),
        Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
}

/// The account's use from a Codex rate limit snapshot. A window with no length or no reset says
/// nothing, and is left out.
pub fn quota(limits: &Value) -> Quota {
    let windows = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let w = &limits[key];
            let minutes = w["windowDurationMins"].as_u64().filter(|m| *m > 0)?;
            let resets_at = w["resetsAt"].as_u64().filter(|r| *r > 0)?;
            let used_percent = w["usedPercent"].as_f64()?;
            Some(Window {
                minutes,
                used_percent,
                resets_at,
            })
        })
        .collect();
    let usable = limits["ordinaryUsageAllowed"].as_bool();
    Quota { windows, usable }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_usage_limit_codex_will_not_retry_is_a_limit() {
        let error = json!({"method": "error", "params": {
            "error": {"message": "-", "codexErrorInfo": "usageLimitExceeded"},
            "willRetry": false, "threadId": "t", "turnId": "u"}});
        assert_eq!(
            note(&error),
            Some(AccountNote::Limited {
                chat: None,
                until: None
            })
        );
        let retried = json!({"method": "error", "params": {
            "error": {"codexErrorInfo": "usageLimitExceeded"}, "willRetry": true}});
        assert_eq!(note(&retried), None);
    }

    #[test]
    fn a_passing_rate_limit_is_not_a_usage_limit() {
        let error = json!({"method": "error", "params": {
            "error": {"codexErrorInfo": "rateLimitExceeded"}, "willRetry": false}});
        assert_eq!(note(&error), None);
        let other = json!({"method": "error", "params": {
            "error": {"codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 502}}},
            "willRetry": false}});
        assert_eq!(note(&other), None);
    }

    #[test]
    fn a_login_codex_cannot_use_is_logged_out() {
        let error = json!({"method": "error", "params": {
            "error": {"codexErrorInfo": "unauthorized"}, "willRetry": false}});
        assert_eq!(note(&error), Some(AccountNote::LoggedOut));
    }

    #[test]
    fn a_snapshot_without_windows_says_nothing() {
        let empty = json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {
            "primary": {"usedPercent": 0, "windowDurationMins": 0, "resetsAt": 0},
            "secondary": null}}});
        assert_eq!(note(&empty), None);
    }

    #[test]
    fn a_snapshot_gives_each_window() {
        let snapshot = json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {
            "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1000},
            "secondary": {"usedPercent": 42.5, "windowDurationMins": 10080, "resetsAt": 9000}}}});
        let Some(AccountNote::Quota(quota)) = note(&snapshot) else {
            panic!("no quota");
        };
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[1].used_percent, 42.5);
        assert_eq!(quota.limited_until(), Some(1000));
    }

    #[test]
    fn a_shadow_home_shares_sessions_and_links_the_login() {
        let dir = tempfile::tempdir().expect("a folder");
        let (base, account, shadow) = (
            dir.path().join("base"),
            dir.path().join("account"),
            dir.path().join("shadow"),
        );
        std::fs::create_dir_all(&account).expect("account");
        std::fs::create_dir_all(&base).expect("base");
        std::fs::write(base.join("config.toml"), "").expect("config");
        // A copy left in the shadow home is replaced by the link.
        std::fs::create_dir_all(&shadow).expect("shadow");
        std::fs::write(shadow.join("auth.json"), "{}").expect("stale");
        shadow_home(&shadow, &account, &base).expect("made");
        shadow_home(&shadow, &account, &base).expect("made again");
        assert_eq!(
            std::fs::read_link(shadow.join("auth.json")).expect("a link"),
            account.join("auth.json")
        );
        assert_eq!(
            std::fs::read_link(shadow.join("sessions")).expect("a link"),
            base.join("sessions")
        );
        assert!(base.join("sessions").is_dir());
        assert!(is_link(&shadow.join("config.toml")));
        assert!(!shadow.join("AGENTS.md").exists());
        let launch = Launch::in_shadow(&shadow, &base);
        assert!(launch.remove.contains(&OsString::from("OPENAI_API_KEY")));
    }
}
