//! A group the core has no read mark for, as on an imported account's first run or after the state
//! file was lost: what arrived by the time the core subscribed is its history, never a prompt, and
//! what arrived after is read, once, in storage order (L3, S10), whatever order MDK stored and
//! announced them in. A group with a mark is read from it, whatever MDK announces. MDK is a
//! scripted stand-in here, so the order things are stored in, when they arrived and when they are
//! announced are the test's to choose; the real core runs on it. Publishing the agent's name, which
//! goes on beside all this, holds none of it up.

mod common;

use common::driver::{Script, Takes, plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner, someone};
use common::state_file::state_in;
use marmot_agent::GroupKey;
use marmot_agent::marmot::{Live, Message};
use marmot_agent::run::{Core, Store};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// The second the core subscribed in, by the stand-in's clock.
const SINCE: u64 = 1_000_100;

/// The one chat of most tests.
fn chat() -> GroupKey {
    group(1)
}

impl Mdk {
    /// The owner writes to the chat, as [`Mdk::owner_writes`].
    fn store(&self, text: &str, arrived: u64) -> Message {
        self.owner_writes(&chat(), text, arrived)
    }

    /// Whether the groups can be listed from now on.
    fn lists_groups(&self, can: bool) {
        self.goes(move |call| match call {
            Call::Groups if !can => Goes::NotNow,
            _ => Goes::Well,
        });
    }

    /// Of the calls that `which` gives something of, those numbered `fails`, from 0, fail. They are
    /// noted as by [`Mdk::note`].
    fn fail<T: Send + 'static>(
        &self,
        fails: Range<usize>,
        which: fn(&Call) -> Option<T>,
    ) -> Arc<Mutex<Vec<(T, Duration)>>> {
        self.note(which, move |n| match fails.contains(&n) {
            true => Goes::NotNow,
            false => Goes::Well,
        })
    }

    /// Each call that `which` gives something of goes as `how` says of its number, from 0. Gives
    /// where it notes what `which` gave of each, with the time since now.
    fn note<T: Send + 'static>(
        &self,
        which: fn(&Call) -> Option<T>,
        how: impl Fn(usize) -> Goes + Send + 'static,
    ) -> Arc<Mutex<Vec<(T, Duration)>>> {
        let start = Instant::now();
        let tries = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&tries);
        self.goes(move |call| {
            let Some(what) = which(call) else {
                return Goes::Well;
            };
            let mut noted = noted.lock().unwrap();
            noted.push((what, start.elapsed()));
            how(noted.len() - 1)
        });
        tries
    }
}

/// Which calls [`Mdk::fail`] counts.
type Which = fn(&Call) -> Option<()>;

/// The lists of the invitations.
fn lists_invitations(call: &Call) -> Option<()> {
    matches!(call, Call::Invitations).then_some(())
}

/// The reads of what was stored.
fn reads(call: &Call) -> Option<()> {
    matches!(call, Call::Stored).then_some(())
}

/// The tries at publishing the agent's name.
fn names(call: &Call) -> Option<()> {
    matches!(call, Call::PublishName).then_some(())
}

/// The decisions on an invitation, each with whether it accepts.
fn decides(call: &Call) -> Option<bool> {
    match call {
        Call::Decide(accept) => Some(*accept),
        _ => None,
    }
}

/// What the program does with its state in `state` before it waits for MDK or its harness, having
/// subscribed in second `since`.
fn begin(state: &tempfile::TempDir, since: u64) {
    Store::new(state.path()).note_start(since).unwrap();
}

/// The core running on a stand-in MDK, with no read mark for its group.
struct Running {
    mdk: Mdk,
    harness: Script,
    state: tempfile::TempDir,
    core: common::Running,
}

impl Running {
    /// Starts the core on `mdk`, subscribed in second [`SINCE`], with no state.
    fn start(mdk: Mdk) -> Self {
        Self::start_in(mdk, tempfile::tempdir().unwrap(), SINCE, None)
    }

