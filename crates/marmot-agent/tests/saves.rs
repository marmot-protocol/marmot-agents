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

use cgka_traits::engine::{GroupEvent, GroupStateChange};
use cgka_traits::{EpochId, GroupId, MemberId, MessageId};
use marmot_agent::carrier::{Asked, Item};
use marmot_agent::config::Config;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Marmot, Message, NotNow, Outcome, Page, SendFailed, Side,
    Subscribed,
};
use marmot_agent::run::{Core, Store, Writes};
use marmot_agent::{
    Act, Conversation, EventKey, GroupKey, Heard, HeardRequest, PubKey, Saved, Sending, Token,
    Where,
};
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, Emitted, FilesIn, Harness, MidTurn, Output, Prompt,
    Refusal, Sessions,
};
use marmot_agent_events::body::{
    Approval, Body, Choice, Effect, Holders, Message as Words, StartedBy, Tool, ToolKind, Turn,
};
use marmot_agent_events::{AgentEvent, Header, State};
use marmot_app::{
    MarmotApp, MarmotAppEvent, MarmotAppRuntime, ReceivedMessage, RuntimeGroupEvent,
    RuntimeMessageReceived,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot};

const OWNER: &str = "abababababababababababababababababababababababababababababababab";
const AGENT: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
/// Someone the owner lets prompt.
const FRIEND: &str = "efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef";
/// The group, whose sends MDK is busy for.
const BUSY: &str = "01";
/// The owner's two-person chat, where the approval waits.
const DIRECT: &str = "02";
/// How long each thing the agent says in the group is: about a paragraph.
const WORDS: usize = 1024;

/// A stand-in for MDK: the two chats, what the owner said in them, and every send, which MDK is
/// busy for in [`BUSY`] and takes everywhere else; and `more` groups, when the agent joins any.
#[derive(Clone)]
struct Mdk {
    agent: PubKey,
    stored: Arc<Mutex<Vec<Message>>>,
    /// MDK's live events, and how many it announced.
    live: broadcast::Sender<MarmotAppEvent>,
    announced: Arc<AtomicUsize>,
    /// The core's own Marmot side, never started, which takes the live events: the core hears
    /// of each what it would in use.
    side: Marmot,
    _home: Arc<tempfile::TempDir>,
    /// How far the core is with the live events.
    heard: Arc<Mutex<Taken>>,
    /// The groups besides the two chats, each with who is in it.
    more: Arc<Mutex<BTreeMap<GroupKey, Vec<PubKey>>>>,
    /// How many times the core read who is in a chat.
    looks: Arc<AtomicUsize>,
    /// The session items that went out, each with its chat.
    sessions: Arc<Mutex<Vec<(GroupKey, Item)>>>,
    /// The first event of the approval, once it went out.
    approval: Arc<Mutex<Option<EventKey>>>,
    sends: Arc<AtomicUsize>,
}

impl Mdk {
    fn new() -> Self {
        let agent = PubKey::from(AGENT);
        let home = tempfile::tempdir().unwrap();
        let app = MarmotApp::with_relay(home.path(), "wss://relay.invalid");
        let side = Marmot {
            runtime: MarmotAppRuntime::new(app.clone()),
            app,
            label: "agent".into(),
            agent: agent.clone(),
            faults: Default::default(),
        };
        Self {
            agent,
            stored: Arc::default(),
            live: broadcast::channel(16).0,
            announced: Arc::default(),
            side,
            _home: Arc::new(home),
            heard: Arc::new(Mutex::new(Taken::none())),
            more: Arc::default(),
            looks: Arc::default(),
            sessions: Arc::default(),
            approval: Arc::default(),
            sends: Arc::default(),
        }
    }

