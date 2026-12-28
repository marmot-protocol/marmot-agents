//! A chat that MDK moves to a new group (`ReInit`) which the core knows already. MDK saves the new
//! group before it says that it took the place of the old one. A core that looks in between takes
//! the new group for a chat of its own, and sends it what each new chat is sent: a session item that
//! says that no session has started (D-175), and in the owner's two-person chat a status notice
//! (D-199). After the move they are the newest of their kind in the chat, which apps go by, so the
//! chat goes on in them.
//!
//! MDK is a stand-in here, so what it says and when is the test's to choose; the real core runs on
//! it. The chat is looked at as an app shows it (`docs/design/event-carrier.md`).

mod common;

use common::Running;
use common::driver::{Handed, Script, Takes, plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner, someone};
use common::state_file::store_in;
use marmot_agent::carrier::Asked;
use marmot_agent::marmot::{Live, Side};
use marmot_agent::run::{Core, say_stopped};
use marmot_agent::{EventKey, GroupKey, PubKey, Sending};
use marmot_agent_driver::{Action, Control, Emitted};
use marmot_agent_events::body::{self, Body, Holders, LivenessStatus, Setting};
use marmot_agent_events::{AgentEvent, Header, State};
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::Instant;

/// The group the chat is in first.
fn old() -> GroupKey {
    group(1)
}

/// The group that takes its place.
fn new() -> GroupKey {
    group(2)
}

/// Someone the owner lets prompt.
fn friend() -> PubKey {
    PubKey(format!("fe{:062x}", 1))
}

/// An item as an app shows it: where its first event is, at its highest version.
struct Row {
    group: GroupKey,
    first: EventKey,
    version: u64,
    shows: AgentEvent,
}

impl Mdk {
    /// The agent is in `groups` with `others` from now on, and the core hears of it.
    async fn puts(&self, groups: &[GroupKey], others: &[PubKey]) {
        for group in groups {
            self.joins(group, others);
        }
        self.tells().await;
    }

    /// Nothing goes wrong any more, and the new group takes the place of the old one. Gives how many
    /// events the agent had sent by then.
    fn moves_chat(&self) -> usize {
        self.recovers();
        self.moves(&old(), &new());
        self.sent().len()
    }

    /// Tells the core that something about its groups changed, and lets it go on.
    async fn tells(&self) {
        self.announce(Live::Groups);
        goes_on().await;
    }

    /// The owner sends the first prompt in the old group, and the chat's session starts.
    async fn session_starts(&self) {
        self.owner_writes(&old(), "hello", 1000);
        goes_on().await;
        let shown = |(row, _): &(Row, _)| row.shows.header().session == Some(SESSION.into());
        assert!(self.sessions().iter().any(shown));
    }

    /// The items of the chat as an app shows them, in order: MDK gives what was sent in the old
    /// group before what was sent in the new one.
    fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        for sent in self.sent() {
            let Sending::Item { item, .. } = sent.what else {
                panic!("the agent says nothing here");
            };
            if let Some(first) = item.first {
                let row = rows.iter_mut().find(|row| row.first == first);
                let row = row.expect("an edit names an item of the chat");
                if item.version > row.version {
                    (row.version, row.shows) = (item.version, item.event);
                }
            } else {
                rows.push(Row {
                    group: sent.group,
                    first: sent.event,
                    version: item.version,
                    shows: item.event,
                });
            }
        }
        rows.sort_by_key(|row| row.group != old());
        rows
    }

    /// The session items of the chat, in order.
    fn sessions(&self) -> Vec<(Row, body::Session)> {
        let sessions = self.rows().into_iter().filter_map(|row| {
            let Body::Session(session) = row.shows.body() else {
                return None;
            };
            let session = session.clone();
            Some((row, session))
        });
        sessions.collect()
    }

    /// The status notices of the chat, in order: where each is, and what it says of the agent.
    fn statuses(&self) -> Vec<(GroupKey, LivenessStatus)> {
        let statuses = self.rows().into_iter().filter_map(|row| {
            let Body::Notice(notice) = row.shows.body() else {
                return None;
            };
            let status = notice.liveness.as_ref()?.status;
            Some((row.group, status))
        });
        statuses.collect()
    }

    /// How many requests what the agent sent settles.
    fn settled(&self) -> usize {
        let settles = self.sent().into_iter().map(|sent| match sent.what {
            Sending::Item { item, .. } => item.settles.len(),
            Sending::Words { settles, .. } => settles.len(),
        });
        settles.sum()
    }
}

