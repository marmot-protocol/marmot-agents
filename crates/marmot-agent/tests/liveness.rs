//! Agent liveness in the owner's two-person chat (D-197, #44):
//!
//! - On start, the core sends one `notice` status item (`kind = "status"`, `state = "done"`,
//!   `liveness.status = "running"`) in the owner's two-person chat alone.
//! - Every 15 minutes (`HEARTBEAT_SECS`), the core edits that same item with a fresh `updated_at`.
//! - On clean shutdown, the core edits that same item to `liveness.status = "stopped"`.
//! - On crash (no clean shutdown), no `stopped` edit is sent, so the last `running` update goes
//!   stale past `heartbeat_secs`; when a new core starts on the same state, it edits the same
//!   status item back to `running`.
//! - Non-owner chats (groups or DMs with someone else) never receive liveness updates, even when
//!   `full_activity = "all"`, and an unsent liveness update is dropped if a third person joins the
//!   owner's two-person chat.
//! - With the update check on (D-210), the status names what has a newer stable release: edited
//!   once when that changes, and never on a check that finds the same, failed, or was off.

use marmot_agent::carrier::Asked;
use marmot_agent::carrier::{self, EDIT_KIND, ITEM_KIND};
use marmot_agent::config::Config;
use marmot_agent::files::Outgoing;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Message, NotNow, Outcome, Page, SendFailed, Side, Subscribed,
};
use marmot_agent::run::{Core, Store};
use marmot_agent::updates::{Failed, Release, Releases};
use marmot_agent::{EventKey, GroupKey, HeardRequest, PubKey, Sending, Token, Where};
use marmot_agent_driver::{
    Answer, Capabilities, Connector, Control, Driver, FilesIn, Harness, MidTurn, Output, Prompt,
    Refusal, Sessions,
};
use marmot_agent_events::body::{Body, Liveness, LivenessStatus, NoticeKind, Update};
use marmot_agent_events::{State, TurnId};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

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

#[derive(Clone)]
enum Members {
    Owners,
    Someone,
    Group,
}

struct MdkState {
    members: Members,
    /// The agent's other chats, each with who is in it.
    others: Vec<(GroupKey, Members)>,
    /// Answers and controls stored in the chat, each read as the one at its place, from 1.
    asked: Vec<HeardRequest>,
    status_busy: bool,
    sent: Vec<(GroupKey, EventKey, Sending)>,
    next_event: u64,
}

impl MdkState {
    fn members_of(&self, group: &GroupKey) -> &Members {
        (self.others.iter().find(|(other, _)| other == group))
            .map_or(&self.members, |(_, members)| members)
    }
}

#[derive(Clone)]
struct Mdk(Arc<Mutex<MdkState>>);

impl Mdk {
    fn new(members: Members) -> Self {
        Self(Arc::new(Mutex::new(MdkState {
            members,
            others: Vec::new(),
            asked: Vec::new(),
            status_busy: false,
            sent: Vec::new(),
            next_event: 0,
        })))
    }

    fn set(&self, change: impl FnOnce(&mut MdkState)) {
        change(&mut self.0.lock().unwrap());
    }

    /// Every status notice sent, with its event id, version, edit target, state, text, and liveness.
    fn statuses(&self) -> Vec<(EventKey, u64, Option<EventKey>, State, String, Liveness)> {
        (self.0.lock().unwrap().sent.iter())
            .filter_map(|(_, event, sending)| {
                let Sending::Item { item, .. } = sending else {
                    return None;
                };
                let Body::Notice(notice) = item.event.body() else {
                    return None;
                };
                if notice.kind != NoticeKind::Status {
                    return None;
                }
                // Validate every status item against MDK's real tag validator.
                let out = carrier::item(item).expect("status item fits in 64 KB");
                match out.kind {
                    ITEM_KIND => {
                        let parsed = cgka_traits::agent_events::validate_agent_item_tags(&out.tags)
                            .expect("MDK accepts first status item");
                        assert_eq!(parsed.item_type, "notice");
                        assert!(!parsed.alerts(), "status notice must never alert");
                    }
                    EDIT_KIND => {
                        let parsed = cgka_traits::agent_events::validate_agent_item_edit_tags(
                            &out.tags_but_target(),
                        )
                        .expect("MDK accepts status edit");
                        assert_eq!(parsed.item_type, "notice");
                        assert!(!parsed.alerts(), "status notice edit must never alert");
                    }
                    other => panic!("unexpected event kind {other}"),
                }
                Some((
                    event.clone(),
                    item.version,
                    item.first.clone(),
                    item.event.header().state,
                    item.event.header().text.clone(),
                    notice
                        .liveness
                        .clone()
                        .expect("status notice carries liveness"),
                ))
            })
            .collect()
    }