    /// The owner sends a message of `kind` to `group`, which MDK announces twice, as its account
    /// worker does: as a message, and among the group's events. How many live events that makes.
    fn owner_says(&self, group: &str, kind: u64, text: &str) -> usize {
        let mut stored = self.stored.lock().unwrap();
        let order = stored.len() as i64 + 1;
        let message = Message {
            group: GroupKey::from(group),
            event: EventKey::from(format!("m{order}").as_str()),
            sender: PubKey::from(OWNER),
            sender_name: None,
            kind,
            content: text.into(),
            tags: Vec::new(),
            recorded_at: 1,
            received_at: 1,
            order: Some(order),
            source_epoch: None,
        };
        stored.push(message.clone());
        drop(stored);
        let group_id = group_id(&message.group);
        self.announce(MarmotAppEvent::MessageReceived(RuntimeMessageReceived {
            account_id_hex: AGENT.into(),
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
                kind,
                tags: message.tags,
                recorded_at: message.recorded_at,
                received_at: message.received_at,
            },
        }));
        self.group_event(GroupEvent::MessageReceived {
            group_id,
            message_id: MessageId::new(message.event.0),
            sender: member_id(OWNER),
            sender_leaf_index: None,
            epoch: EpochId(1),
            payload: Vec::new(),
            retention: None,
            authority: None,
            encrypted_media_secret: None,
        })
    }

    /// The agent is in `count` more groups, each with the owner. Their ids.
    fn in_groups(&self, count: usize) -> Vec<GroupKey> {
        let groups: Vec<GroupKey> = (0..count).map(|n| GroupKey(format!("6c{n:06x}"))).collect();
        let members = [AGENT, OWNER].map(PubKey::from).to_vec();
        (self.more.lock().unwrap()).extend(groups.iter().map(|g| (g.clone(), members.clone())));
        groups
    }

    /// `members` are in `group` from now, by `change`, which MDK announces. How many live events
    /// that makes.
    fn members_change(
        &self,
        group: &GroupKey,
        members: &[&str],
        change: GroupStateChange,
    ) -> usize {
        let members = members.iter().map(|m| PubKey::from(*m)).collect();
        (self.more.lock().unwrap()).insert(group.clone(), members);
        self.group_event(GroupEvent::GroupStateChanged {
            group_id: group_id(group),
            epoch: EpochId(2),
            actor: Some(member_id(OWNER)),
            change,
            origin_commit_id: None,
        })
    }

    /// MDK announces an event of one of the agent's groups. How many live events that makes.
    fn group_event(&self, event: GroupEvent) -> usize {
        self.announce(MarmotAppEvent::GroupEvent(RuntimeGroupEvent {
            account_id_hex: AGENT.into(),
            account_label: "agent".into(),
            event,
        }))
    }

    fn announce(&self, event: MarmotAppEvent) -> usize {
        self.live.send(event).unwrap();
        self.announced.fetch_add(1, SeqCst) + 1
    }
}

fn group_id(group: &GroupKey) -> GroupId {
    GroupId::new(hex::decode(group.as_str()).unwrap())
}

fn member_id(member: &str) -> MemberId {
    MemberId::new(hex::decode(member).unwrap())
}

fn place(group: &GroupKey) -> Where {
    let direct = group.as_str() == DIRECT;
    Where {
        group: group.clone(),
        name: (!direct).then(|| "Team".into()),
        direct,
        members: if direct { 2 } else { 3 },
    }
}

/// The owner's message `event` in `group`, for the agent.
fn heard(group: &GroupKey, event: EventKey, text: &str) -> Heard {
    Heard {
        chat: place(group),
        event,
        author: PubKey::from(OWNER),
        author_name: "Owner".into(),
        text: text.into(),
        reply_to: None,
        mentions_agent: true,
        attachments: Vec::new(),
        incoming_files: Vec::new(),
    }
}

impl Side for Mdk {
    type Events = broadcast::Receiver<MarmotAppEvent>;

    fn agent(&self) -> &PubKey {
        &self.agent
    }

    async fn next(&self, events: &mut Self::Events) -> Live {
        self.heard.lock().unwrap().waits();
        let live = self.side.next(events).await;
        self.heard.lock().unwrap().took_one();
        live
    }

    async fn publish_name(&self, _name: &str, _relays: &[String]) -> Result<(), NotNow> {
        Ok(())
    }

