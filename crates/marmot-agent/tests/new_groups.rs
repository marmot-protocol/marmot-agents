//! A group the core has no read mark for, as on an imported account's first run or after the state
//! file was lost: what arrived by the time the core subscribed is its history, never a prompt, and
//! what arrived after is read, once, in storage order (L3, S10), whatever order MDK stored and
//! announced them in. A group with a mark is read from it, whatever MDK announces. MDK is a
//! scripted stand-in here, so the order things are stored in, when they arrived and when they are
//! announced are the test's to choose; the real core runs on it. Publishing the agent's name, which
//! goes on beside all this, holds none of it up.

use marmot_agent::config::Config;
use marmot_agent::files::Outgoing;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Message, NotNow, Outcome, Page, SendFailed, Side, Subscribed,
};
use marmot_agent::run::{Core, Store};
use marmot_agent::{EventKey, GroupKey, Heard, PubKey, Sending, Token, Where};
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, FilesIn, Harness, MidTurn, Output, Prompt, Refusal,
    Sessions,
};
use marmot_agent_events::TurnId;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// The second the core subscribed in, by the stand-in's clock.
const SINCE: u64 = 1_000_100;

fn owner() -> PubKey {
    PubKey(format!("0e{:062x}", 1))
}

fn group() -> GroupKey {
    GroupKey(format!("6c{:062x}", 1))
}

fn invited_group(n: u8) -> GroupKey {
    GroupKey(format!("6d{:062x}", n))
}

fn stranger() -> PubKey {
    PubKey(format!("0f{:062x}", 1))
}

/// What the stand-in MDK stored, how many of the next reads of it fail, after how many that do
/// not, and whether its groups cannot be listed.
#[derive(Default)]
struct Storage {
    rows: Vec<Message>,
    fails: usize,
    first_ok: usize,
    unlisted: bool,
}

/// How a try at publishing the agent's name goes.
#[derive(Clone, Copy)]
enum Naming {
    Fails,
    Hangs,
}

/// The tries at publishing the agent's name: how the next go, the rest working, and when each
/// was made.
#[derive(Default)]
struct Names {
    next: std::collections::VecDeque<Naming>,
    tries: Vec<tokio::time::Instant>,
}

/// Pending invitations and decision outcomes for the stand-in MDK.
#[derive(Default)]
struct Invites {
    pending: Vec<(GroupKey, Option<PubKey>)>,
    accepted: Vec<GroupKey>,
    declined: Vec<GroupKey>,
    fail_decides: usize,
    attempts: Vec<(GroupKey, bool, tokio::time::Instant)>,
}

/// A stand-in MDK with one accepted group, whose storage the test fills.
#[derive(Clone)]
struct Mdk {
    agent: PubKey,
    storage: Arc<Mutex<Storage>>,
    names: Arc<Mutex<Names>>,
    invites: Arc<Mutex<Invites>>,
}

impl Mdk {
    fn new() -> Self {
        Self {
            agent: PubKey(format!("a9{:062x}", 1)),
            storage: Arc::default(),
            names: Arc::default(),
            invites: Arc::default(),
        }
    }

    /// Adds a pending invitation for `group` from `welcomer`.
    fn invite(&self, group: GroupKey, welcomer: Option<PubKey>) {
        self.invites.lock().unwrap().pending.push((group, welcomer));
    }

    /// The next `n` calls to `decide` fail temporarily and leave the invite pending.
    fn fail_decides(&self, n: usize) {
        self.invites.lock().unwrap().fail_decides = n;
    }

    /// Groups whose invitations were accepted.
    fn accepted_invites(&self) -> Vec<GroupKey> {
        self.invites.lock().unwrap().accepted.clone()
    }

    /// Groups whose invitations were declined.
    fn declined_invites(&self) -> Vec<GroupKey> {
        self.invites.lock().unwrap().declined.clone()
    }

    /// Decision attempts for `group`, as `(accept, elapsed_since_start)`.
    fn decide_tries(&self, group: &GroupKey, start: tokio::time::Instant) -> Vec<(bool, Duration)> {
        self.invites
            .lock()
            .unwrap()
            .attempts
            .iter()
            .filter(|(g, _, _)| g == group)
            .map(|(_, accept, at)| (*accept, *at - start))
            .collect()
    }

    /// The next tries at publishing the agent's name go as `tries` say; the rest work.
    fn naming(&self, tries: &[Naming]) {
        self.names.lock().unwrap().next.extend(tries);
    }