/// MDK cannot say who is in `group`, so nothing is handed to it for that group.
fn unsure(group: GroupKey) -> impl FnMut(&Call) -> Goes {
    move |call| match call {
        Call::TwoPeople(of) if **of == group => Goes::NotNow,
        _ => Goes::Well,
    }
}

/// MDK is too busy to take a send for any of `groups`.
fn busy(groups: Vec<GroupKey>) -> impl FnMut(&Call) -> Goes {
    move |call| match call {
        Call::Send(to, _) if groups.contains(to) => Goes::NotNow,
        _ => Goes::Well,
    }
}

/// MDK takes the next send to the old group, and the core does not hear of it: the answer is lost, and
/// then nothing is handed to MDK for that group.
fn unheard() -> impl FnMut(&Call) -> Goes {
    let mut lost = false;
    move |call| match call {
        Call::Send(to, _) if **to == old() && !lost => {
            lost = true;
            Goes::Lost
        }
        Call::TwoPeople(of) if **of == old() && lost => Goes::NotNow,
        _ => Goes::Well,
    }
}

/// Starts the core on `mdk` with its state in `state`, and lets it do what a start does. Its harness
/// has one session, with a model to set and an action of its own, which it shows for each prompt,
/// and again for each new session it is asked for.
async fn start(mdk: &Mdk, state: &TempDir) -> (Running, Script) {
    let (driver, harness) = scripted("one-session", plain());
    let shows = harness.clone();
    let driver = driver.takes(move |handed| {
        let (chat, settles) = match handed {
            Handed::Prompt(prompt) => (&prompt.chat, Vec::new()),
            Handed::Control(Control {
                request,
                action: Action::NewSession { chat, .. },
                ..
            }) => (chat, vec![request.clone()]),
            _ => return Takes::Now,
        };
        shows.emit(Emitted {
            event: session(),
            chat: Some(chat.id.clone()),
            prompts: Vec::new(),
            settles,
        });
        Takes::Now
    });
    let settings = format!(
        "answers = \"every_message\"\nprompt = {{ people = [\"{}\"] }}\n",
        friend().as_str()
    );
    let store = store_in(state.path());
    let core = Core::new(mdk.clone(), driver, &config(&settings), store).unwrap();
    let core = Running::of(core, mdk.subscribe(1));
    goes_on().await;
    (core, harness)
}

/// The one session of the harness.
const SESSION: &str = "s-1";

/// What the harness shows of it.
fn session() -> AgentEvent {
    let header = Header {
        session: Some(SESSION.into()),
        seq: 1,
        ..Header::new("one-session", "session", State::Running, "Session", "")
    };
    let body = Body::Session(body::Session {
        harness_version: "1.0.0".into(),
        settings: vec![Setting {
            id: "model".into(),
            label: "Model".into(),
            value: Some("large".into()),
            options: None,
            option_labels: Default::default(),
            approve: false,
            owner_only: false,
        }],
        actions: vec![body::Action {
            id: "compact".into(),
            label: "Compact".into(),
            description: None,
        }],
        ..body::Session::default()
    });
    AgentEvent::new(header, body, None).unwrap()
}

/// Lets the core go on past one of its ticks, on which it reads what was stored.
async fn goes_on() {
    tokio::time::sleep(Duration::from_secs(11)).await;
}