    /// Starts the core on `mdk` with the state in `state`, subscribed in second `since`, with a
    /// harness that takes `slow` to take each prompt.
    fn start_in(mdk: Mdk, state: tempfile::TempDir, since: u64, slow: Option<Duration>) -> Self {
        Self::start_with(mdk, state, since, slow, "")
    }

    /// Starts the core on `mdk`, as [`Running::start`] does, with the agent named `name`.
    fn start_named(mdk: Mdk, name: &str) -> Self {
        let name = format!("name = \"{name}\"\n");
        Self::start_with(mdk, tempfile::tempdir().unwrap(), SINCE, None, &name)
    }

    /// As [`Running::start_in`], with `more` at the top of the settings.
    fn start_with(
        mdk: Mdk,
        state: tempfile::TempDir,
        since: u64,
        slow: Option<Duration>,
        more: &str,
    ) -> Self {
        let (driver, harness) = scripted("taker", plain());
        let driver = driver.takes(move |_| slow.map_or(Takes::Now, Takes::After));
        begin(&state, since);
        let store = Store::new(state.path());
        let core = Core::new(mdk.clone(), driver, &config(more), store).unwrap();
        Self {
            core: common::Running::of(core, mdk.subscribe(since)),
            mdk,
            harness,
            state,
        }
    }

    /// MDK announces `message` live.
    fn announce(&self, message: Message) {
        self.mdk.announce(Live::Message(message));
    }

    fn prompts(&self) -> Vec<String> {
        self.harness.texts()
    }

    /// The group's read mark, as saved: which of its messages it is on, counted from 1, or 0 when it
    /// is before the first.
    fn mark(&self) -> Option<i64> {
        let mark = state_in(self.state.path())["read"][chat().as_str()].as_i64()?;
        let messages = self.mdk.messages(&chat());
        let mut places = std::iter::once(0).chain(messages.iter().filter_map(|m| m.order));
        let on = places.position(|place| place == mark);
        Some(on.expect("the mark is on a message") as i64)
    }

    /// Gives the core time to read, try again and deliver: far more than it needs, and two of
    /// its 10 s ticks, which come at whole tens of seconds after it started.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_secs(25)).await;
    }

    /// Gives the core a second to read what a notice woke it for, with no tick: called after
    /// the test's first [`Running::settle`], 25 s in, when the next tick is 5 s away.
    async fn briefly(&self) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    /// Stops the core, and gives back its state.
    async fn stop(self) -> tempfile::TempDir {
        self.core.stop().await;
        self.state
    }
}

// MDK received a prompt after the core subscribed and a history message before it, and stored
// them the other way round. The history is not a prompt, even though it comes after a message
// that is, and it is marked read, so a restart does not read it either.
#[tokio::test(start_paused = true)]
async fn history_stored_after_a_new_prompt_is_history() {
    let mdk = Mdk::with(&[owner()]);
    // Where the group's messages end cannot be read when the core starts.
    mdk.fail(0..1, reads);
    let new = mdk.store("new", SINCE + 1);
    let old = mdk.store("old", SINCE);
    let core = Running::start(mdk);
    core.announce(new);
    core.announce(old);
    core.settle().await;
    assert_eq!(core.prompts(), ["new"]);
    assert_eq!(core.mark(), Some(2), "the history is marked read");
    core.stop().await;
}

// What a new group's history is does not hang on the order MDK announces messages in: when it
// stores a prompt after the core started and announces it only after the core read the group,
// the prompt is read from storage, once.
#[tokio::test(start_paused = true)]
async fn a_prompt_announced_after_a_read_that_found_it_is_read_once() {
    let mdk = Mdk::with(&[owner()]);
    let old = mdk.store("old", SINCE - 5);
    // The group cannot be read when the core starts.
    mdk.fail(0..1, reads);
    let core = Running::start(mdk.clone());
    core.announce(old);
    // Stored before the core reads the group again, and announced after.
    let new = mdk.store("new", SINCE + 1);
    core.settle().await;
    core.announce(new);
    core.settle().await;
    assert_eq!(core.prompts(), ["new"]);
    core.stop().await;
}

