//! Codex under one of several accounts (D-193): the home each account's Codex runs in, and what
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

/// The variables that would make Codex use a key or token other than the account's login. They
/// are taken out of Codex's environment.
const CREDENTIALS: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"];

/// Codex keeps the login in its file, never in the system's keyring: a keyring entry is the
/// shadow home's own, so Codex would refresh the login there and not where the account keeps it,
/// and a later login in the account's home would not be seen.
const FILE_STORE: &str = "cli_auth_credentials_store=\"file\"";

/// The bucket of use Codex's own models count against.
const CODEX_BUCKET: &str = "codex";

/// How Codex is started for an account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// The variables set for Codex.
    pub set: Vec<(OsString, OsString)>,
    /// The variables taken out of Codex's environment.
    pub remove: Vec<OsString>,
    /// Arguments given to `codex app-server`, after it.
    pub args: Vec<OsString>,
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
            args: vec!["-c".into(), FILE_STORE.into()],
        }
    }
}

/// Makes, or brings up to date, the shadow home `shadow` for the account whose login is in
/// `account`, sharing `base`, the agent's Codex home. A settings file in the shadow home that is
/// in the way of a link is replaced, and a directory is left alone, and fails. A login file in
/// the way is kept under another name, so no login is ever deleted. An account whose home is a
/// shadow home, its own or another account's, or a shadow home that is the agent's Codex home, is
/// refused. Each shadow home must be a directory entry of its own. The login home must already
/// exist. The agent's Codex home may also hold an account's login.
pub fn shadow_home(shadow: &Path, account: &Path, base: &Path) -> io::Result<()> {
    let (parent, name) = shadow
        .parent()
        .zip(shadow.file_name())
        .ok_or_else(|| io::Error::other("the shadow home must have a directory name"))?;
    // Check the directory entry itself, even if the input ends in a slash or `/.`.
    let shadow = parent.join(name);
    let login_home = account.canonicalize()?;
    if !login_home.is_dir() {
        return Err(io::Error::other("the account's home is not a directory"));
    }
    std::fs::create_dir_all(&shadow)?;
    if !shadow.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(
            "the shadow home must be a directory of its own",
        ));
    }
    let shadow = shadow.canonicalize()?;
    if login_home == shadow
        || shadow
            .parent()
            .is_some_and(|dir| login_home.starts_with(dir))
        || base.canonicalize().is_ok_and(|base| shadow == base)
    {
        return Err(io::Error::other("an account's home is its shadow home"));
    }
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
        let place = shadow.join(file);
        let target = account.join(file);
        match std::fs::read_link(&place) {
            Ok(to) if to == target => continue,
            Ok(_) => std::fs::remove_file(&place)?,
            Err(_) if place.symlink_metadata().is_ok_and(|m| m.is_file()) => {
                let secs = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH))
                    .map_or(0, |d| d.as_secs());
                keep_login(&place, &shadow.join(format!("{file}.kept-{secs}")))?;
            }
            Err(_) => {}
        }
        std::os::unix::fs::symlink(target, place)?;
    }
    Ok(())
}

/// Keeps the displaced login without overwriting an earlier backup, even when two backups have
/// the same timestamp. Removing the old name leaves the contents under the new one.
fn keep_login(place: &Path, backup: &Path) -> io::Result<()> {
    for suffix in 0.. {
        let mut candidate = backup.as_os_str().to_os_string();
        if suffix != 0 {
            candidate.push(format!("-{suffix}"));
        }
        match std::fs::hard_link(place, candidate) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            result => return result.and_then(|()| std::fs::remove_file(place)),
        }
    }
    unreachable!()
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
            let limits = &message["params"]["rateLimits"];
            if limits["limitId"]
                .as_str()
                .is_some_and(|id| id != CODEX_BUCKET)
            {
                return None;
            }
            let quota = quota(limits);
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

