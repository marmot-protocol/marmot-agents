//! What a durable save costs the core when one chat has a backlog of sends and another waits for
//! an approval (issue #155). A measurement, not a check: it is ignored, and run by hand.
//!
//! ```sh
//! cargo test --release -p marmot-agent --test saves -- --ignored --nocapture
//! ```
//!
//! The core runs on a stand-in for MDK with two chats: a group, whose sends MDK is busy for, so
//! everything the agent says there waits in the outbox, and the owner's two-person chat, where an
//! approval waits. For each backlog the agent says that many things in the group, then the owner
//! answers the approval, then the core stops. It prints, for each backlog: how much the state takes
//! on the disk, how many saves each step asked for and the writes and bytes the store made of them,
//! the time from the owner's answer reaching the core to the driver getting it, and the time a stop
//! takes, once the answer's step has ended. The state is saved in `MARMOT_AGENT_SAVES_DIR` (by
//! default the system's temporary folder), so it can be run on the file system to be measured;
//! `MARMOT_AGENT_SAVES_BACKLOGS` lists the backlogs (by default `0,50,500`). Results, with the
//! machine they came from, are in `docs/design/verification.md` ("What a save costs"). A second
//! measurement, [`events_per_second`], times how fast the core takes driver events once it keeps
//! many finished items (#461, #499), and then how long a received message holds it up in many chats
//! (#469). That a message looks at no other chat, and what an event writes, are checks too, which
//! run with the rest.

mod common;

use cgka_traits::engine::{GroupEvent, GroupStateChange};
use cgka_traits::{EpochId, GroupId, MemberId, MessageId};
use common::driver::{Handed, Script, Takes, plain, scripted, turn};
use common::mdk::{Call, Goes, Mdk, owner, someone};
use common::spins::unless_it_spins;
use common::state_file::store_in;
use common::taken::Taken;
use futures_util::FutureExt;
use marmot_agent::carrier::{Asked, Item};
use marmot_agent::config::Config;
use marmot_agent::marmot::{Incoming, Marmot, Message, Side};
use marmot_agent::run::{Core, Store};
use marmot_agent::{Act, Conversation, GroupKey, PubKey, Saved, Sending};
use marmot_agent_driver::{Capabilities, Emitted, Output, Prompt};
use marmot_agent_events::body::{
    Approval, Body, Choice, Effect, Holders, Message as Words, Tool, ToolKind,
};
use marmot_agent_events::{AgentEvent, Header, State};
use marmot_app::{
    MarmotApp, MarmotAppEvent, MarmotAppRuntime, ReceivedMessage, RuntimeGroupEvent,
    RuntimeMessageReceived,
};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot};

/// The group, whose sends MDK is busy for.
const BUSY: &str = "01";
/// The owner's two-person chat, where the approval waits.
const DIRECT: &str = "02";
/// How long each thing the agent says in the group is: about a paragraph.
const WORDS: usize = 1024;

/// The agent in the owner's two-person chat, on the stand-in, which tells the core what MDK's own
/// live events do in use.
struct Bench {
    side: Mdk,
    /// The core's own Marmot side, never started, which turns each live event into what the core
    /// hears of it.
    real: Marmot,
    _home: tempfile::TempDir,
    /// How many live events MDK announced.
    announced: AtomicUsize,
    /// How many times the core read who is in a chat.
    looks: Arc<AtomicUsize>,
}

impl Bench {
    fn new() -> Self {
        let side = Mdk::new();
        side.joins(&GroupKey::from(DIRECT), &[owner()]);
        let looks = Arc::new(AtomicUsize::new(0));
        let looked = looks.clone();
        side.goes(move |call| match call {
            Call::Members(_) => {
                looked.fetch_add(1, SeqCst);
                Goes::Well
            }
            Call::Send(group, _) if group.as_str() == BUSY => Goes::NotNow,
            _ => Goes::Well,
        });
        let home = tempfile::tempdir().unwrap();
        let app = MarmotApp::with_relay(home.path(), "wss://relay.invalid");
        let real = Marmot {
            runtime: MarmotAppRuntime::new(app.clone()),
            app,
            label: "agent".into(),
            agent: side.agent().clone(),
            faults: Default::default(),
        };
        Self {
            side,
            real,
            _home: home,
            announced: AtomicUsize::new(0),
            looks,
        }
    }