// MDK may announce a message before one it stored earlier, and may announce one again, as its
// recovery does (MDK #3606). The core reads its group from the mark, so a notice never moves the
// mark past a message: each reaches the harness once, in storage order.
#[tokio::test(start_paused = true)]
async fn a_message_announced_before_one_stored_earlier_skips_nothing() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    let first = mdk.store("first", SINCE + 1);
    core.announce(first.clone());
    core.settle().await;
    let earlier = mdk.store("earlier", SINCE + 2);
    let later = mdk.store("later", SINCE + 2);
    core.announce(later.clone());
    // The notice has the group read, with no tick.
    core.briefly().await;
    assert_eq!(core.prompts(), ["first", "earlier", "later"]);
    core.announce(earlier);
    core.announce(first);
    core.announce(later);
    core.settle().await;
    assert_eq!(core.prompts(), ["first", "earlier", "later"]);
    assert_eq!(core.mark(), Some(3));
    core.stop().await;
}

// MDK can store a message with no notice, as one it imports (MDK #3606): the core's tick reads
// every group from its mark, so the message is read all the same.
#[tokio::test(start_paused = true)]
async fn a_message_stored_with_no_notice_is_read() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    let first = mdk.store("first", SINCE + 1);
    core.announce(first);
    core.settle().await;
    mdk.store("unannounced", SINCE + 2);
    core.settle().await;
    assert_eq!(core.prompts(), ["first", "unannounced"]);
    core.stop().await;
}

// More than a page of messages is read, page by page, once each and in storage order, from one
// notice of the last.
#[tokio::test(start_paused = true)]
async fn more_than_a_page_is_read_in_order() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    let first = mdk.store("0", SINCE + 1);
    core.announce(first);
    core.settle().await;
    let mut last = None;
    for n in 1..250 {
        last = Some(mdk.store(&n.to_string(), SINCE + 2));
    }
    core.announce(last.unwrap());
    // The notice has every page read, with no tick.
    core.briefly().await;
    let expected: Vec<String> = (0..250).map(|n| n.to_string()).collect();
    assert_eq!(core.prompts(), expected);
    assert_eq!(core.mark(), Some(250));
    core.stop().await;
}

// A new group's mark is saved with the second the core subscribed in, so what arrived before it
// is history after a restart too: here MDK stored a prompt and then a message that arrived
// before the core subscribed, and the first run stopped before it could read the group.
#[tokio::test(start_paused = true)]
async fn history_is_history_after_a_restart() {
    let mdk = Mdk::with(&[owner()]);
    mdk.store("new", SINCE + 1);
    mdk.store("old", SINCE);
    // Where the group starts is found and saved, and the read after that fails.
    mdk.fail(1..2, reads);
    let core = Running::start(mdk.clone());
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(core.mark(), Some(0), "the group starts before the prompt");
    assert!(core.prompts().is_empty());
    let state = core.stop().await;
    let core = Running::start_in(mdk, state, SINCE + 60, None);
    core.settle().await;
    assert_eq!(core.prompts(), ["new"]);
    assert_eq!(core.mark(), Some(2), "the history is marked read");
    core.stop().await;
}

// #543. A start can end before the core runs: the harness does not come up and the service starts
// the program again, or a stop comes first. Only what arrived before the first of those starts is
// history (D-231): the core that runs at last reads the rest, once.
#[tokio::test(start_paused = true)]
async fn what_came_since_a_start_that_never_ran_the_core_is_read_once() {
    let mdk = Mdk::with(&[owner()]);
    let state = tempfile::tempdir().unwrap();
    mdk.store("old", SINCE);
    begin(&state, SINCE);
    mdk.store("one", SINCE + 1);
    begin(&state, SINCE + 10);
    mdk.store("two", SINCE + 11);
    let core = Running::start_in(mdk.clone(), state, SINCE + 20, None);
    core.settle().await;
    assert_eq!(core.prompts(), ["one", "two"]);
    let state = core.stop().await;
    let core = Running::start_in(mdk, state, SINCE + 60, None);
    core.settle().await;
    assert!(core.prompts().is_empty(), "each is read once");
    core.stop().await;
}