/// The account's use from Codex's answer to `account/rateLimits/read`: the bucket of Codex's own
/// models, and whether the plan may be used.
pub fn quota_read(result: &Value) -> Quota {
    let bucket = &result["rateLimitsByLimitId"][CODEX_BUCKET];
    let limits = if bucket.is_object() {
        bucket
    } else {
        &result["rateLimits"]
    };
    let mut quota = quota(limits);
    match result["ordinaryUsageAllowed"].as_bool() {
        Some(false) => quota.usable = Some(false),
        Some(true) if quota.usable.is_none() => quota.usable = Some(true),
        _ => {}
    }
    quota
}

/// The account's use from a Codex rate limit snapshot. A window with no length or no reset says
/// nothing, and is left out. A spending cap reached says the plan may not be used.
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
    let usable = (limits["spendControlReached"].as_bool() == Some(true)).then_some(false);
    Quota { windows, usable }
}

/// What is known of the account's use once `update` comes: Codex may send only the windows that
/// changed, so each window it leaves out keeps what was known of it.
pub fn merged(known: Option<&Quota>, update: Quota) -> Quota {
    let Some(known) = known else {
        return update;
    };
    let mut windows = update.windows;
    for old in &known.windows {
        if !windows.iter().any(|w| w.minutes == old.minutes) {
            windows.push(old.clone());
        }
    }
    windows.sort_by_key(|w| w.minutes);
    Quota {
        windows,
        // A word on whether the plan may be used holds only while recent (D-193): an update
        // that does not repeat it lets it lapse.
        usable: update.usable,
    }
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
            dir.path().join("shadows/one"),
        );
        std::fs::create_dir_all(&account).expect("account");
        std::fs::create_dir_all(&base).expect("base");
        std::fs::write(base.join("config.toml"), "").expect("config");
        // A copy left in the shadow home is kept aside, and the link takes its place.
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
        assert!(
            launch
                .remove
                .contains(&OsString::from("CODEX_ACCESS_TOKEN"))
        );
        assert!(launch.args.contains(&OsString::from(FILE_STORE)));
    }

    // A login is never deleted: not when the account's home is its shadow home or the agent's
    // Codex home, nor when a login file stands in the shadow home.
    #[test]
    fn a_shadow_home_never_deletes_a_login() {
        let dir = tempfile::tempdir().expect("a folder");
        let (base, shadow) = (dir.path().join("base"), dir.path().join("shadows/one"));
        std::fs::create_dir_all(&base).expect("base");
        std::fs::create_dir_all(&shadow).expect("shadow");
        std::fs::write(shadow.join("auth.json"), "login").expect("login");
        assert!(shadow_home(&shadow, &shadow, &base).is_err());
        assert!(shadow_home(&base, &shadow, &base).is_err());
        // Nor may an account's home be another account's shadow home.
        let other = dir.path().join("shadows/two");
        std::fs::create_dir_all(&other).expect("other");
        assert!(shadow_home(&shadow, &other, &base).is_err());
        // Also one not made yet.
        assert!(shadow_home(&shadow, &dir.path().join("shadows/three"), &base).is_err());
        assert_eq!(
            std::fs::read_to_string(shadow.join("auth.json")).expect("kept"),
            "login"
        );
        let account = dir.path().join("account");
        std::fs::create_dir_all(&account).expect("account");
        shadow_home(&shadow, &account, &base).expect("made");
        let kept = (std::fs::read_dir(&shadow).expect("listed"))
            .filter_map(Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("auth.json.kept-")
            })
            .expect("kept aside");
        assert_eq!(std::fs::read_to_string(kept.path()).expect("read"), "login");
    }

    #[test]
    fn two_login_backups_with_the_same_timestamp_are_both_kept() {
        let dir = tempfile::tempdir().unwrap();
        let place = dir.path().join("auth.json");
        let backup = dir.path().join("auth.json.kept-1");
        for login in ["first", "second"] {
            std::fs::write(&place, login).unwrap();
            keep_login(&place, &backup).unwrap();
            assert!(!place.exists());
        }
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "first");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("auth.json.kept-1-1")).unwrap(),
            "second"
        );
    }

    #[test]
    fn a_shadow_home_rejects_a_login_home_inside_its_parent_through_a_symlink() {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path().join("root");
        let alias = dir.path().join("alias");
        std::fs::create_dir(&root).expect("root");
        std::os::unix::fs::symlink(&root, &alias).expect("alias");
        let shadow = root.join("shadows/one");
        let account = alias.join("shadows/two");
        let base = root.join("base");
        assert!(shadow_home(&shadow, &account, &base).is_err());
        std::fs::create_dir_all(root.join("shadows/two")).expect("other shadow");
        assert!(shadow_home(&shadow, &account, &base).is_err());
        assert!(!is_link(&shadow.join("auth.json")));
    }

    #[test]
    fn a_shadow_home_must_be_a_directory_of_its_own() {
        let dir = tempfile::tempdir().expect("a folder");
        let account = dir.path().join("account");
        let base = dir.path().join("base");
        // Keep the login outside the resolved target's parent so the containment check
        // cannot reject the path on behalf of the directory-entry check.
        let elsewhere = dir.path().join("outside/elsewhere");
        let shadows = dir.path().join("shadows");
        for path in [&account, &base, &elsewhere, &shadows] {
            std::fs::create_dir_all(path).expect("directory");
        }
        std::os::unix::fs::symlink(&elsewhere, shadows.join("one")).expect("alias");
        for path in ["one", "one/", "one/.", "../"] {
            let shadow = shadows.join(path);
            assert!(shadow_home(&shadow, &account, &base).is_err(), "{path}");
        }
        assert_eq!(std::fs::read_dir(elsewhere).expect("directory").count(), 0);
    }

    #[test]
    fn a_read_takes_codex_bucket_and_whether_the_plan_may_be_used() {
        let window =
            |used: u64| json!({"usedPercent": used, "windowDurationMins": 300, "resetsAt": 1000});
        let read = json!({"ordinaryUsageAllowed": false,
            "rateLimits": {"limitId": "other", "primary": window(90)},
            "rateLimitsByLimitId": {"codex": {"limitId": "codex", "primary": window(10)}}});
        let quota = quota_read(&read);
        assert_eq!(quota.windows[0].used_percent, 10.0);
        assert_eq!(quota.usable, Some(false));
        let capped = json!({"rateLimits": {"spendControlReached": true}});
        assert_eq!(quota_read(&capped).usable, Some(false));
        let other = json!({"method": "account/rateLimits/updated", "params": {"rateLimits": {
            "limitId": "other", "primary": window(100)}}});
        assert_eq!(note(&other), None);
    }

    #[test]
    fn an_update_keeps_the_windows_it_leaves_out() {
        let window = |minutes: u64, used: f64| Window {
            minutes,
            used_percent: used,
            resets_at: 9,
        };
        let known = Quota {
            windows: vec![window(300, 10.0), window(10080, 40.0)],
            usable: Some(false),
        };
        let update = Quota {
            windows: vec![window(300, 20.0)],
            usable: None,
        };
        let quota = merged(Some(&known), update);
        assert_eq!(quota.windows, vec![window(300, 20.0), window(10080, 40.0)]);
        assert_eq!(quota.usable, None, "a word not repeated lapses");
    }

    // The agent's own Codex home may hold an account's login.
    #[test]
    fn the_agents_codex_home_may_hold_an_account() {
        let dir = tempfile::tempdir().expect("a folder");
        let (base, shadow) = (dir.path().join("base"), dir.path().join("shadows/one"));
        std::fs::create_dir_all(&base).expect("base");
        shadow_home(&shadow, &base, &base).expect("made");
        assert_eq!(
            std::fs::read_link(shadow.join("auth.json")).expect("a link"),
            base.join("auth.json")
        );
    }
}