/// Lets a core that has just started go on past its first minute, in which it does not say that it
/// runs.
async fn a_minute_goes_by() {
    tokio::time::sleep(Duration::from_secs(70)).await;
}

/// Who may prompt in the chat, as `session` shows it.
fn may_prompt(session: &body::Session) -> Vec<PubKey> {
    match &session.rights.as_ref().unwrap().prompt {
        Holders::Members(people) => people.iter().cloned().map(PubKey).collect(),
        other => panic!("{other:?}"),
    }
}

// The newest session item of a chat is its current session's (D-175), also after a move to a group
// the core had taken for a chat of its own: there a person sees the session's settings and
// actions, and starts a new session from it. It takes one edit of the item the group had, and no
// further row. Catches that item left as the newest: it names no session, so an app shows none of
// this until the next session starts. Also an edit that apps pass over, as its version is not the
// highest there. And a session's item taken for one that is still to come, and so the newest, as the
// core has not heard yet that it went out in the old group.
#[tokio::test(start_paused = true)]
async fn after_a_move_the_newest_session_item_is_the_chats_session() {
    for (restarts, heard) in [(false, true), (true, true), (false, false)] {
        let mdk = Mdk::with(&[owner(), someone()]);
        let state = tempfile::tempdir().unwrap();
        let (core, harness) = start(&mdk, &state).await;
        // MDK has the new group, and does not say yet what it is.
        mdk.puts(&[new()], &[owner(), someone()]).await;
        // The item it is sent is edited before the session starts, so it is versions ahead.
        mdk.puts(&[old(), new()], &[owner(), someone(), friend()])
            .await;
        if !heard {
            mdk.goes(unheard());
        }
        mdk.session_starts().await;
        let before = mdk.sessions();
        assert_eq!(before.last().unwrap().0.shows.header().session, None);

        let running = if restarts {
            core.stop().await;
            None
        } else {
            Some((core, harness))
        };
        let sent = mdk.moves_chat();
        let (core, harness) = if let Some(running) = running {
            mdk.tells().await;
            running
        } else {
            start(&mdk, &state).await
        };

        let (row, session) = mdk.sessions().pop().unwrap();
        assert_eq!(row.shows.header().session, Some(SESSION.into()));
        assert!(session.settings.iter().any(|s| s.id == "model"));
        assert!(session.actions.iter().any(|a| a.id == "compact"));
        assert_eq!(row.group, new());
        assert_eq!(mdk.sessions().len(), before.len(), "no further row");
        assert_eq!(mdk.sent().len(), sent + 1, "one edit");

        mdk.owner_asks(&new(), Some(&row.first), &Asked::NewSession, 1000);
        goes_on().await;
        let [Control { action, .. }] = &harness.controls()[..] else {
            panic!("the harness is asked for one new session");
        };
        let ends = Some(SESSION.into());
        assert!(matches!(action, Action::NewSession { session, .. } if *session == ends));
        core.stop().await;
    }
}

// A chat with no session yet has one of the core's own items in the new group, and the core goes on
// with that one (D-175): it shows it when someone who may prompt joins (D-176). So it does if the one
// in the old group still waited, or went out with the core not told yet, or if there is none, as MDK
// could not say who is in that group, whether or not the core has read anything there.
// Catches a second one sent on the move, one in the old group edited instead, which no app goes by,
// and a core that fails on the move.
#[tokio::test(start_paused = true)]
async fn a_chat_with_no_session_goes_on_with_one_item_of_the_cores_own() {
    for old_item in ["sent", "waits", "unheard", "none", "none, after a request"] {
        let mdk = Mdk::with(&[owner(), someone()]);
        let state = tempfile::tempdir().unwrap();
        match old_item {
            "waits" => mdk.goes(unsure(old())),
            "unheard" => mdk.goes(unheard()),
            "none" | "none, after a request" => mdk.goes(|call| match call {
                Call::Members(of) if **of == old() => Goes::NotNow,
                _ => Goes::Well,
            }),
            _ => {}
        }
        let (core, _) = start(&mdk, &state).await;
        if old_item == "none, after a request" {
            mdk.owner_asks(&old(), None, &Asked::Interrupt, 1000);
        }
        mdk.puts(&[new()], &[owner(), someone()]).await;
        mdk.moves_chat();
        mdk.tells().await;

        mdk.puts(&[new()], &[owner(), someone(), friend()]).await;

        let sessions = mdk.sessions();
        let in_new = sessions.iter().filter(|(row, _)| row.group == new());
        assert_eq!(in_new.count(), 1, "{old_item}");
        let (_, newest) = sessions.last().unwrap();
        assert_eq!(may_prompt(newest), [owner(), friend()], "{old_item}");
        core.stop().await;
    }
}