// #543. MDK cannot list its groups for as long as the first core runs, so that core reads none and
// can note for none where its history ends. The next one still goes by the first one's start.
#[tokio::test(start_paused = true)]
async fn what_came_while_mdk_could_not_list_its_groups_is_read_once() {
    let mdk = Mdk::with(&[owner()]);
    mdk.store("old", SINCE);
    mdk.lists_groups(false);
    let core = Running::start(mdk.clone());
    let new = mdk.store("new", SINCE + 1);
    core.announce(new);
    core.settle().await;
    assert!(core.prompts().is_empty(), "nothing can be read");
    let state = core.stop().await;
    mdk.lists_groups(true);
    let core = Running::start_in(mdk.clone(), state, SINCE + 60, None);
    core.settle().await;
    assert_eq!(core.prompts(), ["new"]);
    let state = core.stop().await;
    let core = Running::start_in(mdk, state, SINCE + 120, None);
    core.settle().await;
    assert!(core.prompts().is_empty(), "it is read once");
    core.stop().await;
}

// D-231. The first start's time counts no longer once each chat has one of its own, also when MDK
// could list the chats only later in that run: a chat that only a later start finds, as one another
// program joined, has its history up to that start (D-220).
#[tokio::test(start_paused = true)]
async fn a_chat_a_later_start_finds_has_its_history_up_to_that_start() {
    for listed_at_once in [true, false] {
        let mdk = Mdk::with(&[owner()]);
        mdk.lists_groups(listed_at_once);
        let core = Running::start(mdk.clone());
        core.settle().await;
        mdk.lists_groups(true);
        core.settle().await;
        let state = core.stop().await;
        let found = group(3);
        mdk.joins(&found, &[owner()]);
        mdk.owner_writes(&found, "old", SINCE + 60);
        let core = Running::start_in(mdk.clone(), state, SINCE + 60, None);
        core.settle().await;
        core.announce(mdk.owner_writes(&found, "new", SINCE + 61));
        core.settle().await;
        assert_eq!(core.prompts(), ["new"], "listed at once: {listed_at_once}");
        core.stop().await;
    }
}

// A long catch-up for a harness slow to take prompts does not hold up the core: a stop asked for
// in the middle of it is heard within a few prompts, and what was not read yet is read after the
// next start, from the mark, once.
#[tokio::test(start_paused = true)]
async fn a_long_catch_up_lets_a_stop_through() {
    let mdk = Mdk::with(&[owner()]);
    let slow = Some(Duration::from_secs(1));
    let core = Running::start_in(mdk.clone(), tempfile::tempdir().unwrap(), SINCE, slow);
    core.settle().await;
    let mut last = None;
    for n in 0..60 {
        last = Some(mdk.store(&n.to_string(), SINCE + 2));
    }
    core.announce(last.unwrap());
    core.briefly().await;
    let first_run = core.harness.clone();
    let asked = Instant::now();
    let state = core.stop().await;
    let waited = asked.elapsed();
    assert!(
        waited < Duration::from_secs(20),
        "the stop waited {waited:?}"
    );
    let core = Running::start_in(mdk, state, SINCE + 60, None);
    core.settle().await;
    let mut prompts = first_run.texts_taken();
    assert!(prompts.len() < 60, "the first run stopped part of the way");
    prompts.extend(core.prompts());
    let expected: Vec<String> = (0..60).map(|n| n.to_string()).collect();
    assert_eq!(prompts, expected);
    core.stop().await;
}

