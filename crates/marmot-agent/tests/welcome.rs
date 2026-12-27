//! The welcome (D-192): the agent's words to its owner, sent once, in their two-person chat alone,
//! after the session item the core sends a chat it joins (D-175). MDK is a stand-in here, so who is
//! in each chat, and when MDK can say, are the test's to choose; the real core runs on it.

mod common;

use common::Running;
use common::driver::{plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner, someone};
use marmot_agent::Sending;
use marmot_agent::marmot::Live;
use marmot_agent::run::{Core, Store};
use marmot_agent::welcome::{WELCOME_FILE, WELCOMED_FILE, Welcome};
use std::time::Duration;

const TEXT: &str = "# Welcome\n\nOnly you may prompt me.";

impl Mdk {
    /// The texts of the agent's words that went.
    fn words(&self) -> Vec<String> {
        (self.sent().into_iter())
            .filter_map(|sent| match sent.what {
                Sending::Words { text, .. } => Some(text),
                Sending::Item { .. } => None,
            })
            .collect()
    }

    /// What went, as "item" or "words", in order.
    fn kinds(&self) -> Vec<&'static str> {
        (self.sent().iter())
            .map(|sent| match sent.what {
                Sending::Words { .. } => "words",
                Sending::Item { .. } => "item",
            })
            .collect()
    }
}

/// MDK cannot say who is in a two-person chat now.
fn unsure(call: &Call) -> Goes {
    match call {
        Call::TwoPeople(_) => Goes::NotNow,
        _ => Goes::Well,
    }
}

/// MDK is busy for the agent's words, which it is handed and does not take.
fn words_busy(call: &Call) -> Goes {
    match call {
        Call::Send(_, Sending::Words { .. }) => Goes::NotNow,
        _ => Goes::Well,
    }
}

