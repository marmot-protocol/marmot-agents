//! The welcome (D-192): the agent's words to its owner, sent once, in their two-person chat alone,
//! after the session item the core sends a chat it joins (D-175). MDK is a scripted stand-in here,
//! so who is in each chat, and when MDK can say, are the test's to choose; the real core runs on it.

use marmot_agent::config::Config;
use marmot_agent::files::Outgoing;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Message, NotNow, Outcome, Page, SendFailed, Side, Subscribed,
};
use marmot_agent::run::{Core, Store};
use marmot_agent::welcome::{WELCOME_FILE, WELCOMED_FILE, Welcome};
use marmot_agent::{EventKey, GroupKey, PubKey, Sending, Token};
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, FilesIn, Harness, MidTurn, Output, Prompt, Refusal,
    Sessions,
};
use marmot_agent_events::TurnId;
use marmot_agent_events::body::{Body, NoticeKind};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const TEXT: &str = "# Welcome\n\nOnly you may prompt me.";

fn owner() -> PubKey {
    PubKey(format!("0e{:062x}", 1))
}

fn agent() -> PubKey {
    PubKey(format!("a9{:062x}", 1))
}

fn someone() -> PubKey {
    PubKey(format!("5e{:062x}", 1))
}

fn chat() -> GroupKey {
    GroupKey(format!("6c{:062x}", 1))
}

/// Who is in the chat, as the stand-in tells it.
#[derive(Clone)]
enum Members {
    /// A two-person chat of the agent and the owner.
    Owners,
    /// A two-person chat of the agent and someone else.
    Someone,
    /// A group of the agent, the owner and someone else.
    Group,
}

struct State {
    members: Members,
    /// Whether MDK cannot say who is in a two-person chat now.
    unsure: bool,
    /// Whether MDK is busy for the agent's words, which it is handed and does not take.
    words_busy: bool,
    /// Whether the agent is in the chat.
    joined: bool,
    /// Whether the owner invited the agent to the chat, which waits while it has not joined.
    invited: bool,
    /// Every send that went, in order.
    sent: Vec<Sending>,
}

/// A stand-in MDK with one chat.
#[derive(Clone)]
struct Mdk(Arc<Mutex<State>>);

impl Mdk {
    fn new(members: Members) -> Self {
        Self(Arc::new(Mutex::new(State {
            members,
            unsure: false,
            words_busy: false,
            joined: true,
            invited: false,
            sent: Vec::new(),
        })))
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.0.lock().unwrap());
    }

    /// The texts of the agent's words that went.
    fn words(&self) -> Vec<String> {
        (self.0.lock().unwrap().sent.iter())
            .filter_map(|s| match s {
                Sending::Words { text, .. } => Some(text.clone()),
                Sending::Item { .. } => None,
            })
            .collect()
    }

    /// What went, as "item" or "words", in order, leaving out the core's liveness status notices
    /// (D-197).
    fn kinds(&self) -> Vec<&'static str> {
        (self.0.lock().unwrap().sent.iter())
            .filter(|s| {
                !matches!(
                    s,
                    Sending::Item { item, .. }
                        if matches!(item.event.body(), Body::Notice(n) if n.kind == NoticeKind::Status)
                )
            })
            .map(|s| match s {
                Sending::Words { .. } => "words",
                Sending::Item { .. } => "item",
            })
            .collect()
    }
}

impl Side for Mdk {
    type Events = mpsc::UnboundedReceiver<Live>;

    fn agent(&self) -> &PubKey {
        static AGENT: std::sync::OnceLock<PubKey> = std::sync::OnceLock::new();
        AGENT.get_or_init(agent)
    }

    async fn next(&self, events: &mut Self::Events) -> Live {
        match events.recv().await {
            Some(live) => live,
            None => std::future::pending().await,
        }
    }

    async fn publish_name(&self, _name: &str, _relays: &[String]) -> Result<(), NotNow> {
        Ok(())
    }