    /// What each session item sent to `group` showed the update check as, in order: `None` for
    /// one without that setting.
    fn update_checks(&self, group: &GroupKey) -> Vec<Option<String>> {
        let mut shown = Vec::new();
        for (to, _, sending) in &self.0.lock().unwrap().sent {
            if to == group
                && let Sending::Item { item, .. } = sending
                && let Body::Session(session) = item.event.body()
            {
                let setting = session.settings.iter().find(|s| s.id == "update_check");
                shown.push(setting.and_then(|s| s.value.clone()));
            }
        }
        shown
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

    async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        let at = message.order.expect("stored") as usize - 1;
        let asked = self.0.lock().unwrap().asked[at].clone();
        Ok(Some(Incoming::Asked(asked)))
    }

    fn invitations(&self) -> Vec<(GroupKey, Option<PubKey>)> {
        Vec::new()
    }

    async fn decide(&self, _group: &GroupKey, _accept: bool) -> bool {
        true
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        let mut groups = vec![chat()];
        groups.extend((self.0.lock().unwrap().others.iter()).map(|(other, _)| other.clone()));
        Ok(groups)
    }

    fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok(match self.0.lock().unwrap().members_of(group) {
            Members::Owners => Some(vec![agent(), owner()]),
            Members::Someone => Some(vec![agent(), someone()]),
            Members::Group => None,
        })
    }

    async fn members(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok(Some(match self.0.lock().unwrap().members_of(group) {
            Members::Owners => vec![agent(), owner()],
            Members::Someone => vec![agent(), someone()],
            Members::Group => vec![agent(), owner(), someone()],
        }))
    }

    fn stored(&self, group: &GroupKey, after: i64, _limit: usize) -> Result<Page, NotNow> {
        let stored = if *group == chat() {
            self.0.lock().unwrap().asked.len() as i64
        } else {
            0
        };
        let messages: Vec<Message> = ((after.max(0) + 1)..=stored)
            .map(|order| Message {
                group: group.clone(),
                event: EventKey(format!("{order:064x}")),
                sender: owner(),
                sender_name: None,
                kind: 1202,
                content: String::new(),
                tags: Vec::new(),
                recorded_at: 1000,
                received_at: 1000,
                order: Some(order),
                source_epoch: None,
            })
            .collect();
        let last = messages.last().and_then(|m| m.order);
        Ok(Page {
            messages,
            last,
            more: false,
        })
    }

    async fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        _token: &Token,
    ) -> Result<EventKey, SendFailed> {
        let mut state = self.0.lock().unwrap();
        if state.status_busy
            && matches!(
                what,
                Sending::Item { item, .. }
                    if matches!(item.event.body(), Body::Notice(n) if n.kind == NoticeKind::Status)
            )
        {
            return Err(SendFailed::Busy);
        }
        state.next_event += 1;
        let event = EventKey(format!("{:064x}", state.next_event));
        (state.sent).push((group.clone(), event.clone(), what.clone()));
        Ok(event)
    }

    async fn send_file(
        &self,
        _group: &GroupKey,
        _file: &Outgoing,
        _turn: Option<&TurnId>,
    ) -> Result<EventKey, FileFailed> {
        Err(FileFailed::Failed)
    }

    fn outcome(&self, _group: &GroupKey, _token: &Token) -> Result<Outcome, NotNow> {
        Ok(Outcome::NotTaken)
    }
}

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

/// A harness that exits immediately, simulating a crash-looping driver (D-180, #44).
struct Dying;

impl Driver for Dying {
    fn harness(&self) -> Harness {
        Quiet.harness()
    }

    fn capabilities(&self) -> Capabilities {
        Quiet.capabilities()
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
        None
    }
}

