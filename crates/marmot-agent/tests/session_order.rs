//! A person sees a session's settings, changes them and starts the next session from the newest
//! session item of the chat (D-030, D-175). MDK orders a chat by the second each event was made in,
//! a whole one, then by its `seq`, and then by its id, which is random. The first item of a session
//! has `seq` 1, and so has the item of the core's own that says that no session has started. So a
//! session item goes out at least a second after the one before it (S17).
//!
//! MDK is a stand-in here, on a paused clock, so when it took what is there to see; the real core
//! runs on it.

mod common;

use common::Running;
use common::driver::{Handed, Takes, plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner};
use common::state_file::store_in;
use marmot_agent::carrier::Asked;
use marmot_agent::marmot::Live;
use marmot_agent::run::Core;
use marmot_agent::{GroupKey, Sending};
use marmot_agent_events::body::{Body, Message, Session};
use marmot_agent_events::{AgentEvent, Header, SessionId, State};
use std::cmp::Reverse;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::{Instant, sleep, sleep_until};

/// The owner's chat with the agent.
fn chat() -> GroupKey {
    group(1)
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

impl Mdk {
    /// The owner sends a prompt, and the core hears of it.
    fn prompts(&self) {
        let message = self.owner_writes(&chat(), "hello", 1000);
        self.announce(Live::Message(message));
    }

    /// The session that the chat's newest session item names, as an app finds it, if a second began
    /// at `start`. Of two items with the same second and `seq` either can be the newest: here it is
    /// the one that was sent first.
    fn newest_session(&self, start: Instant) -> Option<SessionId> {
        let sent = self.sent().into_iter().enumerate();
        let items = sent.filter_map(|(n, sent)| match sent.what {
            Sending::Item { item, .. }
                if item.first.is_none() && matches!(item.event.body(), Body::Session(_)) =>
            {
                let header = item.event.header();
                let place = ((sent.at - start).as_secs(), header.seq, Reverse(n));
                Some((place, header.session.clone()))
            }
            _ => None,
        });
        items.max_by_key(|(place, _)| *place)?.1
    }

    /// What the agent sent, in order, each with how long after `start` MDK took it: a session item by
    /// its session, and the agent's words.
    fn took(&self, start: Instant) -> Vec<(Duration, String)> {
        let sent = self.sent().into_iter().map(|sent| {
            let what = match sent.what {
                Sending::Item { item, .. } => {
                    let session = item.event.header().session.as_ref();
                    let session = session.map_or("no session", |session| session.as_str());
                    let edited = if item.first.is_some() { " edited" } else { "" };
                    format!("{session}{edited}")
                }
                Sending::Words { text, .. } => text,
            };
            (sent.at - start, what)
        });
        sent.collect()
    }
}

/// Starts the core on `mdk` with its state in `state`. Its harness has a new session for each prompt,
/// `s-1` for the first: it shows the session, says something in it and shows the session once more.
fn start(mdk: &Mdk, state: &TempDir) -> Running {
    let (driver, harness) = scripted("harness", plain());
    let mut sessions = 0;
    let driver = driver.takes(move |handed| {
        if let Handed::Prompt(prompt) = handed {
            sessions += 1;
            let id = format!("s-{sessions}");
            let shows = |seq, item: &str, state, body| {
                let header = Header {
                    session: Some(id.as_str().into()),
                    seq,
                    ..Header::new("harness", &format!("{id}/{item}"), state, item, item)
                };
                harness.show(
                    &prompt.chat.id,
                    AgentEvent::new(header, body, None).unwrap(),
                );
            };
            let session = |version: &str| {
                Body::Session(Session {
                    harness_version: version.into(),
                    ..Session::default()
                })
            };
            shows(1, "session", State::Running, session("1"));
            shows(2, "words", State::Done, Body::Message(Message::default()));
            shows(3, "session", State::Running, session("2"));
        }
        Takes::Now
    });
    let store = store_in(state.path());
    let core = Core::new(mdk.clone(), driver, &config(""), store).unwrap();
    Running::of(core, mdk.subscribe(1))
}

/// Runs the core on `mdk`, and has the owner send a prompt at each of `times`, in milliseconds since
/// the start: one at 0 waits already as the agent joins. Gives the core and the start.
async fn prompted(mdk: &Mdk, state: &TempDir, times: &[u64]) -> (Running, Instant) {
    let began = Instant::now();
    let core = start(mdk, state);
    for at in times {
        // The core has not run yet at 0.
        if *at > 0 {
            sleep_until(began + ms(*at)).await;
        }
        mdk.prompts();
    }
    (core, began)
}

// The newest session item of a chat is that of its session, however soon the session starts after
// the agent joined or after the session before it. Catches an item that goes out in the same second
// as the one before: an app then finds either of them the newest, and can go on showing that no
// session has started, or the settings of a session that is over.
#[tokio::test(start_paused = true)]
async fn the_newest_session_item_of_a_chat_is_its_sessions() {
    for times in [
        &[0][..],
        &[300],
        &[999],
        &[0, 0, 0],
        &[5000, 5300],
        &[5000, 5999],
    ] {
        let mdk = Mdk::with(&[owner()]);
        let state = tempfile::tempdir().unwrap();
        let (core, began) = prompted(&mdk, &state, times).await;
        sleep(ms(5000)).await;
        let session = format!("s-{}", times.len());
        assert_eq!(mdk.newest_session(began), Some(session.into()), "{times:?}");
        core.stop().await;
    }
}

// Only the first event of a session item waits, and only until a second has passed since that of
// the one before it: what is queued behind it goes out right after it, in order, and nothing waits
// when the two are a second apart. Catches a core that goes on waiting a second for each, or that
// holds back an edit.
#[tokio::test(start_paused = true)]
async fn a_session_item_waits_no_longer_than_a_second() {
    for (shown, out) in [(0, 1000), (999, 1000), (1000, 1000), (5000, 5000)] {
        let mdk = Mdk::with(&[owner()]);
        let state = tempfile::tempdir().unwrap();
        let (core, began) = prompted(&mdk, &state, &[shown]).await;
        sleep(ms(5000)).await;
        let sent = [
            (0, "no session"),
            (out, "s-1"),
            (out, "words"),
            (out, "s-1 edited"),
        ];
        assert_eq!(
            mdk.took(began),
            sent.map(|(at, what)| (ms(at), what.into()))
        );
        core.stop().await;
    }
}

// The same holds when MDK says of each send only that it has it queued, and that it went once it is
// asked again, 10 ms later: the second counts from then. Catches a core that does not count from such
// an item, one that lets the item wait for itself, and one that counts from whatever went out last.
#[tokio::test(start_paused = true)]
async fn a_session_item_that_mdk_queues_does_not_wait_for_itself() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    mdk.goes(|call| match call {
        Call::Send(..) => Goes::Queued,
        _ => Goes::Well,
    });
    let (core, began) = prompted(&mdk, &state, &[0, 1500]).await;
    sleep(ms(5000)).await;
    let sent = [
        (0, "no session"),
        (1010, "s-1"),
        (1020, "words"),
        (1030, "s-1 edited"),
        (2020, "s-2"),
        (2030, "words"),
        (2040, "s-2 edited"),
    ];
    assert_eq!(
        mdk.took(began),
        sent.map(|(at, what)| (ms(at), what.into()))
    );
    core.stop().await;
}