    /// When each try at publishing the agent's name was made, from `start`.
    fn name_tries(&self, start: tokio::time::Instant) -> Vec<Duration> {
        let names = self.names.lock().unwrap();
        names.tries.iter().map(|at| *at - start).collect()
    }

    /// Stores a message from the owner, next in storage order, that arrived in second `arrived`,
    /// and gives it as MDK announces it live: with no place in storage.
    fn store(&self, text: &str, arrived: u64) -> Message {
        self.store_in(group(), text, arrived)
    }

    /// Stores a message from the owner in `target`, next in storage order.
    fn store_in(&self, target: GroupKey, text: &str, arrived: u64) -> Message {
        let mut storage = self.storage.lock().unwrap();
        let order = storage.rows.len() as i64 + 1;
        let message = Message {
            group: target,
            event: EventKey(format!("e{:063x}", order)),
            sender: owner(),
            sender_name: None,
            kind: 9,
            content: text.into(),
            tags: Vec::new(),
            recorded_at: arrived,
            received_at: arrived,
            order: Some(order),
            source_epoch: None,
        };
        storage.rows.push(message.clone());
        Message {
            order: None,
            ..message
        }
    }

    /// The next `n` reads of what was stored fail.
    fn fail_reads(&self, n: usize) {
        self.storage.lock().unwrap().fails = n;
    }

    /// The `n` reads of what was stored after the next `ok` fail.
    fn fail_reads_after(&self, ok: usize, n: usize) {
        let mut storage = self.storage.lock().unwrap();
        (storage.first_ok, storage.fails) = (ok, n);
    }

    /// Whether the groups can be listed from now on.
    fn lists_groups(&self, can: bool) {
        self.storage.lock().unwrap().unlisted = !can;
    }

    fn read_fails(&self) -> bool {
        let mut storage = self.storage.lock().unwrap();
        if storage.first_ok > 0 {
            storage.first_ok -= 1;
            return false;
        }
        let fails = storage.fails > 0;
        storage.fails = storage.fails.saturating_sub(1);
        fails
    }
}

impl Side for Mdk {
    type Events = mpsc::UnboundedReceiver<Live>;

    fn agent(&self) -> &PubKey {
        &self.agent
    }

    async fn next(&self, events: &mut Self::Events) -> Live {
        match events.recv().await {
            Some(live) => live,
            None => std::future::pending().await,
        }
    }

    async fn publish_name(&self, _name: &str, _relays: &[String]) -> Result<(), NotNow> {
        let next = {
            let mut names = self.names.lock().unwrap();
            names.tries.push(tokio::time::Instant::now());
            names.next.pop_front()
        };
        match next {
            None => Ok(()),
            Some(Naming::Fails) => Err(NotNow),
            Some(Naming::Hangs) => std::future::pending().await,
        }
    }

    async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        Ok(Some(Incoming::Heard(Heard {
            chat: Where {
                group: message.group,
                name: None,
                direct: true,
                members: 2,
            },
            event: message.event,
            author: message.sender,
            author_name: "Owner".into(),
            text: message.content,
            reply_to: None,
            mentions_agent: false,
            attachments: Vec::new(),
            incoming_files: Vec::new(),
        })))
    }

    fn invitations(&self) -> Vec<(GroupKey, Option<PubKey>)> {
        self.invites.lock().unwrap().pending.clone()
    }

    async fn decide(&self, group: &GroupKey, accept: bool) -> bool {
        let mut invites = self.invites.lock().unwrap();
        invites
            .attempts
            .push((group.clone(), accept, tokio::time::Instant::now()));
        if invites.fail_decides > 0 {
            invites.fail_decides -= 1;
            return false;
        }
        invites.pending.retain(|(g, _)| g != group);
        if accept {
            invites.accepted.push(group.clone());
        } else {
            invites.declined.push(group.clone());
        }
        true
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        if self.storage.lock().unwrap().unlisted {
            return Err(NotNow);
        }
        let mut groups = vec![group()];
        groups.extend(self.invites.lock().unwrap().accepted.iter().cloned());
        Ok(groups)
    }

    fn two_people(&self, _group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok(Some(vec![self.agent.clone(), owner()]))
    }

    fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow> {
        if self.read_fails() {
            return Err(NotNow);
        }
        let storage = self.storage.lock().unwrap();
        let messages: Vec<Message> = (storage.rows.iter())
            .filter(|m| &m.group == group && m.order.is_some_and(|o| o > after))
            .take(limit)
            .cloned()
            .collect();
        Ok(Page {
            last: messages.last().and_then(|m| m.order),
            more: messages.len() == limit,
            messages,
        })
    }

    async fn send(
        &self,
        _group: &GroupKey,
        _what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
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

    /// Every send the stand-in was handed went at once.
    fn outcome(&self, _group: &GroupKey, token: &Token) -> Result<Outcome, NotNow> {
        Ok(Outcome::Went(EventKey::from(token.mdk.as_str())))
    }
}