    async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        if message.kind == 1202 {
            return Ok(Some(Incoming::Asked(HeardRequest {
                chat: place(&message.group),
                event: message.event,
                author: message.sender,
                author_name: "Owner".into(),
                age_secs: 0,
                target: self.approval.lock().unwrap().clone(),
                asked: Ok(Asked::Choice {
                    choice: "allow".into(),
                }),
            })));
        }
        let heard = heard(&message.group, message.event, &message.content);
        Ok(Some(Incoming::Heard(heard)))
    }

    fn invitations(&self) -> Vec<(GroupKey, Option<PubKey>)> {
        Vec::new()
    }

    async fn decide(&self, _group: &GroupKey, _accept: bool) -> bool {
        unreachable!("no invitations")
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        let mut groups = vec![GroupKey::from(BUSY), GroupKey::from(DIRECT)];
        groups.extend(self.more.lock().unwrap().keys().cloned());
        Ok(groups)
    }

    fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Ok((group.as_str() == DIRECT).then(|| vec![self.agent.clone(), PubKey::from(OWNER)]))
    }

    // Nothing for the two chats, so the core sends them no session item of its own.
    async fn members(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        self.looks.fetch_add(1, SeqCst);
        Ok(self.more.lock().unwrap().get(group).cloned())
    }

    // Every send this MDK was handed waits in it, so it still holds each token.
    fn outcome(&self, _group: &GroupKey, token: &Token) -> Result<Outcome, NotNow> {
        Ok(Outcome::Queued(EventKey::from(token.mdk.as_str())))
    }

    fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow> {
        let stored = self.stored.lock().unwrap();
        let messages: Vec<Message> = (stored.iter())
            .filter(|m| &m.group == group && m.order > Some(after))
            .take(limit)
            .cloned()
            .collect();
        let last = messages.last().and_then(|m| m.order);
        let more = messages.len() == limit;
        Ok(Page {
            messages,
            last,
            more,
        })
    }

    async fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
        if group.as_str() == BUSY {
            return Err(SendFailed::Busy);
        }
        let n = self.sends.fetch_add(1, SeqCst);
        let event = EventKey::from(format!("s{n}-{}", token.mdk).as_str());
        if let Sending::Item { item, .. } = what {
            match item.event.body() {
                Body::Approval(_) => {
                    self.approval.lock().unwrap().get_or_insert(event.clone());
                }
                Body::Session(_) => {
                    let sent = (group.clone(), item.as_ref().clone());
                    self.sessions.lock().unwrap().push(sent);
                }
                _ => {}
            }
        }
        Ok(event)
    }

    async fn send_file(
        &self,
        _group: &GroupKey,
        _file: &marmot_agent::files::Outgoing,
        _turn: Option<&marmot_agent_events::TurnId>,
    ) -> Result<EventKey, FileFailed> {
        unreachable!("no files")
    }
}

/// How far the core is with what the bench handed it: the harness's outputs, or MDK's live events.
#[derive(Clone, Copy)]
struct Taken {
    /// How many it has taken.
    count: usize,
    /// Whether it waits for the next: the step that took the last has ended.
    waiting: bool,
    /// When it last began to wait.
    since: Instant,
}

impl Taken {
    fn none() -> Self {
        Self {
            count: 0,
            waiting: false,
            since: Instant::now(),
        }
    }

    /// The core waits for the next one.
    fn waits(&mut self) {
        self.waiting = true;
        self.since = Instant::now();
    }

    /// The core took one, and its step begins.
    fn took_one(&mut self) {
        self.count += 1;
        self.waiting = false;
    }
}

/// A harness the bench hands its events to. It passes on each prompt, and notes when it is given
/// the answer and how many saves had been made by then.
struct Harnessed {
    outputs: mpsc::UnboundedReceiver<Output>,
    prompts: mpsc::UnboundedSender<Prompt>,
    taken: Arc<Mutex<Taken>>,
    answered: Option<oneshot::Sender<(Instant, Count)>>,
    saves: Arc<AtomicUsize>,
    writes: Writes,
}

