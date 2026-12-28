//! One scripted harness for the core's tests. The test says what it is called and what it can do,
//! hands the core its events, and sees what the core handed it. It takes everything at once,
//! unless the test says otherwise.

use super::taken::Taken;
use futures_util::future::BoxFuture;
use marmot_agent_driver::{
    Answer, Capabilities, ChatId, Connector, Control, Driver, Emitted, Exit, FilesIn, Harness,
    MidTurn, Next, Note, Output, Prompt, Refusal, Sessions,
};
use marmot_agent_events::body::{Body, Message, StartedBy, Turn};
use marmot_agent_events::{AgentEvent, Header, State};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// A harness that takes prompts and can do nothing else, for a test to add to.
pub fn plain() -> Capabilities {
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

/// Something the core handed the harness.
#[derive(Clone)]
pub enum Handed {
    Prompt(Prompt),
    Answer(Answer),
    Control(Control),
    /// How a file went that the harness asked to send, by the id it asked under.
    File(String, Result<(), Refusal>),
}

/// How the harness takes something it was handed.
pub enum Takes {
    Now,
    After(Duration),
    Refuses(Refusal),
    /// It has it, and never says so.
    Never,
}

/// A harness called `name`, as the core drives it, and the test's hold on it.
pub fn scripted(name: &str, capabilities: Capabilities) -> (Scripted, Script) {
    let (send, outputs) = mpsc::unbounded_channel();
    let script = Script {
        name: name.into(),
        handed: Arc::default(),
        took: Arc::default(),
        outputs: Arc::new(Mutex::new(Some(send))),
        taken: Arc::default(),
        notes: Arc::default(),
        seq: Arc::default(),
    };
    let driver = Scripted {
        script: script.clone(),
        capabilities,
        connector: None,
        restarts: false,
        exit: None,
        arrived: None,
        ready: Box::new(|_| true),
        not_ready: Vec::new(),
        takes: Box::new(|_| Takes::Now),
        first: None,
        outputs,
    };
    (driver, script)
}

/// A scripted harness, as the core drives it.
pub struct Scripted {
    script: Script,
    capabilities: Capabilities,
    connector: Option<Connector>,
    restarts: bool,
    exit: Option<Exit>,
    arrived: Option<Instant>,
    ready: Box<dyn FnMut(Next) -> bool + Send>,
    /// The chats it said no about, until the core has read that it may ask again.
    not_ready: Vec<ChatId>,
    takes: Box<dyn FnMut(&Handed) -> Takes + Send>,
    first: Option<Box<dyn FnMut() -> BoxFuture<'static, ()> + Send>>,
    outputs: mpsc::UnboundedReceiver<Output>,
}

impl Scripted {
    /// Asks `takes` how it takes each thing it is handed. The harness may also react in there, by
    /// saying something.
    pub fn takes(mut self, takes: impl FnMut(&Handed) -> Takes + Send + 'static) -> Self {
        self.takes = Box::new(takes);
        self
    }

    /// Asks `ready` whether it is ready for each thing. Once it is, after a no, the test has it say
    /// so ([`Output::AskAgain`]), and until the core has read that, the answer stays no.
    pub fn ready_when(mut self, ready: impl FnMut(Next) -> bool + Send + 'static) -> Self {
        self.ready = Box::new(ready);
        self
    }

    /// Does `first` each time the core asks it for its next output.
    pub fn first(mut self, first: impl FnMut() -> BoxFuture<'static, ()> + Send + 'static) -> Self {
        self.first = Some(Box::new(first));
        self
    }

    /// The harness is behind `connector`, a program of its own.
    pub fn connected(mut self, connector: Connector) -> Self {
        self.connector = Some(connector);
        self
    }

    /// Only a restart ends a turn that it does not stop.
    pub fn restarts(mut self) -> Self {
        self.restarts = true;
        self
    }

    /// Once the harness has ended, this is how it went.
    pub fn exits(mut self, exit: Option<Exit>) -> Self {
        self.exit = exit;
        self
    }

    /// All that it says reached it at `at` ([`Driver::arrived`]), however late the core reads it.
    pub fn arrived_at(mut self, at: Instant) -> Self {
        self.arrived = Some(at);
        self
    }

    async fn handed(&mut self, handed: Handed) -> Result<(), Refusal> {
        self.script.handed.lock().unwrap().push(handed.clone());
        match (self.takes)(&handed) {
            Takes::Now => {}
            Takes::After(wait) => tokio::time::sleep(wait).await,
            Takes::Refuses(refusal) => return Err(refusal),
            Takes::Never => std::future::pending().await,
        }
        self.script.took.lock().unwrap().push(handed);
        Ok(())
    }
}

impl Driver for Scripted {
    fn harness(&self) -> Harness {
        Harness {
            name: self.script.name.clone(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    fn connector(&self) -> Option<Connector> {
        self.connector.clone()
    }

    fn ready(&mut self, next: Next<'_>) -> bool {
        let ready = (self.ready)(next) && !self.not_ready.contains(next.chat());
        if !ready {
            self.not_ready.push(next.chat().clone());
        }
        ready
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        self.handed(Handed::Prompt(prompt)).await
    }

    async fn answer(&mut self, answer: Answer) -> Result<(), Refusal> {
        self.handed(Handed::Answer(answer)).await
    }

    async fn control(&mut self, control: Control) -> Result<(), Refusal> {
        self.handed(Handed::Control(control)).await
    }

    fn restart_ends_turns(&self) -> bool {
        self.restarts
    }

    fn give_up(&mut self) {
        self.script.end();
    }

    async fn next_event(&mut self) -> Option<Output> {
        if let Some(first) = &mut self.first {
            first().await;
        }
        self.script.taken.lock().unwrap().waits();
        // What is there goes at once, as from a real driver's own queue. A channel that is waited on
        // looks empty once tokio's budget for the task is used up, and gives way in the core's place.
        let output = match self.outputs.try_recv() {
            Ok(output) => output,
            Err(_) => self.outputs.recv().await?,
        };
        self.script.taken.lock().unwrap().took_one();
        if let Output::AskAgain(chat) = &output {
            self.not_ready.retain(|no| no != chat);
        }
        Some(output)
    }

    fn arrived(&self) -> Option<Instant> {
        self.arrived
    }

    async fn exit(&mut self) -> Option<Exit> {
        self.exit
    }

    fn notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut *self.script.notes.lock().unwrap())
    }

    async fn file_sent(&mut self, id: String, result: Result<(), Refusal>) {
        let _ = self.handed(Handed::File(id, result)).await;
    }
}

/// The test's hold on a scripted harness: what it says, and what it was handed. The harness goes
/// on when this is dropped.
#[derive(Clone)]
pub struct Script {
    name: String,
    handed: Arc<Mutex<Vec<Handed>>>,
    /// What it has taken of that: the core waits for it no longer.
    took: Arc<Mutex<Vec<Handed>>>,
    /// Where its outputs go, until it ends.
    outputs: Arc<Mutex<Option<mpsc::UnboundedSender<Output>>>>,
    /// How far the core is with its outputs.
    pub taken: Arc<Mutex<Taken>>,
    /// What it has for the core's log.
    pub notes: Arc<Mutex<Vec<Note>>>,
    seq: Arc<AtomicU64>,
}

impl Script {
    /// Hands the core an event, or a file to send.
    pub fn emit(&self, output: impl Into<Output>) {
        let outputs = self.outputs.lock().unwrap();
        let outputs = outputs.as_ref().expect("the harness has not ended");
        outputs.send(output.into()).expect("the core drives it");
    }

    /// Emits `event` in `chat`, where it responds to no prompt.
    pub fn show(&self, chat: &ChatId, event: AgentEvent) {
        self.emit(Emitted {
            event,
            chat: Some(chat.clone()),
            prompts: Vec::new(),
            settles: Vec::new(),
        });
    }

    /// Emits an item of the harness's turn `n`, which answers `prompt`, in its one session.
    pub fn say(&self, prompt: &Prompt, n: usize, item: &str, state: State, body: Body, text: &str) {
        self.emit(self.item(prompt, n, item, state, body, text));
    }

    /// The item that [`Script::say`] emits.
    pub fn item(
        &self,
        prompt: &Prompt,
        n: usize,
        item: &str,
        state: State,
        body: Body,
        text: &str,
    ) -> Emitted {
        let header = Header {
            harness: self.name.clone(),
            session: Some("s1".into()),
            turn: Some(format!("t{n}").into()),
            subagent: None,
            item: format!("{item}{n}").into(),
            seq: self.seq.fetch_add(1, SeqCst) + 1,
            state,
            title: item.into(),
            text: text.into(),
        };
        // Only a turn names the prompts it responds to.
        let prompts = match body {
            Body::Turn(_) => vec![prompt.message.clone()],
            _ => Vec::new(),
        };
        Emitted {
            event: AgentEvent::new(header, body, None).unwrap(),
            chat: Some(prompt.chat.id.clone()),
            prompts,
            settles: Vec::new(),
        }
    }

    /// The harness goes, once the core has what it emitted.
    pub fn end(&self) {
        self.outputs.lock().unwrap().take();
    }

    /// The prompts it was handed, oldest first, as everything below.
    pub fn prompts(&self) -> Vec<Prompt> {
        self.of(|handed| match handed {
            Handed::Prompt(prompt) => Some(prompt.clone()),
            _ => None,
        })
    }

    /// The texts of the prompts.
    pub fn texts(&self) -> Vec<String> {
        self.prompts().into_iter().map(|p| p.text).collect()
    }

    /// The texts of the prompts that it has taken, and the core waits for no longer.
    pub fn texts_taken(&self) -> Vec<String> {
        let took = self.took.lock().unwrap();
        (took.iter())
            .filter_map(|taken| match taken {
                Handed::Prompt(prompt) => Some(prompt.text.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn answers(&self) -> Vec<Answer> {
        self.of(|handed| match handed {
            Handed::Answer(answer) => Some(answer.clone()),
            _ => None,
        })
    }

    pub fn controls(&self) -> Vec<Control> {
        self.of(|handed| match handed {
            Handed::Control(control) => Some(control.clone()),
            _ => None,
        })
    }

    /// How each file went that it asked to send, by the id it asked under.
    pub fn files(&self) -> Vec<(String, Result<(), Refusal>)> {
        self.of(|handed| match handed {
            Handed::File(id, result) => Some((id.clone(), result.clone())),
            _ => None,
        })
    }

    fn of<T>(&self, pick: impl Fn(&Handed) -> Option<T>) -> Vec<T> {
        (self.handed.lock().unwrap().iter())
            .filter_map(pick)
            .collect()
    }
}

/// A turn a person started.
pub fn turn() -> Body {
    Body::Turn(Turn {
        started_by: StartedBy::User,
        duration_ms: None,
        usage: None,
    })
}

/// A harness that answers every prompt with "echo: " and the prompt's text, in one turn, and
/// counts the prompts it was given.
pub fn echo(prompts: Arc<AtomicUsize>) -> Scripted {
    let (driver, harness) = scripted("echo", plain());
    driver.takes(move |handed| {
        if let Handed::Prompt(prompt) = handed {
            let n = prompts.fetch_add(1, SeqCst) + 1;
            let words = format!("echo: {}", prompt.text);
            let message = Body::Message(Message::default());
            harness.say(prompt, n, "turn", State::Running, turn(), "Working");
            harness.say(prompt, n, "words", State::Done, message, &words);
            harness.say(prompt, n, "turn", State::Done, turn(), "Done");
        }
        Takes::Now
    })
}