/// A connector on the socket, as its hello names it, that does nothing else.
struct Connected(Connector);

impl Driver for Connected {
    fn harness(&self) -> Harness {
        Quiet.harness()
    }

    fn capabilities(&self) -> Capabilities {
        Quiet.capabilities()
    }

    fn connector(&self) -> Option<Connector> {
        Some(self.0.clone())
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

/// A stand-in for GitHub's list of releases, in one page, or failing; it counts the pages asked
/// for. No test reaches the network.
#[derive(Clone, Default)]
struct Listed {
    releases: Arc<Mutex<Option<Vec<Release>>>>,
    asked: Arc<AtomicUsize>,
    /// While set and not yet opened, each page waits for it.
    gate: Option<tokio::sync::watch::Receiver<bool>>,
}

impl Listed {
    /// Lists `tags`, each a release candidate when GitHub is to mark it so.
    fn of(tags: &[(&str, bool)]) -> Self {
        let releases = (tags.iter())
            .map(|(tag, prerelease)| Release {
                tag_name: (*tag).into(),
                prerelease: *prerelease,
                draft: false,
            })
            .collect();
        Self {
            releases: Arc::new(Mutex::new(Some(releases))),
            asked: Arc::default(),
            gate: None,
        }
    }

    /// Fails every request, as with no network.
    fn failing() -> Self {
        Self::default()
    }

    fn asked(&self) -> usize {
        self.asked.load(SeqCst)
    }
}

impl Releases for Listed {
    fn page(
        &self,
        _page: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Release>, Failed>> + Send + '_>> {
        self.asked.fetch_add(1, SeqCst);
        let listed = self.releases.lock().unwrap().clone();
        let gate = self.gate.clone();
        Box::pin(async move {
            if let Some(mut gate) = gate {
                let _ = gate.wait_for(|open| *open).await;
            }
            listed.ok_or(Failed::Network)
        })
    }
}

struct Running {
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl Running {
    fn start(mdk: &Mdk, state: &std::path::Path, full_activity_all: bool) -> Self {
        Self::start_with(mdk, state, full_activity_all, Quiet)
    }

    fn start_with<D: Driver + 'static>(
        mdk: &Mdk,
        state: &std::path::Path,
        full_activity_all: bool,
        driver: D,
    ) -> Self {
        let extra = if full_activity_all {
            "full_activity = \"all\"\n"
        } else {
            ""
        };
        Self::checking(mdk, state, extra, driver, &Listed::default())
    }

    /// A core with `extra` in its settings, listing releases from `releases`.
    fn checking<D: Driver + 'static>(
        mdk: &Mdk,
        state: &std::path::Path,
        extra: &str,
        driver: D,
        releases: &Listed,
    ) -> Self {
        let settings = format!(
            "home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{}\"\n{extra}[connector]\n",
            owner().as_str()
        );
        let config = Config::parse(&settings).unwrap();
        let store = Store::new(state);
        let core = Core::new(mdk.clone(), driver, &config, store)
            .unwrap()
            .checking_releases(Arc::new(releases.clone()));
        let (_live, events) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let subscribed = Subscribed { events, since: 1 };
        let task = tokio::spawn(core.run(subscribed, async {
            let _ = stopped.await;
            tokio::time::Instant::now()
        }));
        Self { stop, task }
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        assert!(self.task.await.unwrap().is_ok(), "the core ends cleanly");
    }

    async fn crash(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

// Contract (D-197): in the owner's two-person chat, the core sends one status item after the
// 60-second start grace period (`running`), edits that same item every 15 minutes on its
// heartbeat, and edits it to `stopped` on clean shutdown.
#[tokio::test(start_paused = true)]
async fn the_owner_chat_receives_start_heartbeat_and_clean_shutdown_liveness() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);

    // Nothing is sent during the 60-second start grace period.
    tokio::time::sleep(Duration::from_secs(50)).await;
    assert!(
        mdk.statuses().is_empty(),
        "no Running status before start grace period"
    );

    // Once the 60-second start grace period elapses, v1 goes out as Running.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let at_start = mdk.statuses();
    assert_eq!(at_start.len(), 1, "one status item after start grace");
    let (first_event, v1, target1, state1, text1, live1) = &at_start[0];
    assert_eq!(*v1, 1);
    assert_eq!(*target1, None);
    assert_eq!(*state1, State::Done);
    assert_eq!(text1, "Running");
    assert_eq!(live1.status, LivenessStatus::Running);
    assert_eq!(live1.heartbeat_secs, 900);

    // Advance past one 15-minute heartbeat (900 s) + one 10 s tick: v2 edits the same item.
    tokio::time::sleep(Duration::from_secs(910)).await;
    let after_hb = mdk.statuses();
    assert_eq!(after_hb.len(), 2, "heartbeat edits the status item");
    let (_, v2, target2, state2, text2, live2) = &after_hb[1];
    assert_eq!(*v2, 2);
    assert_eq!(target2.as_ref(), Some(first_event));
    assert_eq!(*state2, State::Done);
    assert_eq!(text2, "Running");
    assert_eq!(live2.status, LivenessStatus::Running);
    assert_eq!(live2.heartbeat_secs, 900);
    assert!(live2.updated_at >= live1.updated_at);

    // Clean shutdown edits the same item to Stopped.
    core.stop().await;
    let after_stop = mdk.statuses();
    assert_eq!(after_stop.len(), 3, "clean shutdown edits the status item");
    let (_, v3, target3, state3, text3, live3) = &after_stop[2];
    assert_eq!(*v3, 3);
    assert_eq!(target3.as_ref(), Some(first_event));
    assert_eq!(*state3, State::Done);
    assert_eq!(text3, "Stopped");
    assert_eq!(live3.status, LivenessStatus::Stopped);
    assert_eq!(live3.heartbeat_secs, 900);
    assert!(live3.updated_at >= live2.updated_at);
}

// Contract (D-197): a crash sends no `stopped` edit, leaving the last `running` status to go
// stale past `heartbeat_secs`; restarting and staying up past the start grace period edits the
// same item back to `running`.
#[tokio::test(start_paused = true)]
async fn a_crash_leaves_the_running_status_stale_and_a_restart_edits_the_same_item() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    let at_start = mdk.statuses();
    assert_eq!(at_start.len(), 1);
    let (first_event, _, _, _, _, live1) = at_start[0].clone();