    async fn incoming(&self, _message: Message) -> Result<Option<Incoming>, NotNow> {
        Ok(None)
    }

    fn invitations(&self) -> Vec<(GroupKey, Option<PubKey>)> {
        let state = self.0.lock().unwrap();
        if state.joined || !state.invited {
            return Vec::new();
        }
        vec![(chat(), Some(owner()))]
    }

    async fn decide(&self, _group: &GroupKey, accept: bool) -> bool {
        self.0.lock().unwrap().joined |= accept;
        true
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        if self.0.lock().unwrap().joined {
            Ok(vec![chat()])
        } else {
            Ok(Vec::new())
        }
    }

    fn two_people(&self, _group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        let state = self.0.lock().unwrap();
        if state.unsure {
            return Err(NotNow);
        }
        Ok(match state.members {
            Members::Owners => Some(vec![agent(), owner()]),
            Members::Someone => Some(vec![agent(), someone()]),
            Members::Group => None,
        })
    }

    async fn members(&self, _group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok(Some(match self.0.lock().unwrap().members {
            Members::Owners => vec![agent(), owner()],
            Members::Someone => vec![agent(), someone()],
            Members::Group => vec![agent(), owner(), someone()],
        }))
    }

    fn stored(&self, _group: &GroupKey, _after: i64, _limit: usize) -> Result<Page, NotNow> {
        Ok(Page {
            messages: Vec::new(),
            last: None,
            more: false,
        })
    }

    async fn send(
        &self,
        _group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
        let mut state = self.0.lock().unwrap();
        if state.words_busy && matches!(what, Sending::Words { .. }) {
            return Err(SendFailed::Busy);
        }
        state.sent.push(what.clone());
        Ok(EventKey(token.mdk.clone()))
    }

    async fn send_file(
        &self,
        _group: &GroupKey,
        _file: &Outgoing,
        _turn: Option<&TurnId>,
    ) -> Result<EventKey, FileFailed> {
        Err(FileFailed::Failed)
    }

    /// Nothing the stand-in was busy for was taken.
    fn outcome(&self, _group: &GroupKey, _token: &Token) -> Result<Outcome, NotNow> {
        Ok(Outcome::NotTaken)
    }
}

/// A harness that takes every prompt and emits nothing.
struct Quiet;

