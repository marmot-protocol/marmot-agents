//! The update check (D-210). When the owner turns it on, the core asks GitHub for this
//! repository's releases about once a day, and its status notice in the owner's two-person chat
//! names what has a newer stable release than the one running: the core, with the drivers built
//! into it, and the connector on the socket. Off, the default, the core makes no request at all.
//!
//! Only stable releases count, on either install channel: the core cannot read the channel the
//! installer keeps, and a release candidate reports its version without its `-rc.N`.

use marmot_agent_driver::Connector;
use marmot_agent_events::body::{Setting, Update};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// The id of the core's own setting, on the session item of the owner's two-person chat alone,
/// and of a `set` control that changes it.
pub const UPDATE_CHECK: &str = "update_check";

/// Its value that falls back to the settings file.
const DEFAULT: &str = "default";
const ON: &str = "on";
const OFF: &str = "off";

/// How long after start the first check waits: past the start grace of the status notice, so a
/// core that fails on every start asks nothing (D-199).
pub const FIRST: Duration = Duration::from_secs(2 * 60);

/// How long after one check the next is made, whether or not it found anything.
pub const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The least time between two checks, across restarts: a connector that keeps reconnecting does
/// not make a request each time.
pub const GAP: Duration = Duration::from_secs(60 * 60);

/// Each program the update check knows, by the name it goes by, and the prefix of its release tags
/// (D-165): the core, and the connectors that run apart from it.
const PROGRAMS: [(&str, &str); 4] = [
    (CORE, "v"),
    ("marmot-agent-claude-code", "claude-code-v"),
    ("marmot-agent-openclaw", "openclaw-v"),
    ("marmot-agent-hermes", "hermes-v"),
];

/// The core's name, in [`PROGRAMS`] and in an [`Update`].
const CORE: &str = "marmot-agent";

/// The repository's releases, newest first, as GitHub's API lists them.
const RELEASES: &str = "https://api.github.com/repos/marmot-protocol/marmot-agents/releases";

/// What every request says it is: the program, and nothing of its version, owner or machine.
const USER_AGENT: &str = "marmot-agent";

/// How many releases one page lists, GitHub's most.
const PER_PAGE: usize = 100;

/// How many pages one check reads at most, should release candidates push a stable release down.
const PAGES: u32 = 3;

/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The setting as the owner's two-person chat shows it: `chosen`, the owner's choice, if any, and
/// what `default` falls back to, `standing`, from the settings file.
pub fn setting(chosen: Option<bool>, standing: bool) -> Setting {
    let value = match chosen {
        None => DEFAULT,
        Some(true) => ON,
        Some(false) => OFF,
    };
    let default = if standing {
        "Default (on)"
    } else {
        "Default (off)"
    };
    Setting {
        id: UPDATE_CHECK.into(),
        label: "Check for updates".into(),
        value: Some(value.into()),
        options: Some([DEFAULT, ON, OFF].map(String::from).to_vec()),
        option_labels: BTreeMap::from([
            (DEFAULT.into(), default.into()),
            (ON.into(), "On".into()),
            (OFF.into(), "Off".into()),
        ]),
        // For apps that do not read `owner_only` (D-207), as the core's other settings carry.
        approve: true,
        owner_only: true,
    }
}

/// Reads a `set` control's value: `Some(None)` for `default`, `None` for no option.
pub fn parse_setting(value: &str) -> Option<Option<bool>> {
    match value {
        DEFAULT => Some(None),
        ON => Some(Some(true)),
        OFF => Some(Some(false)),
        _ => None,
    }
}

/// A program of the agent's that is running, and its version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    name: String,
    version: String,
}

/// What runs: the core, with the drivers built into it, and `connector`, when it is one the
/// update check knows.
pub fn running(connector: Option<&Connector>) -> Vec<Program> {
    let core = Program {
        name: CORE.into(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let connector = (connector)
        .filter(|c| prefix(&c.name).is_some())
        .map(|c| Program {
            name: c.name.clone(),
            version: c.version.clone(),
        });
    std::iter::once(core).chain(connector).collect()
}

/// The prefix of the release tags of the program `name`.
fn prefix(name: &str) -> Option<&'static str> {
    (PROGRAMS.iter())
        .find(|(known, _)| *known == name)
        .map(|(_, prefix)| *prefix)
}

/// The release tags the programs in `running` are released under, by their prefixes.
pub fn tracks(running: &[Program]) -> Vec<&'static str> {
    running.iter().filter_map(|p| prefix(&p.name)).collect()
}