    /// The owner says `text` in `group`. How many live events there are by then.
    fn owner_says(&self, group: &GroupKey, text: &str) -> usize {
        self.message(self.side.owner_writes(group, text, 1))
    }

    /// MDK announces `message` twice, as its account worker does: as a message, and among the
    /// group's events. How many live events there are by then.
    fn message(&self, message: Message) -> usize {
        let group_id = group_id(&message.group);
        let sender = member_id(&message.sender);
        self.announce(MarmotAppEvent::MessageReceived(RuntimeMessageReceived {
            account_id_hex: self.side.agent().0.clone(),
            account_label: "agent".into(),
            message: ReceivedMessage {
                authority: None,
                message_id_hex: message.event.0.clone(),
                source_message_id_hex: message.event.0.clone(),
                sender: message.sender.0,
                sender_display_name: None,
                group_id: group_id.clone(),
                source_epoch: 1,
                retention: None,
                plaintext: message.content,
                kind: message.kind,
                tags: message.tags,
                recorded_at: message.recorded_at,
                received_at: message.received_at,
            },
        }));
        self.group_event(GroupEvent::MessageReceived {
            group_id,
            message_id: MessageId::new(message.event.0),
            sender,
            sender_leaf_index: None,
            epoch: EpochId(1),
            payload: Vec::new(),
            retention: None,
            authority: None,
            encrypted_media_secret: None,
        })
    }

    /// The agent is in `count` more groups, each with the owner and a guest. Their ids.
    fn in_groups(&self, count: usize) -> Vec<GroupKey> {
        let groups: Vec<GroupKey> = (0..count).map(|n| GroupKey(format!("6c{n:06x}"))).collect();
        for group in &groups {
            self.side.joins(group, &[owner(), guest()]);
        }
        groups
    }

    /// `others` are in `group` from now, by `change`, which MDK announces. How many live events
    /// there are by then.
    fn members_change(
        &self,
        group: &GroupKey,
        others: &[PubKey],
        change: GroupStateChange,
    ) -> usize {
        self.side.joins(group, others);
        self.group_event(GroupEvent::GroupStateChanged {
            group_id: group_id(group),
            epoch: EpochId(2),
            actor: Some(member_id(&owner())),
            change,
            origin_commit_id: None,
        })
    }

    /// MDK announces an event of one of the agent's groups. How many live events there are by then.
    fn group_event(&self, event: GroupEvent) -> usize {
        self.announce(MarmotAppEvent::GroupEvent(RuntimeGroupEvent {
            account_id_hex: self.side.agent().0.clone(),
            account_label: "agent".into(),
            event,
        }))
    }

    fn announce(&self, event: MarmotAppEvent) -> usize {
        let (mdk, mut events) = broadcast::channel(1);
        mdk.send(event).unwrap();
        let live = self.real.next(&mut events).now_or_never();
        self.side.announce(live.expect("the event is there"));
        self.announced.fetch_add(1, SeqCst) + 1
    }
}

/// Somebody in each group whom the owner does not let prompt.
fn guest() -> PubKey {
    PubKey(format!("9e{:062x}", 1))
}

fn group_id(group: &GroupKey) -> GroupId {
    GroupId::new(hex::decode(group.as_str()).unwrap())
}

fn member_id(member: &PubKey) -> MemberId {
    MemberId::new(hex::decode(member.as_str()).unwrap())
}

/// A harness that asks for approvals.
fn capabilities() -> Capabilities {
    Capabilities {
        approvals: true,
        ..plain()
    }
}

/// An event in `prompt`'s chat and session.
fn event(prompt: &Prompt, item: &str, state: State, body: Body, text: &str) -> Output {
    let header = Header {
        harness: "bench".into(),
        session: prompt.session.clone(),
        turn: Some(format!("turn-{}", prompt.chat.id.0).as_str().into()),
        item: item.into(),
        seq: 1,
        state,
        title: "Words".into(),
        text: text.into(),
        subagent: None,
    };
    Output::Event(Emitted {
        event: AgentEvent::new(header, body, None).unwrap(),
        chat: Some(prompt.chat.id.clone()),
        prompts: vec![prompt.message.clone()],
        settles: Vec::new(),
    })
}