/// A harness that takes every prompt, after `slow` if it is slow, notes its text, and emits
/// nothing.
struct Taker {
    prompts: Arc<Mutex<Vec<String>>>,
    slow: Option<Duration>,
}

impl Driver for Taker {
    fn harness(&self) -> Harness {
        Harness {
            name: "taker".into(),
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

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        if let Some(slow) = self.slow {
            tokio::time::sleep(slow).await;
        }
        self.prompts.lock().unwrap().push(prompt.text);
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

/// What the program does with its state in `state` before it waits for MDK or its harness, having
/// subscribed in second `since`.
fn begin(state: &tempfile::TempDir, since: u64) {
    Store::new(state.path()).note_start(since).unwrap();
}

/// The core running on a stand-in MDK, with no read mark for its group.
struct Running {
    live: mpsc::UnboundedSender<Live>,
    prompts: Arc<Mutex<Vec<String>>>,
    state: tempfile::TempDir,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), String>>>,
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
        let settings = format!(
            "{more}home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{}\"\n[connector]\n",
            owner().as_str()
        );
        let config = Config::parse(&settings).unwrap();
        let prompts = Arc::default();
        let driver = Taker {
            prompts: Arc::clone(&prompts),
            slow,
        };
        begin(&state, since);
        let core = Core::new(mdk.clone(), driver, &config, Store::new(state.path())).unwrap();
        let (announce, events) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let live = Subscribed { events, since };
        let task = tokio::spawn(core.run(live, async {
            let _ = stopped.await;
            tokio::time::Instant::now()
        }));
        Self {
            live: announce,
            prompts,
            state,
            stop: Some(stop),
            task: Some(task),
        }
    }

    /// MDK announces `message` live.
    fn announce(&self, message: Message) {
        self.live.send(Live::Message(message)).unwrap();
    }

    /// MDK sends a live event.
    fn send_live(&self, event: Live) {
        self.live.send(event).unwrap();
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    /// The group's read mark, as saved.
    fn mark(&self) -> Option<i64> {
        let kept = Store::new(self.state.path()).load().unwrap();
        kept.read.get(&group()).copied()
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
    async fn stop(mut self) -> tempfile::TempDir {
        let _ = self.stop.take().unwrap().send(());
        let ended = self.task.take().unwrap().await.unwrap();
        assert!(ended.is_ok(), "the core ends cleanly");
        self.state
    }
}

// MDK received a prompt after the core subscribed and a history message before it, and stored
// them the other way round. The history is not a prompt, even though it comes after a message
// that is, and it is marked read, so a restart does not read it either.
#[tokio::test(start_paused = true)]
async fn history_stored_after_a_new_prompt_is_history() {
    let mdk = Mdk::new();
    // Where the group's messages end cannot be read when the core starts.
    mdk.fail_reads(1);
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
    let mdk = Mdk::new();
    let old = mdk.store("old", SINCE - 5);
    // The group cannot be read when the core starts.
    mdk.fail_reads(1);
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
    let mdk = Mdk::new();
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
    let mdk = Mdk::new();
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
    let mdk = Mdk::new();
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
    let mdk = Mdk::new();
    mdk.store("new", SINCE + 1);
    mdk.store("old", SINCE);
    // Where the group starts is found and saved, and the read after that fails.
    mdk.fail_reads_after(1, 1);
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
    let mdk = Mdk::new();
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
    let mdk = Mdk::new();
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
        let mdk = Mdk::new();
        mdk.lists_groups(listed_at_once);
        let core = Running::start(mdk.clone());
        core.settle().await;
        mdk.lists_groups(true);
        core.settle().await;
        let state = core.stop().await;
        let found = GroupKey::from("c3");
        (mdk.invites.lock().unwrap().accepted).push(found.clone());
        mdk.store_in(found.clone(), "old", SINCE + 60);
        let core = Running::start_in(mdk.clone(), state, SINCE + 60, None);
        core.settle().await;
        core.announce(mdk.store_in(found, "new", SINCE + 61));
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
    let mdk = Mdk::new();
    let slow = Some(Duration::from_secs(1));
    let core = Running::start_in(mdk.clone(), tempfile::tempdir().unwrap(), SINCE, slow);
    core.settle().await;
    let mut last = None;
    for n in 0..60 {
        last = Some(mdk.store(&n.to_string(), SINCE + 2));
    }
    core.announce(last.unwrap());
    core.briefly().await;
    let first_run = Arc::clone(&core.prompts);
    let asked = tokio::time::Instant::now();
    let state = core.stop().await;
    let waited = asked.elapsed();
    assert!(
        waited < Duration::from_secs(20),
        "the stop waited {waited:?}"
    );
    let core = Running::start_in(mdk, state, SINCE + 60, None);
    core.settle().await;
    let mut prompts = first_run.lock().unwrap().clone();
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
    let mdk = Mdk::new();
    mdk.naming(&[Naming::Hangs]);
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
    let mdk = Mdk::new();
    mdk.naming(&[Naming::Fails, Naming::Fails, Naming::Fails]);
    let start = tokio::time::Instant::now();
    let core = Running::start_named(mdk.clone(), "Echo");
    tokio::time::sleep(Duration::from_secs(1000)).await;
    let tries: Vec<u64> = (mdk.name_tries(start).iter())
        .map(|t| t.as_secs())
        .collect();
    assert_eq!(tries, [0, 10, 30, 70]);
    core.stop().await;
}

// #289: A pending invitation whose group notification was missed during lag is reconciled on
// `Live::Lagged`, without waiting for another group event or a restart, and messages in the
// joined group are caught up.
#[tokio::test(start_paused = true)]
async fn a_pending_invite_missed_during_lag_is_accepted_on_lag() {
    let mdk = Mdk::new();
    let core = Running::start(mdk.clone());
    core.settle().await;
    let invite = invited_group(1);
    mdk.invite(invite.clone(), Some(owner()));
    mdk.store_in(invite.clone(), "after lag", SINCE + 1);
    core.send_live(Live::Lagged);
    // Reconciled immediately by lag handling, without waiting for a 10 s tick.
    core.briefly().await;
    assert_eq!(mdk.accepted_invites(), [invite]);
    assert_eq!(core.prompts(), ["after lag"]);
    core.stop().await;
}

// #289: A pending invitation stored with no group notification at all is reconciled on the
// periodic tick, without a second group event or a restart.
#[tokio::test(start_paused = true)]
async fn a_pending_invite_with_no_notice_is_accepted_on_tick() {
    let mdk = Mdk::new();
    let core = Running::start(mdk.clone());
    core.settle().await;
    let invite = invited_group(2);
    mdk.invite(invite.clone(), Some(owner()));
    mdk.store_in(invite.clone(), "after tick", SINCE + 1);
    core.settle().await;
    assert_eq!(mdk.accepted_invites(), [invite]);
    assert_eq!(core.prompts(), ["after tick"]);
    core.stop().await;
}

// #289: A temporary error when deciding a pending invitation is retried with exponential backoff
// until it succeeds, without a second group event or a restart, and then stops retrying.
#[tokio::test(start_paused = true)]
async fn a_failed_invite_decision_is_retried_with_backoff() {
    let mdk = Mdk::new();
    let invite = invited_group(3);
    mdk.invite(invite.clone(), Some(owner()));
    mdk.store_in(invite.clone(), "after retry", SINCE + 1);
    mdk.fail_decides(3);
    let start = tokio::time::Instant::now();
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert_eq!(mdk.accepted_invites(), std::slice::from_ref(&invite));
    assert_eq!(core.prompts(), ["after retry"]);
    let tries = mdk.decide_tries(&invite, start);
    assert_eq!(tries.len(), 4, "3 failures + 1 success: {tries:?}");
    let ms: Vec<u128> = tries.iter().map(|(_, d)| d.as_millis()).collect();
    assert_eq!(ms, [0, 100, 300, 700]);
    core.stop().await;
}

// #289: Disallowed invitations keep the inviter policy and retry declining with backoff on a
// temporary failure without ever accepting or reading messages.
#[tokio::test(start_paused = true)]
async fn a_disallowed_invite_retries_decline_with_backoff() {
    let mdk = Mdk::new();
    let invite = invited_group(4);
    mdk.invite(invite.clone(), Some(stranger()));
    mdk.store_in(invite.clone(), "from stranger", SINCE + 1);
    mdk.fail_decides(2);
    let start = tokio::time::Instant::now();
    let core = Running::start(mdk.clone());
    core.settle().await;
    assert!(mdk.accepted_invites().is_empty());
    assert_eq!(mdk.declined_invites(), std::slice::from_ref(&invite));
    assert!(core.prompts().is_empty());
    let tries = mdk.decide_tries(&invite, start);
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
