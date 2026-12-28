//! Agent liveness in the owner's two-person chat (D-197, #44):
//!
//! - On start, the core sends one `notice` status item (`kind = "status"`, `state = "done"`,
//!   `liveness.status = "running"`) in the owner's two-person chat alone.
//! - Every 15 minutes (`HEARTBEAT_SECS`), the core edits that same item with a fresh `updated_at`.
//! - On clean shutdown, the core edits that same item to `liveness.status = "stopped"`. An agent
//!   that has no core by then says so too (#542).
//! - On crash (no clean shutdown), no `stopped` edit is sent, so the last `running` update goes
//!   stale past `heartbeat_secs`; when a new core starts on the same state, it edits the same
//!   status item back to `running`.
//! - Non-owner chats (groups or DMs with someone else) never receive liveness updates, even when
//!   `full_activity = "all"`, and an unsent liveness update is dropped if a third person joins the
//!   owner's two-person chat.
//! - With the update check on (D-210), the status names what has a newer stable release: edited
//!   once when that changes, and never on a check that finds the same, failed, or was off.

mod common;

use common::Running;
use common::driver::{Scripted, plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner, someone};
use common::state_file::store_in;
use marmot_agent::carrier::{self, Asked, EDIT_KIND, ITEM_KIND};
use marmot_agent::marmot::Live;
use marmot_agent::run::{Core, say_stopped};
use marmot_agent::stop::LIMIT;
use marmot_agent::updates::{Failed, Release, Releases};
use marmot_agent::{EventKey, GroupKey, Sending};
use marmot_agent_driver::Connector;
use marmot_agent_events::State;
use marmot_agent_events::body::{Body, Liveness, LivenessStatus, NoticeKind, Update};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The one chat of most tests.
fn chat() -> GroupKey {
    group(1)
}

