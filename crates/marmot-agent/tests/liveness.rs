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

use marmot_agent::carrier::{self, EDIT_KIND, ITEM_KIND};
use marmot_agent::config::Config;
use marmot_agent::files::Outgoing;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Message, NotNow, Outcome, Page, SendFailed, Side, Subscribed,
};
use marmot_agent::run::{Core, Store};
use marmot_agent::{EventKey, GroupKey, PubKey, Sending, Token};
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, FilesIn, Harness, MidTurn, Output, Prompt, Refusal,
    Sessions,
};
use marmot_agent_events::body::{Body, Liveness, LivenessStatus, NoticeKind};
use marmot_agent_events::{State, TurnId};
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
    status_busy: bool,
    sent: Vec<(EventKey, Sending)>,
    next_event: u64,
}

#[derive(Clone)]
struct Mdk(Arc<Mutex<MdkState>>);

impl Mdk {
    fn new(members: Members) -> Self {
        Self(Arc::new(Mutex::new(MdkState {
            members,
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
            .filter_map(|(event, sending)| {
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
                    notice.liveness.expect("status notice carries liveness"),
                ))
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
        Vec::new()
    }

    async fn decide(&self, _group: &GroupKey, _accept: bool) -> bool {
        true
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        Ok(vec![chat()])
    }

    fn two_people(&self, _group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok(match self.0.lock().unwrap().members {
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
        state.sent.push((event.clone(), what.clone()));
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
        let settings = format!(
            "home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{}\"\n{extra}[connector]\n",
            owner().as_str()
        );
        let config = Config::parse(&settings).unwrap();
        let store = Store::new(state);
        let core = Core::new(mdk.clone(), driver, &config, store).unwrap();
        let (_live, events) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let subscribed = Subscribed { events, since: 1 };
        let task = tokio::spawn(core.run(subscribed, async {
            let _ = stopped.await;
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

// Contract (D-197): in the owner's two-person chat, the core sends one status item on start
// (`running`), edits that same item every 15 minutes on its heartbeat, and edits it to `stopped`
// on clean shutdown.
#[tokio::test(start_paused = true)]
async fn the_owner_chat_receives_start_heartbeat_and_clean_shutdown_liveness() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);

    // Startup sends v1: Running.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let at_start = mdk.statuses();
    assert_eq!(at_start.len(), 1, "one status item at start");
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
// stale past `heartbeat_secs`; restarting after it has gone stale edits the same item back to
// `running`.
#[tokio::test(start_paused = true)]
async fn a_crash_leaves_the_running_status_stale_and_a_restart_edits_the_same_item() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let at_start = mdk.statuses();
    assert_eq!(at_start.len(), 1);
    let (first_event, _, _, _, _, live1) = at_start[0].clone();

    // Crash (abort without clean shutdown): no stopped edit is sent.
    core.crash().await;
    assert_eq!(mdk.statuses().len(), 1, "crash sends no stopped edit");
    assert_eq!(mdk.statuses()[0].5.status, LivenessStatus::Running);

    // Simulate > heartbeat_secs of wall-clock downtime in the persisted status item.
    let path = state.path().join("marmot-agent-state.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let stale_ts = live1.updated_at.saturating_sub(live1.heartbeat_secs + 60);
    for item in saved["conversation"]["items"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        if item["last"]["type"] == "notice" && item["last"]["body"]["kind"] == "status" {
            item["last"]["body"]["liveness"]["updated_at"] = serde_json::json!(stale_ts);
        }
    }
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

    // Restart on the same state store: edits the SAME status item (v2) with fresh Running.
    let restarted = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(5)).await;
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

// Contract (D-197): a driver exiting is not a clean shutdown (no `stopped` edit), and rapid
// restarts within `heartbeat_secs` skip redundant `running` edits so a crash-looping harness
// never floods the owner's chat.
#[tokio::test(start_paused = true)]
async fn a_crash_looping_driver_does_not_flood_the_owners_chat() {
    let mdk = Mdk::new(Members::Owners);
    let state = tempfile::tempdir().unwrap();
    for _ in 0..5 {
        let core = Running::start_with(&mdk, state.path(), false, Dying);
        assert!(core.task.await.unwrap().is_ok());
    }
    let statuses = mdk.statuses();
    assert_eq!(
        statuses.len(),
        1,
        "only the first start sends Running; driver exits send no Stopped and rapid restarts skip duplicate Running"
    );
    assert_eq!(statuses[0].5.status, LivenessStatus::Running);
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

    // Hold v1 in the outbox past the first 15-minute heartbeat so the heartbeat is coalesced.
    tokio::time::sleep(Duration::from_secs(920)).await;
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
        tokio::time::sleep(Duration::from_secs(920)).await;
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
    tokio::time::sleep(Duration::from_secs(5)).await;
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