// One of the core's own items that MDK was never handed is not sent after the move: the chat has
// its session's item, which stays the newest. Catches a chat with a session told that none has
// started.
#[tokio::test(start_paused = true)]
async fn an_item_of_the_cores_own_that_mdk_never_got_is_not_sent_after_a_move() {
    let mdk = Mdk::with(&[owner(), someone()]);
    let state = tempfile::tempdir().unwrap();
    let (core, _) = start(&mdk, &state).await;
    mdk.session_starts().await;
    // The core cannot send in the new group for a while.
    mdk.goes(unsure(new()));
    mdk.puts(&[new()], &[owner(), someone()]).await;

    let sent = mdk.moves_chat();
    mdk.tells().await;

    assert_eq!(mdk.sent().len(), sent);
    core.stop().await;
}

// A chat that MDK moves all at once is never taken for a new one, whichever list of the groups the
// move comes before: nothing is sent. Catches the core asking which groups were replaced by one
// list, and sending what each new chat is sent by a later one.
#[tokio::test(start_paused = true)]
async fn a_chat_that_moves_between_two_looks_at_the_groups_is_sent_nothing() {
    for lists in 0..=6 {
        let mdk = Mdk::with(&[owner(), someone()]);
        let state = tempfile::tempdir().unwrap();
        let (core, _) = start(&mdk, &state).await;
        mdk.session_starts().await;
        let sent = mdk.sent().len();

        let (moves, mut listed) = (mdk.clone(), 0);
        mdk.goes(move |call| {
            if matches!(call, Call::Groups) {
                if listed == lists {
                    moves.joins(&new(), &[owner(), someone()]);
                    moves.moves(&old(), &new());
                }
                listed += 1;
            }
            Goes::Well
        });
        mdk.tells().await;
        mdk.tells().await;

        mdk.recovers();
        assert_eq!(mdk.groups(), Ok(vec![new()]));
        assert_eq!(mdk.sent().len(), sent, "moved after {lists} more lists");
        core.stop().await;
    }
}

// What MDK was handed before the move is tried again as it was, whichever item took over its place
// since: MDK takes nothing else under its token, and the chat would be told that something could
// not be delivered. Here MDK took an edit of the chat's session item and the first event of the
// core's own one, and the answers to both were lost.
#[tokio::test(start_paused = true)]
async fn what_mdk_was_handed_before_a_move_is_tried_again_as_it_was() {
    let mdk = Mdk::with(&[owner(), someone()]);
    let state = tempfile::tempdir().unwrap();
    let (core, _) = start(&mdk, &state).await;
    mdk.session_starts().await;
    let before = mdk.sent().len();
    mdk.goes(|call| match call {
        Call::Send(..) => Goes::Lost,
        _ => Goes::Well,
    });
    mdk.joins(&old(), &[owner(), someone(), friend()]);
    mdk.joins(&new(), &[owner(), someone(), friend()]);
    mdk.announce(Live::Groups);
    // The core tries a send again after a tenth of a second.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let sent = mdk.moves_chat();
    assert_eq!(sent, before + 2);
    mdk.tells().await;

    assert_eq!(mdk.sent().len(), sent + 1, "neither again, and one edit");
    let (row, _) = mdk.sessions().pop().unwrap();
    assert_eq!(row.group, new());
    assert_eq!(row.shows.header().session, Some(SESSION.into()));
    core.stop().await;
}