// Review of #139. Publishing the agent's name waits on the relays, which can take long or never
// answer: it goes on beside the chats, so a prompt is read meanwhile, and a stop ends it.
#[tokio::test(start_paused = true)]
async fn a_name_that_takes_long_to_publish_holds_up_no_prompt() {
    let mdk = Mdk::with(&[owner()]);
    mdk.goes(|call| match call {
        Call::PublishName => Goes::Never,
        _ => Goes::Well,
    });
    let core = Running::start_named(mdk.clone(), "Echo");
    let hello = mdk.store("hello", SINCE + 1);
    core.announce(hello);
    core.settle().await;
    assert_eq!(core.prompts(), ["hello"]);
    core.stop().await;
}

// A try that fails is made again 10 s later, then twice as long each time, until one works; then
// no more are made.
#[tokio::test(start_paused = true)]
async fn a_name_that_cannot_be_published_is_tried_again_later_each_time() {
    let mdk = Mdk::with(&[owner()]);
    let tries = mdk.fail(0..3, names);
    let core = Running::start_named(mdk.clone(), "Echo");
    tokio::time::sleep(Duration::from_secs(1000)).await;
    let tries = tries.lock().unwrap().clone();
    let tries: Vec<u64> = tries.iter().map(|(_, t)| t.as_secs()).collect();
    assert_eq!(tries, [0, 10, 30, 70]);
    core.stop().await;
}

// An agent that was moved over can find an invitation open to a chat in which it has talked: its old
// connector answers there before MDK has its yes. That chat is not new to the agent, so what came by
// the start is history there as well (D-111). In a chat where nobody has answered, it is for the
// agent.
#[tokio::test(start_paused = true)]
async fn an_open_invitation_to_a_chat_the_agent_has_talked_in_repeats_nothing() {
    let mdk = Mdk::new();
    let (talked, silent) = (group(2), group(3));
    for invite in [&talked, &silent] {
        mdk.invite(invite, &owner());
        mdk.owner_writes(invite, "before the move", SINCE - 5);
    }
    mdk.agent_wrote(&talked);
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(mdk.decided(true), [talked.clone(), silent]);
    assert_eq!(core.prompts(), ["before the move"], "in one of them");
    core.announce(mdk.owner_writes(&talked, "after it", SINCE + 1));
    core.settle().await;
    assert_eq!(core.prompts(), ["before the move", "after it"]);
    core.stop().await;
}

// The first start counts there too (D-231), also when MDK did not take the agent's yes in it or could
// not list the invitation, or the core was stopped before it could give one.
#[tokio::test(start_paused = true)]
async fn what_comes_to_such_a_chat_after_the_first_start_is_answered_by_the_next() {
    let yes: Which = |call| decides(call).map(drop);
    for (fails, stopped_at_once) in [(yes, true), (yes, false), (lists_invitations, false)] {
        let mdk = Mdk::new();
        let talked = group(2);
        mdk.invite(&talked, &owner());
        mdk.owner_writes(&talked, "before the move", SINCE - 5);
        mdk.agent_wrote(&talked);
        let tries = mdk.fail(0..usize::MAX, fails);
        let first = Running::start(mdk.clone());
        if !stopped_at_once {
            first.settle().await;
        }
        mdk.owner_writes(&talked, "after it", SINCE + 1);
        let state = first.stop().await;
        assert_eq!(tries.lock().unwrap().is_empty(), stopped_at_once);
        assert!(mdk.decided(true).is_empty());
        mdk.recovers();
        let next = Running::start_in(mdk, state, SINCE + 100, None);
        next.settle().await;
        assert_eq!(next.prompts(), ["after it"]);
        next.stop().await;
    }
}

/// The state an earlier core leaves that took `chat` for new, in which the agent has talked: it saved a
/// mark that says so, and MDK never took the agent's yes. This core stands for it, and hears only later
/// that the agent has talked.
async fn taken_for_new(mdk: &Mdk, chat: &GroupKey) -> tempfile::TempDir {
    mdk.invite(chat, &owner());
    mdk.owner_writes(chat, "before the move", SINCE - 5);
    mdk.fail(0..usize::MAX, decides);
    let earlier = Running::start(mdk.clone());
    earlier.settle().await;
    let state = earlier.stop().await;
    assert_eq!(state_in(state.path())["read"][chat.as_str()], 0);
    mdk.agent_wrote(chat);
    state
}