    // Crash (abort without clean shutdown): no stopped edit is sent.
    core.crash().await;
    assert_eq!(mdk.statuses().len(), 1, "crash sends no stopped edit");
    assert_eq!(mdk.statuses()[0].5.status, LivenessStatus::Running);

    // Time passes beyond one heartbeat: nothing is sent while crashed.
    tokio::time::sleep(Duration::from_secs(live1.heartbeat_secs + 60)).await;
    assert_eq!(mdk.statuses().len(), 1, "nothing sent while crashed");

    // Restart on the same state store: after the start grace period, edits the SAME status item
    // (v2) with fresh Running.
    let restarted = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    let after_restart = mdk.statuses();
    assert_eq!(after_restart.len(), 2);
    let (_, v2, target2, _, text2, live2) = &after_restart[1];
    assert_eq!(*v2, 2);
    assert_eq!(target2.as_ref(), Some(&first_event));
    assert_eq!(text2, "Running");
    assert_eq!(live2.status, LivenessStatus::Running);
    assert!(live2.updated_at >= live1.updated_at);

    restarted.stop().await;
    let after_stop = mdk.statuses();
    assert_eq!(after_stop.len(), 3);
    assert_eq!(after_stop[2].1, 3);
    assert_eq!(after_stop[2].2.as_ref(), Some(&first_event));
    assert_eq!(after_stop[2].5.status, LivenessStatus::Stopped);
}

// Contract (D-197): a harness that fails on every start never survives the start grace period,
// sends zero status updates across repeated restarts, and leaves any earlier status to go stale
// so the owner's app shows it as offline rather than "Running" forever.
#[tokio::test(start_paused = true)]
async fn a_crash_looping_driver_does_not_flood_the_owners_chat() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    for _ in 0..5 {
        let core = Running::start_with(&mdk, state.path(), false, Dying);
        assert!(core.task.await.unwrap().is_ok());
    }
    assert!(
        mdk.statuses().is_empty(),
        "a driver that dies before the start grace period sends no Running or Stopped status"
    );
}