// It waits as well after an item that MDK took with the answer lost. Someone can name that item
// before the core tries it again: the core then asks MDK what became of it (S16). Catches a core that
// counts only from an answer to the send.
#[tokio::test(start_paused = true)]
async fn a_session_item_waits_also_after_one_whose_answer_was_lost() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let mut lost = true;
    mdk.goes(move |call| match call {
        Call::Send(..) if std::mem::take(&mut lost) => Goes::Lost,
        _ => Goes::Well,
    });
    let (core, began) = prompted(&mdk, &state, &[0]).await;
    sleep(ms(50)).await;
    let shown = mdk.sent().remove(0).event;
    let asks = mdk.owner_asks(&chat(), Some(&shown), &Asked::Interrupt, 1000);
    mdk.announce(Live::Message(asks));
    sleep(ms(5000)).await;
    assert_eq!(mdk.took(began)[1], (ms(1100), "s-1".into()));
    core.stop().await;
}

// And after an item that MDK put in the chat's new group, as it moved the chat (`ReInit`) with the core
// not told yet: the core learns that the item went as it hears of the move. Catches a move that takes
// note of the item alone, and not of when it went.
#[tokio::test(start_paused = true)]
async fn a_session_item_waits_also_after_one_sent_as_the_chat_moved() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let (moving, mut moved) = (mdk.clone(), false);
    mdk.goes(move |call| match call {
        // The core asks this right before it sends its first item.
        Call::TwoPeople(_) if !std::mem::replace(&mut moved, true) => {
            moving.joins(&group(2), &[owner()]);
            moving.moves(&chat(), &group(2));
            Goes::Well
        }
        Call::Send(..) => Goes::Queued,
        _ => Goes::Well,
    });
    let (core, began) = prompted(&mdk, &state, &[0]).await;
    sleep(ms(5000)).await;
    assert!(mdk.sent().iter().all(|sent| sent.group == group(2)));
    assert_eq!(mdk.took(began)[1], (ms(1000), "s-1".into()));
    core.stop().await;
}

// The wait is no failed try: when MDK is then busy, the item is tried again as soon as after any
// first failure. Catches the second taken for the length of a wait that is doubled.
#[tokio::test(start_paused = true)]
async fn a_session_item_that_waited_is_tried_again_soon() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let mut busy = true;
    mdk.goes(move |call| match call {
        Call::Send(_, Sending::Item { item, .. })
            if item.event.header().session.is_some() && std::mem::take(&mut busy) =>
        {
            Goes::NotNow
        }
        _ => Goes::Well,
    });
    let (core, began) = prompted(&mdk, &state, &[0]).await;
    sleep(ms(5000)).await;
    assert_eq!(mdk.took(began)[1], (ms(1100), "s-1".into()));
    core.stop().await;
}

// A stop does not wait for the second to pass (D-220): the item stays queued with what is behind it,
// and goes out at the next start, once. Then nothing keeps it out of the second of the one before: the
// core does not keep that time over a restart. Catches a stop that takes longer, and a session item
// lost.
#[tokio::test(start_paused = true)]
async fn a_session_item_that_waits_as_the_core_stops_goes_out_at_the_next_start() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    let (core, began) = prompted(&mdk, &state, &[0]).await;
    sleep(ms(300)).await;
    core.stop().await;
    assert_eq!(began.elapsed(), ms(300));
    assert_eq!(mdk.took(began), [(ms(0), "no session".into())]);

    let core = start(&mdk, &state);
    sleep(ms(5000)).await;
    core.stop().await;
    let sent: Vec<_> = mdk.took(began).into_iter().map(|(_, what)| what).collect();
    assert_eq!(sent[..4], ["no session", "s-1", "words", "s-1 edited"]);
    assert_eq!(sent.iter().filter(|what| *what == "s-1").count(), 1);
}