// After an update, that mark counts for nothing: what came by the first start after it is history.
#[tokio::test(start_paused = true)]
async fn a_chat_that_an_earlier_core_took_for_new_repeats_nothing_after_an_update() {
    for stopped_at_once in [true, false] {
        let mdk = Mdk::new();
        let talked = group(2);
        let state = taken_for_new(&mdk, &talked).await;
        let first = Running::start_in(mdk.clone(), state, SINCE + 60, None);
        if !stopped_at_once {
            first.settle().await;
        }
        mdk.owner_writes(&talked, "after it", SINCE + 61);
        let state = first.stop().await;
        assert!(mdk.decided(true).is_empty());
        mdk.recovers();
        let next = Running::start_in(mdk, state, SINCE + 100, None);
        next.settle().await;
        assert_eq!(next.prompts(), ["after it"], "{stopped_at_once}");
        next.stop().await;
    }
}

// Nor does it count when MDK lists the invitation only after the start.
#[tokio::test(start_paused = true)]
async fn such_a_chat_repeats_nothing_when_its_invitation_is_listed_late() {
    let mdk = Mdk::new();
    let talked = group(2);
    let state = taken_for_new(&mdk, &talked).await;
    mdk.fail(0..1, lists_invitations);
    let core = Running::start_in(mdk.clone(), state, SINCE + 60, None);
    core.settle().await;
    assert_eq!(mdk.decided(true), [talked]);
    assert!(core.prompts().is_empty());
    core.stop().await;
}

// While MDK cannot say whether the agent has talked in a chat, the agent does not join it. Taken for
// one in which it has, a new chat would lose its first message.
#[tokio::test(start_paused = true)]
async fn an_invitation_waits_until_mdk_can_say_whether_the_chat_is_new() {
    let mdk = Mdk::new();
    let new = group(2);
    mdk.invite(&new, &owner());
    mdk.owner_writes(&new, "hello", SINCE - 5);
    mdk.fail(0..2, reads);
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(mdk.decided(true), [new]);
    assert_eq!(core.prompts(), ["hello"]);
    core.stop().await;
}

// #289: A pending invitation whose group notification was missed during lag is reconciled on
// `Live::Lagged`, without waiting for another group event or a restart, and messages in the
// joined group are caught up.
#[tokio::test(start_paused = true)]
async fn a_pending_invite_missed_during_lag_is_accepted_on_lag() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    core.settle().await;
    let invite = group(2);
    mdk.invite(&invite, &owner());
    mdk.owner_writes(&invite, "after lag", SINCE + 1);
    mdk.announce(Live::Lagged);
    // Reconciled immediately by lag handling, without waiting for a 10 s tick.
    core.briefly().await;
    assert_eq!(mdk.decided(true), [invite]);
    assert_eq!(core.prompts(), ["after lag"]);
    core.stop().await;
}

// #289: A pending invitation stored with no group notification at all is reconciled on the
// periodic tick, without a second group event or a restart.
#[tokio::test(start_paused = true)]
async fn a_pending_invite_with_no_notice_is_accepted_on_tick() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    core.settle().await;
    let invite = group(3);
    mdk.invite(&invite, &owner());
    mdk.owner_writes(&invite, "after tick", SINCE + 1);
    core.settle().await;
    assert_eq!(mdk.decided(true), [invite]);
    assert_eq!(core.prompts(), ["after tick"]);
    core.stop().await;
}