// Contract (D-197): when a heartbeat is skipped because an earlier status update is still queued,
// the heartbeat timer is not pushed forward a full interval, so a fresh heartbeat goes out
// promptly once the pending send drains.
#[tokio::test(start_paused = true)]
async fn a_skipped_heartbeat_retries_promptly_after_pending_delivery_drains() {
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.status_busy = true);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);

    // Hold v1 (queued at 60 s) in the outbox past the next 15-minute heartbeat (960 s) so that
    // heartbeat is coalesced.
    tokio::time::sleep(Duration::from_secs(980)).await;
    assert!(mdk.statuses().is_empty(), "v1 still held while MDK is busy");

    // Release delivery: v1 drains, and on the next tick a fresh v2 heartbeat goes out promptly
    // instead of waiting another 15 minutes.
    mdk.set(|s| s.status_busy = false);
    tokio::time::sleep(Duration::from_secs(25)).await;
    let statuses = mdk.statuses();
    assert_eq!(
        statuses.len(),
        2,
        "v1 drained and a fresh v2 heartbeat followed promptly"
    );
    assert_eq!(statuses[0].1, 1);
    assert_eq!(statuses[1].1, 2);
    assert_eq!(statuses[1].2.as_ref(), Some(&statuses[0].0));
    assert_eq!(statuses[1].5.status, LivenessStatus::Running);
    core.stop().await;
}

// Contract (D-197): non-owner chats (a 3-person group with the owner, or a 2-person DM with
// someone else) never receive liveness status items, even when `full_activity = "all"`.
#[tokio::test(start_paused = true)]
async fn non_owner_chats_never_receive_liveness_even_with_full_activity_all() {
    for members in [Members::Group, Members::Someone] {
        let mdk = Mdk::new(members);
        let state = tempfile::tempdir().unwrap();
        let core = Running::start(&mdk, state.path(), true);
        tokio::time::sleep(Duration::from_secs(980)).await;
        core.stop().await;
        assert!(
            mdk.statuses().is_empty(),
            "non-owner chat must never receive liveness"
        );
    }
}

// Contract (D-197): if a third person joins the owner's two-person chat while a status update is
// queued, that unsent update is dropped and no later heartbeat or shutdown status is sent there.
#[tokio::test(start_paused = true)]
async fn a_status_update_is_dropped_if_someone_joins_the_owners_chat() {
    let mdk = Mdk::new(Members::Owners);
    mdk.set(|s| s.status_busy = true);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    assert!(mdk.statuses().is_empty(), "held while MDK is busy");

    // A third person joins before MDK takes the status item.
    mdk.set(|s| {
        s.members = Members::Group;
        s.status_busy = false;
    });
    tokio::time::sleep(Duration::from_secs(920)).await;
    core.stop().await;
    assert!(
        mdk.statuses().is_empty(),
        "status dropped once chat is no longer the owner's two-person chat"
    );
}

// ------------------------------------------------------------------ the update check (D-210)

/// The settings that turn the update check on.
const CHECK_ON: &str = "update_check = true\n";

/// The core's own version, which a release is newer than or not.
const CORE: &str = env!("CARGO_PKG_VERSION");

/// The owner's `set` of the update check to `value`, in [`chat`].
fn set_check(value: &str) -> HeardRequest {
    HeardRequest {
        chat: Where {
            group: chat(),
            name: None,
            direct: true,
            members: 2,
        },
        event: EventKey(format!("{:064x}", 0xfeed)),
        author: owner(),
        author_name: String::new(),
        age_secs: 0,
        target: None,
        asked: Ok(Asked::Set {
            setting: "update_check".into(),
            value: value.into(),
        }),
    }
}

/// How the core's status names a newer release of `name`.
fn update(name: &str, running: &str, newest: &str) -> Update {
    Update {
        name: name.into(),
        running: running.into(),
        newest: newest.into(),
    }
}

// Contract (D-210): the update check is off unless the owner turns it on, and off the core makes
// no request at all, however long it runs, and its status names no update. Catches a check made
// by default, which would tell GitHub that this machine runs an agent.
#[tokio::test(start_paused = true)]
async fn the_update_check_makes_no_request_while_off() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[("v99.0.0", false)]);
    let core = Running::checking(&mdk, state.path(), "", Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(3 * 24 * 60 * 60)).await;
    core.stop().await;
    assert_eq!(releases.asked(), 0, "no request while off");
    assert!(mdk.statuses().iter().all(|s| s.5.updates.is_empty()));
}