// A session's item that is still to come as the chat moves is the newest once it is out, and its
// later versions edit it: whether MDK was handed its first event and was busy, or never was, and
// whatever else was still to come. Catches the item taking an older place, below one that comes
// out later: the newest then says that no session has started, or is never edited again.
#[tokio::test(start_paused = true)]
async fn a_session_whose_item_is_still_to_come_is_the_newest_after_a_move() {
    for (handed, new_first) in [(true, true), (true, false), (false, true)] {
        let mdk = Mdk::with(&[owner(), someone()]);
        let state = tempfile::tempdir().unwrap();
        if !handed {
            // The old group has not even been sent the core's own item.
            mdk.goes(unsure(old()));
        }
        let (core, _) = start(&mdk, &state).await;
        if new_first {
            mdk.puts(&[new()], &[owner(), someone()]).await;
        }
        if handed {
            mdk.goes(busy(vec![old(), new()]));
        }
        mdk.owner_writes(&old(), "hello", 1000);
        goes_on().await;
        if !new_first {
            mdk.puts(&[new()], &[owner(), someone()]).await;
        }

        mdk.moves_chat();
        mdk.tells().await;
        mdk.puts(&[new()], &[owner(), someone(), friend()]).await;

        let (row, newest) = mdk.sessions().pop().unwrap();
        assert_eq!(row.shows.header().session, Some(SESSION.into()));
        assert_eq!(may_prompt(&newest), [owner(), friend()]);
        core.stop().await;
    }
}

// What waits behind an item that is still to come as the chat moves goes out too. Here MDK is busy
// with the core's own item, and someone who may prompt joins. Catches the rights from before that
// shown in the newest item, with nothing to put them right.
#[tokio::test(start_paused = true)]
async fn what_waits_behind_an_item_still_to_come_goes_out_after_a_move() {
    let mdk = Mdk::with(&[owner(), someone()]);
    let state = tempfile::tempdir().unwrap();
    mdk.goes(busy(vec![old()]));
    let (core, _) = start(&mdk, &state).await;
    mdk.puts(&[old(), new()], &[owner(), someone(), friend()])
        .await;

    mdk.moves_chat();
    mdk.tells().await;

    let (_, newest) = mdk.sessions().pop().unwrap();
    assert_eq!(may_prompt(&newest), [owner(), friend()]);
    core.stop().await;
}

// A request is settled, once, also when MDK was never handed what settles it before the move. What
// else it was never handed of either session item is dropped: the one edit of the move shows it all.
// Catches a request that stays open in the app for good, and edits of an item nobody goes by.
#[tokio::test(start_paused = true)]
async fn a_request_answered_as_its_chat_moves_is_settled_once() {
    let mdk = Mdk::with(&[owner(), someone()]);
    let state = tempfile::tempdir().unwrap();
    let (core, _) = start(&mdk, &state).await;
    mdk.session_starts().await;
    let (row, _) = mdk.sessions().pop().unwrap();
    mdk.puts(&[new()], &[owner(), someone()]).await;
    // The core cannot send in either group for a while.
    mdk.goes(|call| match call {
        Call::TwoPeople(_) => Goes::NotNow,
        _ => Goes::Well,
    });
    mdk.puts(&[old(), new()], &[owner(), someone(), friend()])
        .await;
    mdk.owner_asks(&old(), Some(&row.first), &Asked::NewSession, 1000);
    goes_on().await;
    assert_eq!(mdk.settled(), 0);

    let sent = mdk.moves_chat();
    mdk.tells().await;

    assert_eq!(mdk.settled(), 1);
    assert_eq!(mdk.sent().len(), sent + 2, "what settles it, and one edit");
    core.stop().await;
}