// #289: A temporary error when deciding a pending invitation is retried with exponential backoff
// until it succeeds, without a second group event or a restart, and then stops retrying.
#[tokio::test(start_paused = true)]
async fn a_failed_invite_decision_is_retried_with_backoff() {
    let mdk = Mdk::with(&[owner()]);
    let invite = group(4);
    mdk.invite(&invite, &owner());
    mdk.owner_writes(&invite, "after retry", SINCE + 1);
    let tries = mdk.fail(0..3, decides);
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(mdk.decided(true), std::slice::from_ref(&invite));
    assert_eq!(core.prompts(), ["after retry"]);
    let tries = tries.lock().unwrap().clone();
    assert_eq!(tries.len(), 4, "3 failures + 1 success: {tries:?}");
    let ms: Vec<u128> = tries.iter().map(|(_, d)| d.as_millis()).collect();
    assert_eq!(ms, [0, 100, 300, 700]);
    core.stop().await;
}

// #289: Disallowed invitations keep the inviter policy and retry declining with backoff on a
// temporary failure without ever accepting or reading messages.
#[tokio::test(start_paused = true)]
async fn a_disallowed_invite_retries_decline_with_backoff() {
    let mdk = Mdk::with(&[owner()]);
    let invite = group(5);
    mdk.invite(&invite, &someone());
    mdk.owner_writes(&invite, "from stranger", SINCE + 1);
    let tries = mdk.fail(0..2, decides);
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert!(mdk.decided(true).is_empty());
    assert_eq!(mdk.decided(false), std::slice::from_ref(&invite));
    assert!(core.prompts().is_empty());
    let tries = tries.lock().unwrap().clone();
    assert_eq!(
        tries,
        [
            (false, Duration::from_millis(0)),
            (false, Duration::from_millis(100)),
            (false, Duration::from_millis(300)),
        ]
    );
    core.stop().await;
}

// #618. MDK answers no decline while it catches up, and anybody can invite the agent, as often as
// they like. The chats wait a second at most for all that is declined at a time, and MDK, whose
// queue is short, is asked for no more than it had time for. All are declined once MDK is free.
#[tokio::test(start_paused = true)]
async fn declines_mdk_takes_long_for_hold_the_chats_up_for_a_second_and_are_made_later() {
    let mdk = Mdk::with(&[owner()]);
    let core = Running::start(mdk.clone());
    core.settle().await;
    let strangers: Vec<GroupKey> = (10..30).map(group).collect();
    for invite in &strangers {
        mdk.invite(invite, &someone());
    }
    let tries = mdk.note(decides, |_| Goes::After(Duration::from_secs(60)));
    mdk.announce(Live::Groups);
    core.announce(mdk.store("meanwhile", SINCE + 30));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(core.prompts(), ["meanwhile"]);
    assert!(mdk.decided(false).is_empty());
    let asked = tries.lock().unwrap().len();
    assert!(asked <= 2, "asked {asked} times in two seconds");

    mdk.recovers();
    core.settle().await;
    assert_eq!(mdk.decided(false), strangers);
    core.stop().await;
}

// #618. MDK has the whole second for them, however long the core took to find out what to decide,
// as when there are very many.
#[tokio::test(start_paused = true)]
async fn an_invitation_is_declined_however_long_it_takes_to_list_them() {
    let mdk = Mdk::with(&[owner()]);
    let invite = group(6);
    mdk.invite(&invite, &someone());
    mdk.goes(|call| match call {
        Call::Invitations => Goes::After(Duration::from_secs(2)),
        Call::Decide(_) => Goes::After(Duration::from_millis(900)),
        _ => Goes::Well,
    });
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(mdk.decided(false), [invite]);
    core.stop().await;
}

// #618. An acceptance is waited for, however long MDK takes: MDK joins the group also when nobody
// waits for that any more, and the core would not know. So one try is enough.
#[tokio::test(start_paused = true)]
async fn an_acceptance_mdk_takes_long_for_is_waited_for() {
    let mdk = Mdk::with(&[owner()]);
    let invite = group(7);
    mdk.invite(&invite, &owner());
    mdk.owner_writes(&invite, "after a while", SINCE + 1);
    let tries = mdk.note(decides, |_| Goes::After(Duration::from_secs(5)));
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(*tries.lock().unwrap(), [(true, Duration::ZERO)]);
    assert_eq!(core.prompts(), ["after a while"]);
    core.stop().await;
}
