//! One scripted harness for the core's tests. The test says what it is called and what it can do,
//! hands the core its events, and sees what the core handed it. It takes everything at once,
//! unless the test says otherwise.

use marmot_agent_driver::{
    Answer, Capabilities, ChatId, Connector, Control, Driver, Emitted, FilesIn, Harness, MidTurn,
    Output, Prompt, Refusal, Sessions,
};
use marmot_agent_events::body::{Body, Message, StartedBy, Turn};
use marmot_agent_events::{AgentEvent, Header, State};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
        outputs: Arc::new(Mutex::new(Some(send))),
        seq: Arc::default(),
    };
    let driver = Scripted {
        script: script.clone(),
        capabilities,
        connector: None,
        restarts: false,
        takes: Box::new(|_| Takes::Now),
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
    takes: Box<dyn FnMut(&Handed) -> Takes + Send>,
    outputs: mpsc::UnboundedReceiver<Output>,
}

impl Scripted {
    /// Asks `takes` how it takes each thing it is handed. The harness may also react in there, by
    /// saying something.
    pub fn takes(mut self, takes: impl FnMut(&Handed) -> Takes + Send + 'static) -> Self {
        self.takes = Box::new(takes);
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

    async fn handed(&mut self, handed: Handed) -> Result<(), Refusal> {
        self.script.handed.lock().unwrap().push(handed.clone());
        match (self.takes)(&handed) {
            Takes::Now => Ok(()),
            Takes::After(wait) => {
                tokio::time::sleep(wait).await;
                Ok(())
            }
            Takes::Refuses(refusal) => Err(refusal),
            Takes::Never => std::future::pending().await,
        }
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
        self.outputs.recv().await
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
    /// Where its outputs go, until it ends.
    outputs: Arc<Mutex<Option<mpsc::UnboundedSender<Output>>>>,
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
        self.of(|handed| match handed {
            Handed::Prompt(prompt) => Some(prompt.text.clone()),
            _ => None,
        })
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

    /// How each file went that it asked to send.
    pub fn files(&self) -> Vec<Result<(), Refusal>> {
        self.of(|handed| match handed {
            Handed::File(_, result) => Some(result.clone()),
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