fn capabilities() -> Capabilities {
    Capabilities {
        interrupt: false,
        mid_turn: MidTurn::Queue,
        sessions: Sessions::Core,
        resume: false,
        approvals: true,
        files_in: FilesIn::None,
        approval_commands: Vec::new(),
        subagents: false,
        stop_subagent: false,
    }
}

impl Driver for Harnessed {
    fn harness(&self) -> Harness {
        Harness {
            name: "bench".into(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        let _ = self.prompts.send(prompt);
        Ok(())
    }

    async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
        // The core is in a step until it asks for the next output: so the bench, once it has the
        // answer, never sees the step as ended before it has.
        self.taken.lock().unwrap().waiting = false;
        if let Some(answered) = self.answered.take() {
            let count = Count {
                saves: self.saves.load(SeqCst),
                writes: self.writes.count(),
                bytes: self.writes.bytes(),
            };
            let _ = answered.send((Instant::now(), count));
        }
        Ok(())
    }

    async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
        unreachable!("no control")
    }

    async fn next_event(&mut self) -> Option<Output> {
        self.taken.lock().unwrap().waits();
        let output = self.outputs.recv().await;
        self.taken.lock().unwrap().took_one();
        output
    }

    async fn file_sent(&mut self, _id: String, _result: Result<(), Refusal>) {}
}