// In the owner's two-person chat, the newest status notice says whether the core runs (D-199),
// also after a move to a group with a notice of its own that says "Stopped": the core goes on with
// that one. So it does if that group has a session of its own, which the chat then goes on with,
// and if the old group was sent no notice: MDK could not read it, or was busy with what came
// before. So it does too if the core was not told yet that the one in the old group went out. Nothing
// more is sent of the notice in the old group, not even what MDK was too busy for.
// Catches the core editing that one from then on, so the agent seems stopped for good, and a
// further notice.
#[tokio::test(start_paused = true)]
async fn after_a_move_the_newest_status_says_that_the_agent_runs() {
    let [running, stopped] = [LivenessStatus::Running, LivenessStatus::Stopped];
    for case in [
        "both are told of the stop",
        "the new group has a session",
        "the old group cannot be read",
        "MDK is busy for the old group",
        "MDK is busy for the old group at the stop",
        "the core does not hear that the old group was told",
    ] {
        let mdk = Mdk::with(&[owner()]);
        let state = tempfile::tempdir().unwrap();
        match case {
            "the old group cannot be read" => mdk.goes(unsure(old())),
            "MDK is busy for the old group" => mdk.goes(busy(vec![old()])),
            _ => {}
        }
        let (core, _) = start(&mdk, &state).await;
        mdk.puts(&[new()], &[owner()]).await;
        match case {
            "the new group has a session" => {
                mdk.owner_writes(&new(), "hello", 1000);
            }
            "the core does not hear that the old group was told" => mdk.goes(unheard()),
            _ => {}
        }
        a_minute_goes_by().await;
        if case == "MDK is busy for the old group at the stop" {
            mdk.goes(busy(vec![old()]));
        }
        core.stop().await;
        let mut statuses = match case {
            "the old group cannot be read" | "MDK is busy for the old group" => Vec::new(),
            "MDK is busy for the old group at the stop"
            | "the core does not hear that the old group was told" => vec![(old(), running)],
            _ => vec![(old(), stopped)],
        };
        statuses.push((new(), stopped));
        assert_eq!(mdk.statuses(), statuses, "{case}");

        mdk.moves_chat();
        let (core, _) = start(&mdk, &state).await;
        assert_eq!(mdk.statuses(), statuses, "{case}");
        a_minute_goes_by().await;

        statuses.last_mut().unwrap().1 = running;
        assert_eq!(mdk.statuses(), statuses, "{case}");
        core.stop().await;
    }
}

// An agent that has no core when it is stopped says so in the newest status notice too, if that one
// shows it as running (D-199). It is the one that counts, whatever the notice in the old group says:
// that may have been told of an earlier stop which the new group was not. Catches a stop that is said
// in the old group's notice, or not at all, so the agent goes on seeming to run.
#[tokio::test(start_paused = true)]
async fn after_a_move_the_newest_status_says_that_an_agent_with_no_core_stopped() {
    let [running, stopped] = [LivenessStatus::Running, LivenessStatus::Stopped];
    for old_shows in [running, stopped] {
        let mdk = Mdk::with(&[owner()]);
        let state = tempfile::tempdir().unwrap();
        let (core, _) = start(&mdk, &state).await;
        mdk.puts(&[new()], &[owner()]).await;
        a_minute_goes_by().await;
        if old_shows == stopped {
            mdk.goes(unsure(new()));
            core.stop().await;
        } else {
            core.crash().await;
        }
        assert_eq!(mdk.statuses(), [(old(), old_shows), (new(), running)]);

        mdk.moves_chat();
        let (config, store) = (config(""), store_in(state.path()));
        let asked = Instant::now();
        let said = say_stopped(mdk.clone(), &config, store, async move { asked }).await;

        assert_eq!(said, Ok(()));
        assert_eq!(mdk.statuses(), [(old(), old_shows), (new(), stopped)]);
    }
}