// Contract (D-210): with the check on, shortly after start the status is edited once to name the
// newest stable release of the core, by its tag in the text and with both versions in its body;
// a release candidate, however much newer, is not it. A restart, whose check finds the same, edits
// nothing more: the status already shows it, and the restart's check waits out the hour since the
// last. Turned off, the status names no update again and nothing is asked. Catches a status edited
// on every check, a prerelease shown on the stable channel, and an update shown after the check
// is off.
#[tokio::test(start_paused = true)]
async fn a_newer_core_release_is_shown_once_and_not_again_after_a_restart() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[
        ("v999.0.0-rc.1", true),
        ("claude-code-v99.0.0", false),
        ("v99.0.0", false),
        ("v0.0.1", false),
    ]);
    let core = Running::checking(&mdk, state.path(), CHECK_ON, Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(65)).await;
    let first = mdk.statuses();
    assert_eq!(first.len(), 1);
    assert_eq!(
        (first[0].4.as_str(), first[0].5.updates.len()),
        ("Running", 0)
    );
    assert_eq!(releases.asked(), 0, "nothing asked before two minutes");

    tokio::time::sleep(Duration::from_secs(70)).await;
    assert_eq!(releases.asked(), 1);
    let shown = mdk.statuses();
    assert_eq!(shown.len(), 2, "one edit for the newer release");
    let (_, version, target, _, text, liveness) = &shown[1];
    assert_eq!((*version, target.as_ref()), (2, Some(&shown[0].0)));
    assert_eq!(text, "Running · v99.0.0 available");
    assert_eq!(liveness.updates, [update("marmot-agent", CORE, "99.0.0")]);
    core.stop().await;
    assert_eq!(
        mdk.statuses().last().unwrap().4,
        "Stopped · v99.0.0 available"
    );

    let restarted = Running::checking(&mdk, state.path(), CHECK_ON, Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(3595)).await;
    let before = mdk.statuses().len();
    assert_eq!(releases.asked(), 1, "no second request within the hour");
    tokio::time::sleep(Duration::from_secs(55)).await;
    assert_eq!(releases.asked(), 2, "asked again once the hour is past");
    assert_eq!(
        mdk.statuses().len(),
        before,
        "the same release edits nothing"
    );
    restarted.stop().await;
    let since_restart = &mdk.statuses()[3..];
    assert!(since_restart.iter().all(|s| s.5.updates.len() == 1));

    let off = Running::checking(&mdk, state.path(), "", Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(2 * 24 * 60 * 60)).await;
    off.stop().await;
    assert_eq!(releases.asked(), 2, "nothing asked once off");
    let last = mdk.statuses().last().unwrap().clone();
    assert_eq!((last.4.as_str(), last.5.updates.len()), ("Stopped", 0));
}

// Contract (D-210): the connector on the socket is checked against its own release tags, by the
// version its hello gave, and the status names it when it is behind, even when the core is not.
// Catches a connector compared with the core's releases, or not checked at all.
#[tokio::test(start_paused = true)]
async fn a_connectors_newer_release_is_shown() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[("claude-code-v0.5.0", false), ("v0.0.1", false)]);
    let connector = Connected(Connector {
        name: "marmot-agent-claude-code".into(),
        version: "0.1.0".into(),
    });
    let core = Running::checking(&mdk, state.path(), CHECK_ON, connector, &releases);
    tokio::time::sleep(Duration::from_secs(135)).await;
    core.stop().await;
    let shown = mdk.statuses();
    let (_, _, _, _, text, liveness) = &shown[1];
    assert_eq!(text, "Running · claude-code-v0.5.0 available");
    assert_eq!(
        liveness.updates,
        [update("marmot-agent-claude-code", "0.1.0", "0.5.0")]
    );
}