/// An event in `prompt`'s chat and session.
fn event(prompt: &Prompt, item: &str, state: State, body: Body, text: &str) -> Output {
    let header = Header {
        harness: "bench".into(),
        session: prompt.session.clone(),
        turn: Some(format!("turn-{}", prompt.chat.id.0).as_str().into()),
        item: item.into(),
        seq: 0,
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

fn turn() -> Body {
    Body::Turn(Turn {
        started_by: StartedBy::User,
        duration_ms: None,
        usage: None,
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
    let (store, _) = Store::failing_when(state.path(), move |_| {
        counting.fetch_add(1, SeqCst);
        false
    });
    let (store, writes) = store.counting_writes();
    let count = || Count {
        saves: saves.load(SeqCst),
        writes: writes.count(),
        bytes: writes.bytes(),
    };
    let settings = format!(
        "home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{OWNER}\"\n[connector]\n"
    );
    let config = Config::parse(&settings).unwrap();
    let mdk = Mdk::new();
    let (outputs, outputs_in) = mpsc::unbounded_channel();
    let (prompts_out, mut prompts) = mpsc::unbounded_channel();
    let (answered, answer) = oneshot::channel();
    let taken = Arc::new(Mutex::new(Taken::none()));
    let driver = Harnessed {
        outputs: outputs_in,
        prompts: prompts_out,
        taken: taken.clone(),
        answered: Some(answered),
        saves: saves.clone(),
        writes: writes.clone(),
    };
    let core = Core::new(mdk.clone(), driver, &config, store).unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let live = Subscribed {
        events: mdk.live.subscribe(),
        since: 0,
    };
    // How the core ended, once it has: a save that failed ends the bench with its error.
    let ended: Arc<Mutex<Option<Result<(), String>>>> = Arc::default();
    let ending = ended.clone();
    let running = tokio::spawn(async move {
        let ran = core
            .run(live, async {
                let _ = stopped.await;
                tokio::time::Instant::now()
            })
            .await;
        *ending.lock().unwrap() = Some(ran.clone());
        ran
    });
    // Waits until the core has taken `count` outputs and waits for the next, and gives when it
    // began to wait.
    let drained = |count: usize| {
        let (taken, ended) = (taken.clone(), ended.clone());
        async move {
            loop {
                let now = *taken.lock().unwrap();
                if now.count == count && now.waiting {
                    return now.since;
                }
                if let Some(ran) = ended.lock().unwrap().clone() {
                    panic!("the core ended before the bench was done: {ran:?}");
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    };

    // A prompt in each chat, so each has its chat and its turn.
    mdk.owner_says(BUSY, 9, "start");
    let busy = prompts.recv().await.unwrap();
    mdk.owner_says(DIRECT, 9, "start");
    let direct = prompts.recv().await.unwrap();
    let mut sent = 0;
    let mut send = |output| {
        outputs.send(output).unwrap();
        sent += 1;
        sent
    };
    send(event(&busy, "turn", State::Running, turn(), "Working"));
    send(event(&direct, "turn", State::Running, turn(), "Working"));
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
        &direct,
        "approval",
        State::Waiting,
        approval,
        "Allow?",
    ));
    drained(at).await;
    assert!(
        mdk.approval.lock().unwrap().is_some(),
        "the approval went out"
    );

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
        last_event = drained(at).await - started;
    }
    let build = count() - before;
    let state_bytes = size(state.path());

    // The owner answers the approval: from the message reaching the core to the driver's answer.
    let before = count();
    let started = Instant::now();
    mdk.owner_says(DIRECT, 1202, "");
    let (handed, then) = answer.await.unwrap();
    let answer_handoff = handed - started;
    let answer = then - before;
    // The step that answered ends before the stop is measured, its last save included.
    drained(sent).await;

    // The core stops.
    let before = count();
    let started = Instant::now();
    stop.send(()).unwrap();
    running.await.unwrap().unwrap();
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
    let (store, writes) = Store::new(state.path()).counting_writes();
    let mdk = Mdk::new();
    let mut core = Started::on(&mdk, store);
    mdk.owner_says(DIRECT, 9, "start");
    let direct = core.prompts.recv().await.unwrap();
    let mut sent = 0;
    let mut send = |output| {
        core.outputs.send(output).unwrap();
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
            core.drained(&core.taken, at).await;
        }
    }
    core.drained(&core.taken, at).await;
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
    core.drained(&core.taken, at).await;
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
    core.drained(&mdk.heard, at).await;
    let size = size(state.path());
    println!("{chats} more chats, each sent its session item; state on disk {size} B");
    let message = || mdk.owner_says(group.as_str(), 9, "hello");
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
            let held = core.drained(&mdk.heard, at).await - started;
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

/// The agent's settings, in which its owner lets [`FRIEND`] prompt.
fn settings() -> Config {
    let settings = format!(
        "home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{OWNER}\"\n\
         prompt = {{ people = [\"{FRIEND}\"] }}\n[connector]\n"
    );
    Config::parse(&settings).unwrap()
}

/// The core running on a stand-in, and the bench's side of its harness.
struct Started {
    outputs: mpsc::UnboundedSender<Output>,
    prompts: mpsc::UnboundedReceiver<Prompt>,
    /// How far the core is with the outputs.
    taken: Arc<Mutex<Taken>>,
    stop: oneshot::Sender<()>,
    running: tokio::task::JoinHandle<Result<(), String>>,
}

impl Started {
    fn on(mdk: &Mdk, store: Store) -> Self {
        let (outputs, outputs_in) = mpsc::unbounded_channel();
        let (prompts_out, prompts) = mpsc::unbounded_channel();
        let taken = Arc::new(Mutex::new(Taken::none()));
        let driver = Harnessed {
            outputs: outputs_in,
            prompts: prompts_out,
            taken: taken.clone(),
            answered: None,
            saves: Arc::default(),
            writes: Writes::default(),
        };
        let core = Core::new(mdk.clone(), driver, &settings(), store).unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let live = Subscribed {
            events: mdk.live.subscribe(),
            since: 0,
        };
        let running = tokio::spawn(core.run(live, async {
            let _ = stopped.await;
            tokio::time::Instant::now()
        }));
        Self {
            outputs,
            prompts,
            taken,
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
    let mdk = Mdk::new();
    let groups = mdk.in_groups(50);
    let group = &groups[7];
    let mut core = Started::on(&mdk, Store::new(state.path()));
    core.drained(&mdk.heard, 0).await;
    let at_start = mdk.looks.load(SeqCst);
    assert!(at_start >= 50, "each chat's are read once, at the start");

    let at = mdk.owner_says(group.as_str(), 9, "hello");
    core.drained(&mdk.heard, at).await;
    assert_eq!(core.prompts.try_recv().unwrap().text, "hello");
    assert_eq!(mdk.looks.load(SeqCst) - at_start, 0, "reads for a message");

    let member = member_id(FRIEND);
    let joined = GroupStateChange::MemberAdded {
        member: member.clone(),
    };
    let removed = GroupStateChange::MemberRemoved { member };
    for (members, change, may_prompt) in [
        (&[AGENT, OWNER, FRIEND][..], joined, &[OWNER, FRIEND][..]),
        (&[AGENT, OWNER], removed, &[OWNER]),
    ] {
        mdk.sessions.lock().unwrap().clear();
        let at = mdk.members_change(group, members, change);
        core.drained(&mdk.heard, at).await;
        let edited = mdk.sessions.lock().unwrap().clone();
        let shown: Vec<_> = (edited.iter())
            .map(|(chat, item)| (chat, may_prompt_in(item)))
            .collect();
        let may_prompt = may_prompt.iter().map(|m| m.to_string()).collect();
        assert_eq!(shown, [(group, Some(may_prompt))]);
    }
    core.stop().await;
}

/// What the store writes for one event of the harness that ends in one message, the agent's words,
/// when the core keeps `finished` finished items and the agent is in `chats` more chats.
async fn one_message(chats: usize, finished: usize) -> Count {
    let mdk = Mdk::new();
    let groups = mdk.in_groups(chats);
    let state = tempfile::tempdir().unwrap();
    // An agent that has been at work, and whose chats have all that it sent them. Saved in one go,
    // as with debug checks each save compares all that is kept.
    let (agent, rights) = (PubKey::from(AGENT), settings().rights());
    let mut talk = Conversation::new(agent, "bench", rights, capabilities(), Saved::default());
    let direct = GroupKey::from(DIRECT);
    let heard = heard(&direct, EventKey::from("m0"), "earlier");
    let Some(Act::Prompt(prompt)) = talk.heard(heard).pop() else {
        panic!("the owner may prompt");
    };
    for n in 0..finished {
        let item = format!("earlier-{n}");
        let Output::Event(done) = event(&prompt, &item, State::Done, tool("ok"), "ok") else {
            unreachable!("an event");
        };
        talk.emitted(done);
        all_went(&mut talk, &direct);
    }
    for group in &groups {
        talk.chat_members(group, [AGENT, OWNER].map(PubKey::from).to_vec());
        all_went(&mut talk, group);
    }
    let mut saved = talk.saved().clone();
    Store::new(state.path()).save(&mut saved).unwrap();

    let (store, writes) = Store::new(state.path()).counting_writes();
    let mut core = Started::on(&mdk, store);
    core.drained(&mdk.heard, 0).await;
    let at = mdk.owner_says(DIRECT, 9, "start");
    core.drained(&mdk.heard, at).await;
    let prompt = core.prompts.try_recv().unwrap();
    let say = |item, state, body, text| {
        (core.outputs)
            .send(event(&prompt, item, state, body, text))
            .unwrap();
    };
    say("turn", State::Running, turn(), "Working");
    core.drained(&core.taken, 1).await;
    let sends = mdk.sends.load(SeqCst);
    let (count, bytes) = (writes.count(), writes.bytes());
    say(
        "words",
        State::Done,
        Body::Message(Words::default()),
        "hello",
    );
    core.drained(&core.taken, 2).await;
    assert_eq!(mdk.sends.load(SeqCst) - sends, 1, "messages");
    let wrote = Count {
        saves: 0,
        writes: writes.count() - count,
        bytes: writes.bytes() - bytes,
    };
    core.stop().await;
    wrote
}

/// MDK took all that is queued for `group`.
fn all_went(talk: &mut Conversation, group: &GroupKey) {
    while let Some((token, what)) = talk.next_send(group) {
        let (Sending::Item { key, .. } | Sending::Words { key, .. }) = &what;
        talk.sent(key, EventKey::from(token.mdk.as_str()));
    }
}

// Contract (#499): what one event of the harness writes does not grow with the chats the agent is
// in, nor with the finished items it keeps. Only the digits of what counts them differ. Regression:
// a save that writes all that is kept, or a list that is written whole.
#[tokio::test]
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
#[tokio::test]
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