/// What in `running` has a newer stable release in `newest`, the newest version by tag prefix.
pub fn behind(running: &[Program], newest: &BTreeMap<String, String>) -> Vec<Update> {
    (running.iter())
        .filter_map(|program| {
            let latest = newest.get(prefix(&program.name)?)?;
            let newer = Version::parse(latest)? > Version::parse(&program.version)?;
            newer.then(|| Update {
                name: program.name.clone(),
                running: program.version.clone(),
                newest: latest.clone(),
            })
        })
        .collect()
}

/// How the status notice's text names `update`: by its release tag, as the releases page does.
pub fn tag(update: &Update) -> String {
    let prefix = prefix(&update.name).unwrap_or_default();
    format!("{prefix}{}", update.newest)
}

/// A version, `X.Y.Z`, or a pre-release of it, which comes before it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    stable: bool,
}

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let (numbers, pre) = match text.split_once('-') {
            Some((numbers, pre)) => (numbers, Some(pre)),
            None => (text, None),
        };
        let mut parts = numbers.split('.').map(|part| part.parse::<u64>().ok());
        let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        Some(Self {
            major,
            minor,
            patch,
            stable: pre.is_none(),
        })
    }
}

/// One release, as GitHub lists it.
#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    /// Its tag, such as `v0.2.0` or `claude-code-v0.2.0-rc.1`.
    pub tag_name: String,
    /// Whether it is a release candidate.
    #[serde(default)]
    pub prerelease: bool,
    /// Whether it is a draft, which a request with no sign-in is never shown.
    #[serde(default)]
    pub draft: bool,
}

/// Why a check found nothing, by its kind only (D-071).
#[derive(Debug)]
pub enum Failed {
    /// No answer: no network, a name that did not resolve, TLS, or the time ran out.
    Network,
    /// An answer other than success, with its HTTP status.
    Status(u16),
    /// An answer that was not a list of releases.
    Unreadable,
}

/// Where the releases are listed: GitHub, or a stand-in for the tests.
pub trait Releases: Send + Sync {
    /// One page of the repository's releases, newest first, from the first.
    fn page(
        &self,
        page: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, Failed>> + Send + '_>>;
}

/// The repository's releases on GitHub, asked for with no sign-in, over TLS checked against the
/// usual roots.
pub struct GitHub;

impl Releases for GitHub {
    fn page(
        &self,
        page: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, Failed>> + Send + '_>> {
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(TIMEOUT)
                .build()
                .map_err(|_| Failed::Network)?;
            let response = client
                .get(format!("{RELEASES}?per_page={PER_PAGE}&page={page}"))
                .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                .send()
                .await
                .map_err(|_| Failed::Network)?;
            if !response.status().is_success() {
                return Err(Failed::Status(response.status().as_u16()));
            }
            let body = response.bytes().await.map_err(|_| Failed::Network)?;
            serde_json::from_slice(&body).map_err(|_| Failed::Unreadable)
        })
    }
}