impl Mdk {
    /// Every status notice sent, with its event id, version, edit target, state, text, and liveness.
    fn statuses(&self) -> Vec<(EventKey, u64, Option<EventKey>, State, String, Liveness)> {
        (self.sent().iter())
            .filter_map(|sent| {
                let Sending::Item { item, .. } = &sent.what else {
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
                    sent.event.clone(),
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
        for sent in self.sent() {
            if sent.group == *group
                && let Sending::Item { item, .. } = &sent.what
                && let Body::Session(session) = item.event.body()
            {
                let setting = session.settings.iter().find(|s| s.id == "update_check");
                shown.push(setting.and_then(|s| s.value.clone()));
            }
        }
        shown
    }
}

/// MDK is busy for each status, which it is handed and does not take.
fn status_busy(call: &Call) -> Goes {
    match call {
        Call::Send(_, Sending::Item { item, .. }) if matches!(item.event.body(), Body::Notice(n) if n.kind == NoticeKind::Status) => {
            Goes::NotNow
        }
        _ => Goes::Well,
    }
}

/// A harness that says nothing.
fn quiet() -> Scripted {
    scripted("quiet", plain()).0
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

impl Running {
    fn start(mdk: &Mdk, state: &Path, full_activity_all: bool) -> Self {
        let extra = if full_activity_all {
            "full_activity = \"all\"\n"
        } else {
            ""
        };
        Self::checking(mdk, state, extra, quiet(), &Listed::default())
    }

    /// A core with `extra` in its settings, listing releases from `releases`.
    fn checking(mdk: &Mdk, state: &Path, extra: &str, driver: Scripted, releases: &Listed) -> Self {
        let core = Core::new(mdk.clone(), driver, &config(extra), store_in(state))
            .unwrap()
            .checking_releases(Arc::new(releases.clone()));
        Self::of(core, mdk.subscribe(1))
    }
}

// Contract (D-197): in the owner's two-person chat, the core sends one status item after the
// 60-second start grace period (`running`), edits that same item every 15 minutes on its
// heartbeat, and edits it to `stopped` on clean shutdown.
#[tokio::test(start_paused = true)]
async fn the_owner_chat_receives_start_heartbeat_and_clean_shutdown_liveness() {
    let mdk = Mdk::with(&[owner()]);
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
    let mdk = Mdk::with(&[owner()]);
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

/// What the program does last when it is asked to stop now, for the agent whose state is in
/// `state`. It is done in the time a stop may take (D-220).
async fn stopped_with_no_core(mdk: &Mdk, state: &Path) {
    let asked = tokio::time::Instant::now();
    let (config, store) = (config(CHECK_ON), store_in(state));
    let saying = say_stopped(mdk.clone(), &config, store, async move { asked });
    assert_eq!(tokio::time::timeout(LIMIT, saying).await, Ok(Ok(())));
}

// Contract (D-199, #542): an agent that has no core when it is stopped, as its connector went
// first, says "Stopped" where a chat still shows it as running. That is an edit of the status which
// changes nothing else, so it goes on naming the harness and the connector's newer release. Said
// once, it is not said again. A chat that never showed the agent as running is told nothing, and
// neither is any when nobody stopped the agent, as when its harness failed. Catches a stop that is
// not said, one said twice, a status that starts with "Stopped", and a failure said to be a stop.
#[tokio::test(start_paused = true)]
async fn an_agent_with_no_core_says_stopped_once_where_it_showed_as_running() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[("claude-code-v0.5.0", false)]);
    let start = || {
        let connector = quiet().connected(Connector {
            name: "marmot-agent-claude-code".into(),
            version: "0.1.0".into(),
        });
        Running::checking(&mdk, state.path(), CHECK_ON, connector, &releases)
    };
    let core = start();
    tokio::time::sleep(Duration::from_secs(50)).await;
    core.crash().await;
    stopped_with_no_core(&mdk, state.path()).await;
    assert!(mdk.statuses().is_empty(), "it never showed as running");

    let core = start();
    tokio::time::sleep(Duration::from_secs(135)).await;
    core.crash().await;
    let running = mdk.statuses();
    let (first, before) = (&running[0].0, running.last().unwrap());
    assert_eq!(before.4, "Running · claude-code-v0.5.0 available");
    let (settings, store) = (config(CHECK_ON), store_in(state.path()));
    let failed = say_stopped(mdk.clone(), &settings, store, std::future::pending()).await;
    assert_eq!(failed, Ok(()));
    assert_eq!(mdk.statuses().len(), running.len(), "nobody stopped it");
    stopped_with_no_core(&mdk, state.path()).await;
    stopped_with_no_core(&mdk, state.path()).await;
    let said = &mdk.statuses()[running.len()..];
    let [(_, version, target, _, text, liveness)] = said else {
        panic!("said once: {said:?}");
    };
    assert_eq!((*version, target.as_ref()), (before.1 + 1, Some(first)));
    assert_eq!(text, "Stopped · claude-code-v0.5.0 available");
    assert_eq!(liveness.status, LivenessStatus::Stopped);
    assert_eq!(liveness.updates, before.5.updates);
    let sent = mdk.sent();
    let Some(Sending::Item { item, .. }) = sent.last().map(|sent| &sent.what) else {
        panic!("the status is sent last");
    };
    assert_eq!(item.event.header().harness, "quiet");
}

// Contract (#542, D-220): MDK that does not answer when it is handed the "Stopped" of an agent with
// no core holds the stop up no longer than the stop may take, and the next core sends it. Catches a
// stop that waits for MDK until the service manager kills it.
#[tokio::test(start_paused = true)]
async fn an_agent_with_no_core_stops_in_time_while_mdk_does_not_answer() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    core.crash().await;
    mdk.goes(|call| match status_busy(call) {
        Goes::NotNow => Goes::Never,
        goes => goes,
    });
    stopped_with_no_core(&mdk, state.path()).await;
    assert_eq!(mdk.statuses().len(), 1, "only that it runs");
    mdk.recovers();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(mdk.statuses().last().unwrap().4, "Stopped");
    core.crash().await;
}

// Contract (#542): MDK can give a chat a new group while the agent has no core (`ReInit`). The chat
// is told of the stop there, as a core that starts sends there what is left. Catches a send to the
// group that is gone, which is lost.
#[tokio::test(start_paused = true)]
async fn an_agent_with_no_core_says_stopped_in_the_chats_new_group() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    core.crash().await;
    mdk.joins(&group(2), &[owner()]);
    mdk.moves(&chat(), &group(2));
    stopped_with_no_core(&mdk, state.path()).await;
    assert_eq!(mdk.statuses().last().unwrap().4, "Stopped");
    assert_eq!(mdk.sent().last().unwrap().group, group(2));
}

// Contract (D-197): a harness that fails on every start never survives the start grace period,
// sends zero status updates across repeated restarts, and leaves any earlier status to go stale
// so the owner's app shows it as offline rather than "Running" forever.
#[tokio::test(start_paused = true)]
async fn a_crash_looping_driver_does_not_flood_the_owners_chat() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    for _ in 0..5 {
        let (dying, harness) = scripted("dying", plain());
        harness.end();
        let core = Running::checking(&mdk, state.path(), "", dying, &Listed::default());
        assert!(core.ended().await.is_ok());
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
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(status_busy);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);

    // Hold v1 (queued at 60 s) in the outbox past the next 15-minute heartbeat (960 s) so that
    // heartbeat is coalesced.
    tokio::time::sleep(Duration::from_secs(980)).await;
    assert!(mdk.statuses().is_empty(), "v1 still held while MDK is busy");

    // Release delivery: v1 drains, and on the next tick a fresh v2 heartbeat goes out promptly
    // instead of waiting another 15 minutes.
    mdk.recovers();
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
    for others in [vec![owner(), someone()], vec![someone()]] {
        let mdk = Mdk::with(&others);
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
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(status_busy);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(65)).await;
    assert!(mdk.statuses().is_empty(), "held while MDK is busy");