impl Driver for Quiet {
    fn harness(&self) -> Harness {
        Harness {
            name: "quiet".into(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: false,
            mid_turn: MidTurn::Queue,
            sessions: Sessions::Core,
            resume: false,
            approvals: false,
            files_in: FilesIn::None,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    async fn prompt(&mut self, _prompt: Prompt) -> Result<(), Refusal> {
        Ok(())
    }

    async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
        Ok(())
    }

    async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
        Ok(())
    }

    async fn next_event(&mut self) -> Option<Output> {
        std::future::pending().await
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

/// The core, running on `mdk`.
struct Running {
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), String>>,
    live: mpsc::UnboundedSender<Live>,
}

impl Running {
    /// Starts the core with the welcome in `folder` as `marmot-agent run` reads it.
    fn start(mdk: &Mdk, folder: &Folder) -> Self {
        Self::start_with(mdk, folder, Welcome::load(folder.agent.path()))
    }

    /// Starts the core with `welcome`, whatever the folder holds.
    fn start_with(mdk: &Mdk, folder: &Folder, welcome: Option<Welcome>) -> Self {
        let settings = format!(
            "home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{}\"\n[connector]\n",
            owner().as_str()
        );
        let mut config = Config::parse(&settings).unwrap();
        config.welcome = welcome;
        let store = Store::new(folder.state.path());
        let core = Core::new(mdk.clone(), Quiet, &config, store).unwrap();
        let (live, events) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let subscribed = Subscribed { events, since: 1 };
        let task = tokio::spawn(core.run(subscribed, async {
            let _ = stopped.await;
        }));
        Self { stop, task, live }
    }

    /// Gives the core time to send and try again: two of its 10 s ticks.
    async fn settle() {
        tokio::time::sleep(Duration::from_secs(25)).await;
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        assert!(self.task.await.unwrap().is_ok(), "the core ends cleanly");
    }
}

// The owner's two-person chat is sent the welcome once, after the session item the core sends a
// chat it joins, as the agent's ordinary words; a restart sends it again neither from the file,
// nor from a welcome read before the first core noted it sent.
#[tokio::test(start_paused = true)]
async fn the_owner_is_welcomed_once_after_the_session_item() {
    let mdk = Mdk::new(Members::Owners);
    let folder = Folder::new();
    let read_before = Welcome::load(folder.agent.path());
    let core = Running::start(&mdk, &folder);
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item", "words"]);
    assert_eq!(mdk.words(), [TEXT.trim()]);
    let sent = mdk.0.lock().unwrap().sent[1].clone();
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
    for members in [Members::Group, Members::Someone] {
        let mdk = Mdk::new(members);
        let folder = Folder::new();
        let core = Running::start(&mdk, &folder);
        Running::settle().await;
        core.stop().await;
        assert_eq!(mdk.kinds(), ["item"], "the session item alone");
        assert!(!folder.welcomed(), "the welcome waits");
    }
}

// MDK cannot say at first who is in the chat: the welcome waits, and the members are read again
// on a tick, which sends it.
#[tokio::test(start_paused = true)]
async fn a_chat_mdk_could_not_tell_is_welcomed_once_it_can() {
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.unsure = true);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(mdk.words().is_empty());
    assert!(!folder.welcomed());
    mdk.set(|s| s.unsure = false);
    Running::settle().await;
    core.stop().await;
    assert_eq!(mdk.kinds(), ["item", "words"]);
    assert!(folder.welcomed());
}

// Someone joins the owner's chat after the welcome was queued and before it went: it is dropped,
// with nothing in its place, whether MDK was never handed it or was, and did not take it.
#[tokio::test(start_paused = true)]
async fn a_welcome_queued_for_a_chat_that_grew_is_dropped() {
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.words_busy = true);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(folder.welcomed(), "queued");
    assert_eq!(mdk.kinds(), ["item"]);
    mdk.set(|s| {
        s.members = Members::Group;
        s.words_busy = false;
    });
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
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.words_busy = true);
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

    mdk.set(|s| s.words_busy = false);
    let older = Running::start_with(&mdk, &folder, None);
    Running::settle().await;
    older.stop().await;
    assert_eq!(mdk.words(), [TEXT.trim()]);
}

// A welcome file that cannot be used is skipped: the owner is sent nothing, and nothing is noted.
#[tokio::test(start_paused = true)]
async fn an_unusable_welcome_file_sends_nothing() {
    let mdk = Mdk::new(Members::Owners);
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
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.joined = false);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    Running::settle().await;
    assert!(mdk.kinds().is_empty(), "in no chat yet");
    assert!(!folder.welcomed());
    mdk.set(|s| s.invited = true);
    core.live.send(Live::Groups).unwrap();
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
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.words_busy = true);
    let folder = Folder::new();
    let core = Running::start(&mdk, &folder);
    tokio::time::sleep(Duration::from_secs(5)).await;
    core.stop().await;
    let outbox = folder.saved()["conversation"]["outbox"].clone();
    assert!(!outbox[0]["tried_at"].is_null(), "handed to MDK: {outbox}");

    mdk.set(|s| {
        s.words_busy = false;
        s.unsure = true;
    });
    let again = Running::start(&mdk, &folder);
    Running::settle().await;
    assert!(mdk.words().is_empty());
    mdk.set(|s| s.unsure = false);
    Running::settle().await;
    again.stop().await;
    assert_eq!(mdk.words(), [TEXT.trim()], "kept, and sent once");
}