/// The saves the core asked for, and the writes and bytes the store made of them.
#[derive(Clone, Copy, Default)]
struct Count {
    saves: usize,
    writes: u64,
    bytes: u64,
}

impl std::ops::Sub for Count {
    type Output = Count;

    fn sub(self, before: Count) -> Count {
        Count {
            saves: self.saves - before.saves,
            writes: self.writes - before.writes,
            bytes: self.bytes - before.bytes,
        }
    }
}

impl std::fmt::Display for Count {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}, {} B)", self.saves, self.writes, self.bytes)
    }
}

/// What one backlog measured.
struct Measured {
    backlog: usize,
    state_bytes: u64,
    build: Count,
    build_last_event: Duration,
    answer: Count,
    answer_handoff: Duration,
    stop: Count,
    stop_time: Duration,
}

/// How many bytes the files in `state` take.
fn size(state: &Path) -> u64 {
    let files = std::fs::read_dir(state).unwrap();
    files.map(|f| f.unwrap().metadata().unwrap().len()).sum()
}

/// The bytes this process has sent to the disk, where the system says so.
fn to_disk() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let bytes = io.lines().find_map(|l| l.strip_prefix("write_bytes: "));
    bytes.map_or(0, |bytes| bytes.parse().unwrap())
}

/// Measures one backlog. The hook that counts the saves never fails one; the store counts the
/// writes it makes of them.
async fn measure(backlog: usize, under: &Path) -> Measured {
    let state = tempfile::tempdir_in(under).unwrap();
    let saves = Arc::new(AtomicUsize::new(0));
    let counting = saves.clone();
    let (store, _) = store_in(state.path()).failing_when(move |_| {
        counting.fetch_add(1, SeqCst);
        false
    });
    let (store, writes) = store.counting_writes();
    let count = move || Count {
        saves: saves.load(SeqCst),
        writes: writes.count(),
        bytes: writes.bytes(),
    };
    let mdk = Bench::new();
    let [busy, direct] = [BUSY, DIRECT].map(GroupKey::from);
    mdk.side.joins(&busy, &[owner(), guest()]);
    // When the driver is given the answer, and how many saves had been made by then.
    let (answered, answer) = oneshot::channel();
    let (mut answered, counts) = (Some(answered), count.clone());
    let mut core = Started::answered(&mdk, store, move || {
        if let Some(answered) = answered.take() {
            let _ = answered.send((Instant::now(), counts()));
        }
    });

    // A prompt in each chat, so each has its chat and its turn.
    mdk.owner_says(&busy, "start");
    let busy = core.prompts.recv().await.unwrap();
    mdk.owner_says(&direct, "start");
    let direct_prompt = core.prompts.recv().await.unwrap();
    let mut sent = 0;
    let mut send = |output| {
        core.harness.emit(output);
        sent += 1;
        sent
    };
    send(event(&busy, "turn", State::Running, turn(), "Working"));
    send(event(
        &direct_prompt,
        "turn",
        State::Running,
        turn(),
        "Working",
    ));
    let approval = Body::Approval(Approval {
        subject: None,
        choices: vec![Choice {
            id: "allow".into(),
            label: "Allow once".into(),
            effect: Effect::Allow,
        }],
        answer: None,
    });
    let at = send(event(
        &direct_prompt,
        "approval",
        State::Waiting,
        approval,
        "Allow?",
    ));
    core.drained(&core.harness.taken, at).await;
    let out = mdk.side.sent();
    let asks = |what: &Sending| matches!(what, Sending::Item { item, .. } if matches!(item.event.body(), Body::Approval(_)));
    let approval = out.iter().find(|sent| asks(&sent.what));
    let approval = &approval.expect("the approval went out").event;

    // The backlog: each thing the agent says in the group waits in the outbox.
    let text = "w".repeat(WORDS);
    let before = count();
    let mut last_event = Duration::ZERO;
    for n in 0..backlog {
        let words = Body::Message(Words::default());
        let output = event(&busy, &format!("words-{n}"), State::Done, words, &text);
        // From the event handed over to the core asking for the next, as the driver saw it.
        let started = Instant::now();
        let at = send(output);
        last_event = core.drained(&core.harness.taken, at).await - started;
    }
    let build = count() - before;
    let state_bytes = size(state.path());

    // The owner answers the approval: from the message reaching the core to the driver's answer.
    let before = count();
    let started = Instant::now();
    let allow = Asked::Choice {
        choice: "allow".into(),
    };
    let at = mdk.message(mdk.side.owner_asks(&direct, Some(approval), &allow, 1));
    let (handed, then) = answer.await.unwrap();
    let answer_handoff = handed - started;
    let answer = then - before;
    // The step that answered ends before the stop is measured, its last save included.
    core.drained(&mdk.side.heard, at).await;

    // The core stops.
    let before = count();
    let started = Instant::now();
    core.stop().await;
    let stop_time = started.elapsed();
    let stop = count() - before;

    Measured {
        backlog,
        state_bytes,
        build,
        build_last_event: last_event,
        answer,
        answer_handoff,
        stop,
        stop_time,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement, run by hand"]
async fn what_a_save_costs_under_an_outbox_backlog() {
    let under = std::env::var_os("MARMOT_AGENT_SAVES_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let backlogs: Vec<usize> = std::env::var("MARMOT_AGENT_SAVES_BACKLOGS")
        .unwrap_or_else(|_| "0,50,500".into())
        .split(',')
        .map(|n| n.trim().parse().unwrap())
        .collect();
    println!(
        "backlog | state on disk | saves (writes, bytes) building it | per backlog event | last backlog event | saves (writes, bytes) before answer | answer to driver | saves (writes, bytes) in stop | stop"
    );
    for backlog in backlogs {
        let m = measure(backlog, &under).await;
        let per = |n: f64| n / m.backlog.max(1) as f64;
        println!(
            "{} | {} B | {} | {:.2} ({:.2}) | {:?} | {} | {:?} | {} | {:?}",
            m.backlog,
            m.state_bytes,
            m.build,
            per(m.build.saves as f64),
            per(m.build.writes as f64),
            m.build_last_event,
            m.answer,
            m.answer_handoff,
            m.stop,
            m.stop_time,
        );
    }
}

/// A finished shell command that printed `output`.
fn tool(output: &str) -> Body {
    Body::Tool(Tool {
        kind: ToolKind::Command,
        name: "shell".into(),
        command: Some("cargo test".into()),
        cwd: Some("/work".into()),
        exit_code: Some(0),
        duration_ms: Some(5),
        output: Some(output.into()),
        changes: Vec::new(),
        query: None,
        path: None,
        input: Some(serde_json::json!({ "cmd": "cargo test" })),
        error: None,
    })
}

/// How many driver events a second the core takes once it keeps many finished items (#461). The
/// core takes `MARMOT_AGENT_SAVES_WARM` finished tool items (by default 2,048, as many as it
/// keeps), each with `MARMOT_AGENT_SAVES_OUTPUT` bytes of output (by default 5,000), then the
/// bench times `MARMOT_AGENT_SAVES_ITEMS` more (by default 300), each shown running and then
/// done, in the owner's two-person chat, whose sends MDK takes. Then the agent is in
/// `MARMOT_AGENT_SAVES_CHATS` more chats (by default 60), and the bench times
/// `MARMOT_AGENT_SAVES_MESSAGES` messages in one of them (by default 20), and as many changes of
/// its group that nothing the chat shows follows (#469):
///
/// ```sh
/// cargo test --release -p marmot-agent --test saves events_per_second -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement, run by hand"]
async fn events_per_second() {
    let env = |k: &str, d: usize| std::env::var(k).ok().map_or(d, |v| v.parse().unwrap());
    let warm = env("MARMOT_AGENT_SAVES_WARM", 2048);
    let items = env("MARMOT_AGENT_SAVES_ITEMS", 300);
    let out = env("MARMOT_AGENT_SAVES_OUTPUT", 5000);
    let chats = env("MARMOT_AGENT_SAVES_CHATS", 60);
    let messages = env("MARMOT_AGENT_SAVES_MESSAGES", 20);
    let under = std::env::var_os("MARMOT_AGENT_SAVES_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let state = tempfile::tempdir_in(under).unwrap();
    let (store, writes) = store_in(state.path()).counting_writes();
    let mdk = Bench::new();
    let mut core = Started::on(&mdk, store);
    mdk.owner_says(&GroupKey::from(DIRECT), "start");
    let direct = core.prompts.recv().await.unwrap();
    let mut sent = 0;
    let mut send = |output| {
        core.harness.emit(output);
        sent += 1;
        sent
    };
    let mut at = send(event(&direct, "turn", State::Running, turn(), "Working"));
    let big = "o".repeat(out);
    let started = Instant::now();
    for n in 0..warm {
        at = send(event(
            &direct,
            &format!("w{n}"),
            State::Done,
            tool(&big),
            &big,
        ));
        if n % 256 == 255 {
            core.drained(&core.harness.taken, at).await;
        }
    }
    core.drained(&core.harness.taken, at).await;
    let warm_time = started.elapsed();
    let size_before = size(state.path());
    let (w0, b0, d0) = (writes.count(), writes.bytes(), to_disk());
    let small = "o".repeat(out / 5);
    let started = Instant::now();
    for n in 0..items {
        send(event(
            &direct,
            &format!("t{n}"),
            State::Running,
            tool(&small),
            &small,
        ));
        at = send(event(
            &direct,
            &format!("t{n}"),
            State::Done,
            tool(&big),
            &big,
        ));
    }
    core.drained(&core.harness.taken, at).await;
    let took = started.elapsed();
    let events = 2 * items;
    let size_after = size(state.path());
    println!(
        "{warm} finished items of {out} B taken in {warm_time:?}; state on disk {size_before} B, then {size_after} B; {events} events in {took:?}: {:.1} events/s, {:.2} ms each, {:.2} writes of {:.0} B in all each, {:.0} B sent to the disk each",
        events as f64 / took.as_secs_f64(),
        took.as_secs_f64() * 1000.0 / events as f64,
        (writes.count() - w0) as f64 / events as f64,
        (writes.bytes() - b0) as f64 / events as f64,
        (to_disk() - d0) as f64 / events as f64,
    );

    // The agent is in many more groups, each sent its session item. Then one of them gets
    // messages, and then changes that nothing shown there follows, one at a time.
    let groups = mdk.in_groups(chats);
    let group = groups[0].clone();
    let epoch = || {
        mdk.group_event(GroupEvent::EpochChanged {
            group_id: group_id(&group),
            from: EpochId(1),
            to: EpochId(2),
        })
    };
    let at = epoch();
    core.drained(&mdk.side.heard, at).await;
    let size = size(state.path());
    println!("{chats} more chats, each sent its session item; state on disk {size} B");
    let message = || mdk.owner_says(&group, "hello");
    let events: [(&str, &dyn Fn() -> usize); 2] = [
        ("received message", &message),
        ("change of a group", &epoch),
    ];
    for (what, announce) in events {
        let mut each: Vec<(Duration, usize, u64, u64)> = Vec::new();
        for _ in 0..messages {
            let (looks, wrote, sent) = (mdk.looks.load(SeqCst), writes.count(), to_disk());
            // From MDK announcing it to the core waiting for the next live event.
            let started = Instant::now();
            let at = announce();
            let held = core.drained(&mdk.side.heard, at).await - started;
            let looks = mdk.looks.load(SeqCst) - looks;
            each.push((held, looks, writes.count() - wrote, to_disk() - sent));
        }
        // The median, as the core's own tick falls into one now and then.
        each.sort();
        let (held, looks, wrote, sent) = each[messages / 2];
        println!(
            "the median {what} of {messages} held the core up for {held:.2?}, with {looks} reads of who is in a chat, {wrote} writes and {sent} B sent to the disk"
        );
    }
    core.stop().await;
}

/// The agent's settings: its owner lets [`someone`] prompt, and it answers every message.
fn settings() -> Config {
    common::mdk::config(&format!(
        "prompt = {{ people = [\"{}\"] }}\nanswers = \"every_message\"\n",
        someone().as_str()
    ))
}

/// The core running on the stand-in, and the bench's hold on its harness.
struct Started {
    harness: Script,
    prompts: mpsc::UnboundedReceiver<Prompt>,
    stop: oneshot::Sender<()>,
    running: tokio::task::JoinHandle<Result<(), String>>,
}

impl Started {
    fn on(mdk: &Bench, store: Store) -> Self {
        Self::answered(mdk, store, || {})
    }

    /// As [`Started::on`], and does `answered` when the harness is given an answer.
    fn answered(mdk: &Bench, store: Store, mut answered: impl FnMut() + Send + 'static) -> Self {
        let (prompts_out, prompts) = mpsc::unbounded_channel();
        let (driver, harness) = scripted("bench", capabilities());
        let driver = driver.takes(move |handed| {
            match handed {
                Handed::Prompt(prompt) => drop(prompts_out.send(prompt.clone())),
                Handed::Answer(_) => answered(),
                Handed::Control(_) | Handed::File(..) => {}
            }
            Takes::Now
        });
        let core = Core::new(mdk.side.clone(), driver, &settings(), store).unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let running = tokio::spawn(unless_it_spins(core.run(mdk.side.subscribe(0), async {
            let _ = stopped.await;
            tokio::time::Instant::now()
        })));
        Self {
            harness,
            prompts,
            stop,
            running,
        }
    }

    /// Waits until the core has taken `count` of what `taken` counts and waits for the next, and
    /// gives when it began to wait; a core that ended, as on a failed save, ends the bench.
    async fn drained(&self, taken: &Mutex<Taken>, count: usize) -> Instant {
        loop {
            let now = *taken.lock().unwrap();
            if now.count == count && now.waiting {
                return now.since;
            }
            assert!(
                !self.running.is_finished(),
                "the core ended before the bench was done"
            );
            tokio::time::sleep(Duration::from_micros(200)).await;
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.running.await.unwrap().unwrap();
    }
}

// Contract (#469): a received message costs the same however many chats the agent is in. MDK
// announces it twice, as a message and among its group's events, and neither has the core read who
// is in any chat. Someone who may prompt and joins one, or goes, does, and has that chat's session
// item edited, and no other's. Regression: the second announcement taken for a change of the group,
// so that every chat's members are read again for each message.
#[tokio::test]
async fn a_message_reads_no_chats_members_and_a_change_of_them_edits_that_chat_alone() {
    let state = tempfile::tempdir().unwrap();
    let mdk = Bench::new();
    let groups = mdk.in_groups(50);
    let group = &groups[7];
    let mut core = Started::on(&mdk, store_in(state.path()));
    core.drained(&mdk.side.heard, 0).await;
    let at_start = mdk.looks.load(SeqCst);
    assert!(at_start >= 50, "each chat's are read once, at the start");

    let at = mdk.owner_says(group, "hello");
    core.drained(&mdk.side.heard, at).await;
    assert_eq!(core.prompts.try_recv().unwrap().text, "hello");
    assert_eq!(mdk.looks.load(SeqCst) - at_start, 0, "reads for a message");

    let member = member_id(&someone());
    let joined = GroupStateChange::MemberAdded {
        member: member.clone(),
    };
    let removed = GroupStateChange::MemberRemoved { member };
    for (others, change, may_prompt) in [
        (
            &[owner(), guest(), someone()][..],
            joined,
            &[owner(), someone()][..],
        ),
        (&[owner(), guest()], removed, &[owner()]),
    ] {
        let before = mdk.side.answered().len();
        let at = mdk.members_change(group, others, change);
        core.drained(&mdk.side.heard, at).await;
        let edited = mdk.side.answered().split_off(before);
        let shown: Vec<_> = (edited.iter())
            .filter_map(|sent| match &sent.what {
                Sending::Item { item, .. } => Some((&sent.group, item)),
                Sending::Words { .. } => None,
            })
            .filter(|(_, item)| matches!(item.event.body(), Body::Session(_)))
            .map(|(chat, item)| (chat, may_prompt_in(item)))
            .collect();
        let may_prompt = may_prompt.iter().map(|m| m.0.clone()).collect();
        assert_eq!(shown, [(group, Some(may_prompt))]);
    }
    core.stop().await;
}

/// What the store writes for one event of the harness that ends in one message, the agent's words,
/// when the core keeps `finished` finished items and the agent is in `chats` more chats. With the
/// clock paused, the core has nothing left to do as the event comes. If it still had a mark to move,
/// that would be written with the event in some runs, and after it in others (#674).
async fn one_message(chats: usize, finished: usize) -> Count {
    let mdk = Bench::new();
    let groups = mdk.in_groups(chats);
    let state = tempfile::tempdir().unwrap();
    // An agent that has been at work, and whose chats have all that it sent them. Saved in one go,
    // as with debug checks each save compares all that is kept.
    let (agent, rights) = (mdk.side.agent().clone(), settings().rights());
    let mut talk = Conversation::new(agent, "bench", rights, capabilities(), Saved::default());
    let direct = GroupKey::from(DIRECT);
    // In second 0, so that it is history for the core that subscribes then.
    let earlier = mdk.side.owner_writes(&direct, "earlier", 0);
    let Ok(Some(Incoming::Heard(heard))) = mdk.side.incoming(earlier).await else {
        panic!("a message for the agent");
    };
    let Some(Act::Prompt(prompt)) = talk.heard(heard).pop() else {
        panic!("the owner may prompt");
    };
    for n in 0..finished {
        let item = format!("earlier-{n}");
        let Output::Event(done) = event(&prompt, &item, State::Done, tool("ok"), "ok") else {
            unreachable!("an event");
        };
        talk.emitted(done);
        all_go(&mut talk, &mdk.side, &direct).await;
    }
    for group in &groups {
        let members = mdk.side.members(group).await.unwrap().unwrap();
        talk.chat_members(group, members);
        all_go(&mut talk, &mdk.side, group).await;
    }
    let mut saved = talk.saved().clone();
    store_in(state.path()).save(&mut saved).unwrap();

    let (store, writes) = store_in(state.path()).counting_writes();
    let mut core = Started::on(&mdk, store);
    core.drained(&mdk.side.heard, 0).await;
    let at = mdk.owner_says(&direct, "start");
    core.drained(&mdk.side.heard, at).await;
    let prompt = core.prompts.try_recv().unwrap();
    let say = |item, state, body, text| {
        (core.harness).emit(event(&prompt, item, state, body, text));
    };
    say("turn", State::Running, turn(), "Working");
    core.drained(&core.harness.taken, 1).await;
    let (sent, handed) = (mdk.side.sent().len(), mdk.side.answered().len());
    let (count, bytes) = (writes.count(), writes.bytes());
    say(
        "words",
        State::Done,
        Body::Message(Words::default()),
        "hello",
    );
    core.drained(&core.harness.taken, 2).await;
    assert_eq!(mdk.side.sent().len() - sent, 1, "messages");
    assert_eq!(mdk.side.answered().len() - handed, 1, "handed over once");
    let wrote = Count {
        saves: 0,
        writes: writes.count() - count,
        bytes: writes.bytes() - bytes,
    };
    core.stop().await;
    wrote
}

/// `mdk` takes all that is queued for `group`.
async fn all_go(talk: &mut Conversation, mdk: &Mdk, group: &GroupKey) {
    while let Some((token, what)) = talk.next_send(group) {
        let event = mdk.send(group, &what, &token).await.unwrap();
        let (Sending::Item { key, .. } | Sending::Words { key, .. }) = &what;
        talk.sent(key, event);
    }
}

// Contract (#499): what one event of the harness writes does not grow with the chats the agent is
// in, nor with the finished items it keeps. Only the digits of what counts them differ. Regression:
// a save that writes all that is kept, or a list that is written whole.
#[tokio::test(start_paused = true)]
async fn an_event_writes_no_more_however_much_is_kept() {
    let few = one_message(1, 10).await;
    let many = one_message(100, 1000).await;
    assert!(
        many.bytes.abs_diff(few.bytes) < 32,
        "{few} with little kept, {many} with much"
    );
}

// Contract (#499): an event that ends in one message is written twice: the send before MDK gets it
// (S1, S3), and that it went. Regression: a write for each step in between, as there was one before
// the act and one more when the send was marked as handed over.
#[tokio::test(start_paused = true)]
async fn an_event_that_ends_in_one_message_is_written_twice() {
    assert_eq!(one_message(1, 0).await.writes, 2);
}

/// Who a chat's session item shows may prompt there, when it is not everyone.
fn may_prompt_in(item: &Item) -> Option<Vec<String>> {
    match item.event.body() {
        Body::Session(session) => match session.rights.clone()?.prompt {
            Holders::Members(members) => Some(members),
            Holders::Everyone(_) => None,
        },
        _ => None,
    }
}