/// The agent's folder, with the welcome the installer wrote, and the state the core keeps.
struct Folder {
    agent: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Folder {
    fn new() -> Self {
        let agent = tempfile::tempdir().unwrap();
        std::fs::write(agent.path().join(WELCOME_FILE), TEXT).unwrap();
        Self {
            agent,
            state: tempfile::tempdir().unwrap(),
        }
    }

    fn welcomed(&self) -> bool {
        self.agent.path().join(WELCOMED_FILE).exists()
    }

    /// The saved state, as JSON.
    fn saved(&self) -> serde_json::Value {
        let path = self.state.path().join("marmot-agent-state.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
}

impl Running {
    /// Starts the core on `mdk` with the welcome in `folder` as `marmot-agent run` reads it.
    fn start(mdk: &Mdk, folder: &Folder) -> Self {
        Self::start_with(mdk, folder, Welcome::load(folder.agent.path()))
    }

    /// Starts the core with `welcome`, whatever the folder holds.
    fn start_with(mdk: &Mdk, folder: &Folder, welcome: Option<Welcome>) -> Self {
        let mut config = config("");
        config.welcome = welcome;
        let (quiet, _) = scripted("quiet", plain());
        let store = Store::new(folder.state.path());
        let core = Core::new(mdk.clone(), quiet, &config, store).unwrap();
        Self::of(core, mdk.subscribe(1))
    }

    /// Gives the core time to send and try again: two of its 10 s ticks.
    async fn settle() {
        tokio::time::sleep(Duration::from_secs(25)).await;
    }
}

// The owner's two-person chat is sent the welcome once, after the session item the core sends a
// chat it joins, as the agent's ordinary words; a restart sends it again neither from the file,
// nor from a welcome read before the first core noted it sent.
#[tokio::test(start_paused = true)]
async fn the_owner_is_welcomed_once_after_the_session_item() {
    let mdk = Mdk::with(&[owner()]);
    let folder = Folder::new();
    let read_before = Welcome::load(folder.agent.path());
    let core = Running::start(&mdk, &folder);
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item", "words"]);
    assert_eq!(mdk.words(), [TEXT.trim()]);
    let sent = mdk.sent()[1].what.clone();
    assert!(matches!(
        sent,
        Sending::Words { turn: None, remark: false, edit: None, ref settles, .. } if settles.is_empty()
    ));
    assert!(folder.welcomed());

    let again = Running::start(&mdk, &folder);
    Running::settle().await;
    again.stop().await;
    let stale = Running::start_with(&mdk, &folder, read_before);
    Running::settle().await;
    stale.stop().await;
    assert_eq!(mdk.words().len(), 1, "sent once");
}

// A group with the owner in it is not their two-person chat, nor is a two-person chat with
// someone else: neither is sent the welcome, and it waits for the owner's.
#[tokio::test(start_paused = true)]
async fn only_the_owners_two_person_chat_is_welcomed() {
    for others in [vec![owner(), someone()], vec![someone()]] {
        let mdk = Mdk::with(&others);
        let folder = Folder::new();
        let core = Running::start(&mdk, &folder);
        Running::settle().await;
        core.stop().await;
        assert_eq!(mdk.kinds(), ["item"], "the session item alone");
        assert!(!folder.welcomed(), "the welcome waits");
    }
}

// MDK cannot say at first who is in the chat: the welcome waits, and the members are read again
// on a tick, which sends it, and edits the session item, which no longer offers what a direct
// chat does not need (D-204).
#[tokio::test(start_paused = true)]
async fn a_chat_mdk_could_not_tell_is_welcomed_once_it_can() {
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(unsure);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(mdk.words().is_empty());
    assert!(!folder.welcomed());
    mdk.recovers();
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item", "item", "words"]);
    assert!(folder.welcomed());
}

// Someone joins the owner's chat after the welcome was queued and before it went: it is dropped,
// with nothing in its place, whether MDK was never handed it or was, and did not take it.
#[tokio::test(start_paused = true)]
async fn a_welcome_queued_for_a_chat_that_grew_is_dropped() {
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(words_busy);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(folder.welcomed(), "queued");
    assert_eq!(mdk.kinds(), ["item"]);
    mdk.joins(&group(1), &[owner(), someone()]);
    mdk.recovers();
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item"], "neither the welcome nor a notice");
    let outbox = folder.saved()["conversation"]["outbox"].clone();
    assert_eq!(outbox, serde_json::json!([]));
}

// The welcome is saved as the agent's ordinary words of no turn, with only the fields a core
// before it saves and reads (D-134): an older core put back after an upgrade sends it as queued,
// as a core that knows of no welcome does here.
#[tokio::test(start_paused = true)]
async fn a_queued_welcome_is_what_an_older_core_reads_and_sends() {
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(words_busy);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    core.stop().await;
    let outbox = folder.saved()["conversation"]["outbox"].clone();
    let welcome = &outbox[0]["what"]["Words"];
    let mut fields: Vec<&str> = (welcome.as_object().unwrap().keys())
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        ["edit", "key", "remark", "settles", "text", "turn"],
        "{outbox}"
    );
    assert_eq!(outbox[0]["last_resort"], serde_json::json!(true));

    mdk.recovers();
    let older = Running::start_with(&mdk, &folder, None);
    Running::settle().await;
    older.stop().await;
    assert_eq!(mdk.words(), [TEXT.trim()]);
}

// A welcome file that cannot be used is skipped: the owner is sent nothing, and nothing is noted.
#[tokio::test(start_paused = true)]
async fn an_unusable_welcome_file_sends_nothing() {
    let mdk = Mdk::with(&[owner()]);
    let folder = Folder::new();
    std::fs::write(folder.agent.path().join(WELCOME_FILE), b"\xff\xfe").unwrap();
    let core = Running::start(&mdk, &folder);
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item"]);
    assert!(!folder.welcomed());
}

// The owner invites the agent to a two-person chat while it runs: it joins, and sends the session
// item and then the welcome, with no restart.
#[tokio::test(start_paused = true)]
async fn a_chat_the_owner_invites_it_to_while_it_runs_is_welcomed() {
    let mdk = Mdk::new();
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    Running::settle().await;
    assert!(mdk.kinds().is_empty(), "in no chat yet");
    assert!(!folder.welcomed());
    mdk.invite(&group(1), &owner());
    mdk.announce(Live::Groups);
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item", "words"]);
    assert_eq!(mdk.words(), [TEXT.trim()]);
    assert!(folder.welcomed());
}

// A welcome MDK was handed and did not take is still queued at a restart, when MDK cannot say at
// first who is in the chat: it waits until MDK can, and then goes, once.
#[tokio::test(start_paused = true)]
async fn a_welcome_tried_before_a_restart_waits_until_mdk_can_say_who_is_in_the_chat() {
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(words_busy);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    core.stop().await;
    let outbox = folder.saved()["conversation"]["outbox"].clone();
    assert!(!outbox[0]["tried_at"].is_null(), "handed to MDK: {outbox}");

    mdk.goes(unsure);
    let again = Running::start(&mdk, &folder);
    Running::settle().await;
    assert!(mdk.words().is_empty());
    mdk.recovers();
    Running::settle().await;
    again.stop().await;
    assert_eq!(mdk.words(), [TEXT.trim()], "kept, and sent once");
}