// Contract (D-210): a check that fails changes nothing: no edit of the status, and the next try
// a day later, not sooner. Catches a failure that clears or edits the status, and a fast retry.
#[tokio::test(start_paused = true)]
async fn a_failed_check_changes_nothing_and_waits_a_day() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::failing();
    let core = Running::checking(&mdk, state.path(), CHECK_ON, Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(135)).await;
    assert_eq!(releases.asked(), 1);
    assert_eq!(mdk.statuses().len(), 1, "no edit for a failure");
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60 - 30)).await;
    assert_eq!(releases.asked(), 1, "no retry within the day");
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(releases.asked(), 2);
    core.stop().await;
    assert!(mdk.statuses().iter().all(|s| s.5.updates.is_empty()));
}

// Contract (D-210, D-199): with no owner's two-person chat to report in, the check, though on,
// asks nothing, and no other chat is sent a status or an update, a group with the owner in it
// included. Catches an update reported where others can see it, and a request made for nothing.
#[tokio::test(start_paused = true)]
async fn the_update_check_reports_in_the_owners_chat_alone() {
    for members in [Members::Group, Members::Someone] {
        let mdk = Mdk::new(members);
        let state = tempfile::tempdir().unwrap();
        let releases = Listed::of(&[("v99.0.0", false)]);
        let core = Running::checking(&mdk, state.path(), CHECK_ON, Quiet, &releases);
        tokio::time::sleep(Duration::from_secs(2 * 24 * 60 * 60)).await;
        core.stop().await;
        assert_eq!(releases.asked(), 0);
        assert!(mdk.statuses().is_empty());
    }
}

// Contract (D-210): the owner turning the check off from their chat stops a check under way at
// once, before the `set` is settled: no later page is asked for, and what the check found is not
// shown. Catches a check that runs on until the next tick, asking GitHub after the owner said no.
#[tokio::test(start_paused = true)]
async fn turning_the_check_off_stops_one_under_way() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let full_page: Vec<(String, bool)> = (1..=100)
        .map(|n| (format!("v99.0.0-rc.{n}"), true))
        .chain([("v99.0.0".to_string(), false)])
        .collect();
    let tags: Vec<(&str, bool)> = full_page.iter().map(|(t, p)| (t.as_str(), *p)).collect();
    let (open, gate) = tokio::sync::watch::channel(false);
    let releases = Listed {
        gate: Some(gate),
        ..Listed::of(&tags[1..])
    };
    let core = Running::checking(&mdk, state.path(), CHECK_ON, Quiet, &releases);
    tokio::time::sleep(Duration::from_secs(125)).await;
    assert_eq!(
        releases.asked(),
        1,
        "the first page is asked for, and waits"
    );

    // The owner turns it off; the next tick reads the `set`.
    mdk.set(|s| s.asked.push(set_check("off")));
    tokio::time::sleep(Duration::from_secs(11)).await;
    open.send(true).unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
    core.stop().await;
    assert_eq!(
        releases.asked(),
        1,
        "no page after the check was turned off"
    );
    assert!(mdk.statuses().iter().all(|s| s.5.updates.is_empty()));
}

// Contract (D-210): the update check is one setting for the whole agent, so when the owner has
// several two-person chats with it, each shows a change made in one, by the core's next tick. Who
// is in them is read again for that: one that someone has just joined, which MDK has not announced
// yet, is not sent the owner's setting. Regression: the other chats left at the old value, which
// followed only because each received message had the core look at every chat (#469), or edited by
// who was in them before.
#[tokio::test(start_paused = true)]
async fn the_update_check_set_in_one_of_the_owners_chats_shows_in_the_others() {
    let mdk = Mdk::new(Members::Owners);
    let [other, joined] = [2, 3].map(|n| GroupKey(format!("6c{n:062x}")));
    mdk.set(|s| {
        s.others = vec![
            (other.clone(), Members::Owners),
            (joined.clone(), Members::Owners),
        ]
    });
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    mdk.set(|s| {
        s.others[1].1 = Members::Group;
        s.asked.push(set_check("on"));
    });
    tokio::time::sleep(Duration::from_secs(20)).await;
    core.stop().await;
    let [before, on] = ["default", "on"].map(|value| Some(value.to_string()));
    assert_eq!(mdk.update_checks(&chat()), [before.clone(), on.clone()]);
    assert_eq!(mdk.update_checks(&other), [before.clone(), on]);
    assert_eq!(mdk.update_checks(&joined), [before, None]);
}