    // A third person joins before MDK takes the status item.
    mdk.joins(&chat(), &[owner(), someone()]);
    mdk.recovers();
    tokio::time::sleep(Duration::from_secs(920)).await;
    core.stop().await;
    assert!(
        mdk.statuses().is_empty(),
        "status dropped once chat is no longer the owner's two-person chat"
    );
}

// Contract (D-197): the core rests once an update that waited to be tried again is dropped, as
// someone joined the chat: nothing is left to try there. Catches a core whose loop still wakes for
// that try, which is due from then on: it goes round without end, and keeps a processor busy, until
// something else is queued for the chat. Its turns are counted, as the clock stands still meanwhile.
#[tokio::test(start_paused = true)]
async fn a_core_rests_after_an_update_that_waited_is_dropped() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(59)).await;
    let [asked, turns] = [(); 2].map(|()| Arc::new(AtomicUsize::new(0)));
    let (asks, turn) = (asked.clone(), turns.clone());
    mdk.goes(move |call| match call {
        // MDK says once more who is in the chat, as the update is queued, and then cannot.
        Call::TwoPeople(_) if asks.fetch_add(1, SeqCst) > 0 => Goes::NotNow,
        Call::Next => {
            turn.fetch_add(1, SeqCst);
            Goes::Well
        }
        _ => Goes::Well,
    });
    tokio::time::sleep(Duration::from_millis(1_050)).await;
    assert_eq!(asked.load(SeqCst), 2, "the update waits for its next try");
    // Before that, the owner writes with someone else in the chat.
    mdk.joins(&chat(), &[owner(), someone()]);
    mdk.announce(Live::Message(mdk.owner_writes(&chat(), "hello", 1000)));
    tokio::time::sleep(Duration::from_millis(10)).await;

    turns.store(0, SeqCst);
    tokio::time::advance(Duration::from_millis(100)).await;
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(turns.load(SeqCst) < 10, "the core's loop goes round");
    core.stop().await;
    assert!(mdk.statuses().is_empty());
}

// ------------------------------------------------------------------ the update check (D-210)

/// The settings that turn the update check on.
const CHECK_ON: &str = "update_check = true\n";

/// The core's own version, which a release is newer than or not.
const CORE: &str = env!("CARGO_PKG_VERSION");

/// The owner's `set` of the update check to `value`.
fn set_check(value: &str) -> Asked {
    Asked::Set {
        setting: "update_check".into(),
        value: value.into(),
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
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[("v99.0.0", false)]);
    let core = Running::checking(&mdk, state.path(), "", quiet(), &releases);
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
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[
        ("v999.0.0-rc.1", true),
        ("claude-code-v99.0.0", false),
        ("v99.0.0", false),
        ("v0.0.1", false),
    ]);
    let core = Running::checking(&mdk, state.path(), CHECK_ON, quiet(), &releases);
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

    let restarted = Running::checking(&mdk, state.path(), CHECK_ON, quiet(), &releases);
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

    let off = Running::checking(&mdk, state.path(), "", quiet(), &releases);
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
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::of(&[("claude-code-v0.5.0", false), ("v0.0.1", false)]);
    let connector = quiet().connected(Connector {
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
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let releases = Listed::failing();
    let core = Running::checking(&mdk, state.path(), CHECK_ON, quiet(), &releases);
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
    for others in [vec![owner(), someone()], vec![someone()]] {
        let mdk = Mdk::with(&others);
        let state = tempfile::tempdir().unwrap();
        let releases = Listed::of(&[("v99.0.0", false)]);
        let core = Running::checking(&mdk, state.path(), CHECK_ON, quiet(), &releases);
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
    let mdk = Mdk::with(&[owner()]);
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
    let core = Running::checking(&mdk, state.path(), CHECK_ON, quiet(), &releases);
    tokio::time::sleep(Duration::from_secs(125)).await;
    assert_eq!(
        releases.asked(),
        1,
        "the first page is asked for, and waits"
    );

    // The owner turns it off; the next tick reads the `set`.
    mdk.owner_asks(&chat(), None, &set_check("off"), 1000);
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
    let mdk = Mdk::with(&[owner()]);
    let [other, joined] = [2, 3].map(group);
    mdk.joins(&other, &[owner()]);
    mdk.joins(&joined, &[owner()]);
    let state = tempfile::tempdir().unwrap();
    let core = Running::start(&mdk, state.path(), false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    mdk.joins(&joined, &[owner(), someone()]);
    mdk.owner_asks(&chat(), None, &set_check("on"), 1000);
    tokio::time::sleep(Duration::from_secs(20)).await;
    core.stop().await;
    let [before, on] = ["default", "on"].map(|value| Some(value.to_string()));
    assert_eq!(mdk.update_checks(&chat()), [before.clone(), on.clone()]);
    assert_eq!(mdk.update_checks(&other), [before.clone(), on]);
    assert_eq!(mdk.update_checks(&joined), [before, None]);
}
