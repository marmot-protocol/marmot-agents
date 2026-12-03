//! The core across several accounts of its harness, end to end through MDK (D-193, D-194): a turn
//! a usage limit stopped moves the agent to the next account, and the core continues the turn
//! there, once, with a prompt of its own.

mod common;

use common::{Chat, World, within};
use marmot_agent::marmot;
use marmot_agent::run::{Kept, Store};
use marmot_agent_driver::{
    AccountNote, Capabilities, ChatId, Control, Driver, Emitted, FilesIn, Harness, MidTurn, Origin,
    Output, Prompt, Refusal, Sessions,
};
use marmot_agent_events::body::{Body, Session, StartedBy, Task, Turn};
use marmot_agent_events::{AgentEvent, Header, State};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// The prompts a stand-in harness was handed.
type Seen = Arc<Mutex<Vec<Prompt>>>;

/// A stand-in harness under one account: it takes every prompt and says what the test hands it.
struct Stub {
    outputs: mpsc::UnboundedReceiver<Output>,
    seen: Seen,
}

fn stub() -> (Stub, mpsc::UnboundedSender<Output>, Seen) {
    let (send, outputs) = mpsc::unbounded_channel();
    let seen = Seen::default();
    let stub = Stub {
        outputs,
        seen: seen.clone(),
    };
    (stub, send, seen)
}

impl Driver for Stub {
    fn harness(&self) -> Harness {
        Harness {
            name: "stub".into(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: true,
            mid_turn: MidTurn::Queue,
            sessions: Sessions::Core,
            resume: true,
            approvals: false,
            files_in: FilesIn::None,
            subagents: true,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        self.seen.lock().unwrap().push(prompt);
        Ok(())
    }

    async fn answer(&mut self, _answer: marmot_agent_driver::Answer) -> Result<(), Refusal> {
        Ok(())
    }

    async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
        Ok(())
    }

    async fn next_event(&mut self) -> Option<Output> {
        self.outputs.recv().await
    }
}

/// A turn in `chat`, in `state`, started by the person or by the agent.
fn turn(chat: &ChatId, turn: &str, seq: u64, state: State, by: StartedBy) -> Output {
    let body = Body::Turn(Turn {
        started_by: by,
        duration_ms: None,
        usage: None,
    });
    item(chat, turn, Some(turn), seq, state, body)
}

fn item(
    chat: &ChatId,
    item: &str,
    turn: Option<&str>,
    seq: u64,
    state: State,
    body: Body,
) -> Output {
    let header = Header {
        harness: "stub".into(),
        session: Some("s1".into()),
        turn: turn.map(Into::into),
        subagent: None,
        item: item.into(),
        seq,
        state,
        title: item.into(),
        text: item.into(),
    };
    Output::Event(Emitted {
        event: AgentEvent::new(header, body, None).unwrap(),
        chat: Some(chat.clone()),
        prompts: Vec::new(),
        settles: Vec::new(),
    })
}

/// The state the core saved.
fn kept(world: &World) -> Kept {
    Store::new(world.state.path()).load().unwrap()
}

fn names() -> Vec<String> {
    vec!["first".into(), "second".into()]
}

// A usage limit stops a turn: the core moves to the next account once the turn has ended, and
// there sends the chat's session one continuation of its own, which the person did not write;
// once that turn ends nothing more is owed (D-193, D-194).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_a_limit_stopped_goes_on_under_the_next_account() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();