/// The newest stable release of each of `tracks`, by tag prefix, from `releases`: every page up
/// to [`PAGES`], or to the end of the list. A track's first stable release listed need not be its
/// newest: a patch to an older line can be published after a newer release (D-202).
pub async fn newest(
    releases: &dyn Releases,
    tracks: &[&'static str],
) -> Result<BTreeMap<String, String>, Failed> {
    let mut newest: BTreeMap<String, (Version, String)> = BTreeMap::new();
    for page in 1..=PAGES {
        let listed = releases.page(page).await?;
        let ended = listed.len() < PER_PAGE;
        for release in listed.iter().filter(|r| !r.prerelease && !r.draft) {
            for track in tracks {
                let Some(text) = release.tag_name.strip_prefix(track) else {
                    continue;
                };
                let Some(version) = Version::parse(text).filter(|v| v.stable) else {
                    continue;
                };
                if newest.get(*track).is_none_or(|(known, _)| version > *known) {
                    newest.insert((*track).into(), (version, text.into()));
                }
            }
        }
        if ended {
            break;
        }
    }
    Ok(newest.into_iter().map(|(k, (_, text))| (k, text)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool) -> Release {
        Release {
            tag_name: tag.into(),
            prerelease,
            draft: false,
        }
    }

    struct Listed(Vec<Vec<Release>>);

    impl Releases for Listed {
        fn page(
            &self,
            page: u32,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, Failed>> + Send + '_>> {
            let listed = self.0.get(page as usize - 1).cloned().unwrap_or_default();
            Box::pin(async move { Ok(listed) })
        }
    }

    // Contract (D-210): the newest of a track is its highest stable tag, whatever order the list
    // has; a release candidate, whether GitHub marks it so or only its tag does, never counts, and
    // one track's tags never count for another's. Catches a prerelease shown on the stable channel
    // and the core taking a connector's version for its own.
    #[tokio::test]
    async fn the_newest_is_the_highest_stable_tag_of_its_track() {
        let page = vec![
            release("v0.3.0-rc.1", true),
            release("v0.4.0-rc.1", false),
            release("claude-code-v0.9.0", false),
            release("v0.1.1", false),
            release("v0.2.0", false),
            release("vnext", false),
        ];
        let found = newest(&Listed(vec![page]), &["v", "hermes-v"])
            .await
            .unwrap();
        assert_eq!(found, BTreeMap::from([("v".into(), "0.2.0".into())]));
    }

    // Contract (D-210, D-202): a stable release past the first page is still found, even when a
    // patch to an older line, published later, is listed first. Catches a check that stops at the
    // first stable release it finds, which would keep an install on 0.1.9 from hearing of 0.2.0.
    #[tokio::test]
    async fn a_newer_release_past_the_first_page_is_found() {
        let mut first: Vec<Release> = (1..PER_PAGE)
            .map(|n| release(&format!("v0.3.0-rc.{n}"), true))
            .collect();
        first.insert(0, release("v0.1.9", false));
        let pages = vec![first, vec![release("v0.2.0", false)]];
        let found = newest(&Listed(pages), &["v"]).await.unwrap();
        assert_eq!(found["v"], "0.2.0");
    }

    // Contract (D-210): only a newer stable release is behind: an equal or older one is not, and
    // a running release candidate is behind its own stable release. A version either side cannot
    // read reports nothing. Catches a string comparison, where 0.10.0 comes before 0.9.0.
    #[test]
    fn only_a_newer_version_is_behind() {
        let program = |version: &str| Program {
            name: "marmot-agent-hermes".into(),
            version: version.into(),
        };
        let newest = BTreeMap::from([("hermes-v".into(), "0.10.0".into())]);
        for (running, behind_it) in [
            ("0.9.0", true),
            ("0.10.0-rc.2", true),
            ("0.10.0", false),
            ("0.11.0", false),
            ("dev", false),
        ] {
            let found = behind(&[program(running)], &newest);
            assert_eq!(found.len(), usize::from(behind_it), "{running}");
        }
        let update = &behind(&[program("0.9.0")], &newest)[0];
        assert_eq!(tag(update), "hermes-v0.10.0");
    }

    // Contract (D-210): a connector the check does not know is not checked, and the core always
    // is. Catches a release asked after under a tag no program of the agent's has.
    #[test]
    fn only_known_connectors_are_checked() {
        let named = |name: &str| Connector {
            name: name.into(),
            version: "0.1.0".into(),
        };
        assert_eq!(tracks(&running(None)), ["v"]);
        let claude = running(Some(&named("marmot-agent-claude-code")));
        assert_eq!(tracks(&claude), ["v", "claude-code-v"]);
        assert_eq!(tracks(&running(Some(&named("someone-elses")))), ["v"]);
    }
}