    // Under the first account, the person's prompt starts a turn, and the account reaches its
    // limit in it.
    let (driver, outputs, seen) = stub();
    let store = Store::new(world.state.path());
    let core = world
        .core(driver, store)
        .with_accounts(names(), "first".into());
    let live = marmot::subscribe(&world.runtime);
    let (stop, stopped) = oneshot::channel::<()>();
    let first = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        core.run_and_return(live, stopped).await.0
    });
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let hex = world.joined(&group).await;
    let chat = Chat {
        world: &world,
        group,
        hex,
        turn: 30,
    };
    chat.say("build it").await;
    let prompt = within(30, || seen.lock().unwrap().first().cloned()).await;
    assert_eq!(prompt.origin, Origin::Person);
    let id = prompt.chat.id.clone();
    let session = Session {
        harness_version: "stub".into(),
        settings: Vec::new(),
        actions: Vec::new(),
        commands: Vec::new(),
        title: None,
        rights: None,
        label: None,
        owner: None,
    };
    outputs
        .send(item(
            &id,
            "session:s1",
            None,
            1,
            State::Running,
            Body::Session(session),
        ))
        .unwrap();
    outputs
        .send(turn(&id, "t1", 2, State::Running, StartedBy::User))
        .unwrap();
    let worker = Task {
        kind: "subagent".into(),
        description: None,
        subject: None,
    };
    outputs
        .send(item(
            &id,
            "task:worker",
            Some("t1"),
            3,
            State::Running,
            Body::Task(worker.clone()),
        ))
        .unwrap();
    let limited = AccountNote::Limited {
        chat: Some(id.clone()),
        until: None,
    };
    outputs.send(Output::Account(limited)).unwrap();
    // The turn still runs, so the core waits for it before it moves.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(!first.is_finished(), "moved while a turn was running");
    outputs
        .send(turn(&id, "t1", 4, State::Failed, StartedBy::User))
        .unwrap();
    chat.turn_at(&"t1".into(), State::Failed).await;
    // The core must still process an update from the worker after the root turn fails.
    outputs
        .send(item(
            &id,
            "task:worker",
            Some("t1"),
            5,
            State::Running,
            Body::Task(Task {
                description: Some("still working".into()),
                ..worker.clone()
            }),
        ))
        .unwrap();
    within(30, || {
        chat.items().into_iter().find(|(_, read)| {
            matches!(read.item.event.body(), Body::Task(task)
                if task.description.as_deref() == Some("still working"))
                && read.item.event.header().state == State::Running
        })
    })
    .await;
    assert!(!first.is_finished(), "moved while the subagent was running");
    outputs
        .send(item(
            &id,
            "task:worker",
            Some("t1"),
            6,
            State::Done,
            Body::Task(worker),
        ))
        .unwrap();
    within(30, || {
        chat.items().into_iter().find(|(_, read)| {
            read.item.event.header().item.as_str() == "task:worker"
                && read.item.event.header().state == State::Done
        })
    })
    .await;

    // The core ends itself, having chosen the second account and kept the turn owed.
    let ended = tokio::time::timeout(std::time::Duration::from_secs(30), first).await;
    ended.expect("the core moved").unwrap().unwrap();
    drop(stop);
    let rotation = kept(&world).rotation;
    assert_eq!(rotation.current.as_deref(), Some("second"));
    assert!(!rotation.standing("first").usable_at(now()));
    let owed = rotation.owed.get(&id.0).expect("the turn is owed");
    assert!(!owed.moved);

    // Under the second account the core continues the turn, as its own prompt.
    let (driver, outputs, seen) = stub();
    let store = Store::new(world.state.path());
    let core = world
        .core(driver, store)
        .with_accounts(names(), "second".into());
    let live = marmot::subscribe(&world.runtime);
    let (stop, stopped) = oneshot::channel::<()>();
    let second = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        core.run_and_return(live, stopped).await.0
    });
    let prompt = within(30, || seen.lock().unwrap().first().cloned()).await;
    assert_eq!(prompt.origin, Origin::Core);
    assert_eq!(prompt.chat.id, id);
    assert_eq!(
        prompt.session.as_ref().map(|session| session.as_str()),
        Some("s1")
    );
    assert!(prompt.text.contains("usage limit"), "{}", prompt.text);
    assert!(!prompt.chat.group);
    outputs
        .send(turn(&id, "t2", 7, State::Running, StartedBy::Agent))
        .unwrap();
    outputs
        .send(turn(&id, "t2", 8, State::Done, StartedBy::Agent))
        .unwrap();
    within(30, || kept(&world).rotation.owed.is_empty().then_some(())).await;
    assert_eq!(seen.lock().unwrap().len(), 1, "continued more than once");
    let _ = stop.send(());
    second.await.unwrap().unwrap();
}

fn now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_secs()
}
