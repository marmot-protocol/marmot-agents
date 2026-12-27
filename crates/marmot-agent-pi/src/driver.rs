//! The transport: runs one Pi for each chat, feeds each chat's translator, and is the driver the
//! core holds.
//!
//! Pi in RPC mode holds one session at a time, so each chat gets a Pi process of its own, started
//! when the chat first needs it. A session is resumed by starting Pi with `--session <id>`. A
//! task reads each Pi's output into one channel, so the driver waits on every chat at once, and a
//! wait that is dropped loses nothing. Another task writes to each Pi, so a record the driver sends
//! while it reads is written whole even if the wait is dropped.
//!
//! Every record the driver sends is fed to the chat's translator too, once it has been written, so
//! the translator learns what was sent the same way whoever sent it, and an answer that never
//! reached Pi does not show as given. A request returns once its record has been written
//! to Pi, and does not wait for Pi to respond: Pi acknowledges a prompt only after an extension's
//! command or input handler has finished, and such a handler can be waiting for an answer to a
//! question, which the core can take only once the request has returned. Pi's response is read
//! like any record, and says what came of the request: for a prompt, the turn it joins.
//!
//! A Pi that starts is asked what the session item shows, and what comes next in its chat waits
//! until it has answered. The core asks first whether the driver is ready ([`Driver::ready`]), and
//! the driver goes on reading, so that only that chat waits (D-244).
//!
//! Pi is waited for only until the driver's patience runs out ([`PATIENCE`] unless set). One that
//! has not come up by then is stopped, and so is one that has not read a record. The task that
//! writes to a chat's Pi keeps that deadline itself and says once what came of the record: written
//! in full, or not, in which case it has already let go of Pi's standard input and of everything
//! queued behind the record. A Pi that has not read it by then has stopped working (D-066, D-098):
//! that chat's Pi is stopped, and the request is refused as failed. The chat's next prompt starts a
//! new Pi; other chats' Pis run on.
//!
//! Every Pi the driver starts loads the driver's own extension, which gives Pi a tool, `send_file`
//! (D-090). Pi's RPC mode lets a client add no tool, so the tool asks the driver through Pi's
//! extension UI, in an `input` dialog titled [`SEND_FILE_REQUEST`]. The driver takes that dialog
//! as the request: it never reaches the translator, and so never shows as a question. It hands the
//! core a [`SendFile`], and answers the dialog with how the send went, which the tool gives the
//! model as its result. The tool call itself shows as a `tool` item, from Pi's own records.

use crate::translate::DIALOGS;
use crate::{Direction, Translator};
use marmot_agent_driver::{
    Action, Answer, Capabilities, ChatId, Control, Driver, EXIT_WAIT, Emitted, Exit, FilesIn,
    Harness, MessageId, MidTurn, Next, Note, Output, Prompt, Ready, Reason, Refusal, RequestId,
    STOP_HEARD, SendFile, Sessions, Unknown, Unstarted, Waits, mended,
};
use marmot_agent_events::{AgentEvent, Body, State};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// The environment variable that names the chat a Pi serves, as a hash of the chat's id in
/// lowercase hex. A script that runs Pi elsewhere, such as `tools/pi/pi.sh`, keeps each chat's
/// sessions apart by it.
pub const CHAT_VARIABLE: &str = "MARMOT_AGENT_CHAT";

/// The environment variable that names the driver's extension file, which each Pi is started with
/// (`--extension <it>`). A script that runs Pi elsewhere makes that file readable there:
/// `tools/pi/pi.sh` mounts it read-only at the same path.
pub const EXTENSION_VARIABLE: &str = "MARMOT_AGENT_PI_EXTENSION";

/// The driver's extension, which gives Pi the `send_file` tool. It is built into the driver and
/// written out when the driver starts.
const EXTENSION: &str = include_str!("../extension/send-file.ts");

/// The title of the dialog the extension's `send_file` tool asks the driver in.
pub const SEND_FILE_REQUEST: &str = "marmot-agent send_file";

/// What the chat is told when Pi cannot open a session that held messages: its file has gone, or
/// Pi stopped as it started.
const HISTORY_GONE: &str = "Pi could not open this session's history, which may have been deleted. Start a new session to go on.";

/// How long a Pi that was asked to stop has before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// How long Pi has, unless set, to say its version, to answer what the session item shows as it
/// starts, and to read a record. Pi 1.6.0 reads its standard input only once its extensions'
/// start-up handlers have finished, so one that waits for an answer would never let it answer.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// How Pi is run.
#[derive(Clone)]
pub struct Setup {
    /// The program: `pi`, or a script that runs Pi somewhere else, such as in a container.
    pub program: String,
    /// Arguments that go before Pi's own, for such a script.
    pub args: Vec<String>,
    /// The working folder.
    pub cwd: PathBuf,
    /// The file the driver keeps, one id a line, the sessions it has seen hold a message, so that
    /// after a restart it still tells a session whose file was deleted from one that never had
    /// one. Created if missing.
    pub held: PathBuf,
}

/// Leaves out the program, its arguments, the working folder and the file of sessions, which
/// hold paths, such as the model key file's: a path is not logged (D-071).
impl fmt::Debug for Setup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Setup")
            .field("args", &self.args.len())
            .finish_non_exhaustive()
    }
}

impl Setup {
    /// The command that runs a chat's Pi in `folder`, the chat's, or else the setup's own (D-101),
    /// with the driver's `extension`.
    fn command(&self, chat: &ChatId, folder: Option<&Path>, extension: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .current_dir(folder.unwrap_or(&self.cwd))
            .env(CHAT_VARIABLE, chat_key(chat))
            .env(EXTENSION_VARIABLE, extension)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Pi writes diagnostics there, which can hold paths and words from the chat (D-071).
            .stderr(Stdio::null());
        command
    }
}

/// The name a chat's own state goes by: a hash of its id, so the id itself is not in it.
fn chat_key(chat: &ChatId) -> String {
    Sha256::digest(chat.0.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What was read from one chat's Pi.
struct Line {
    chat: ChatId,
    generation: u64,
    read: Read,
    /// When it was read from Pi.
    at: std::time::Instant,
}

/// What can be read from a Pi.
enum Read {
    /// A line it wrote.
    Text(String),
    /// It closed its output.
    Closed,
    /// It closed its output as it started, and this is how it ended.
    Ended(Option<ExitStatus>),
}

/// Hands the driver what is read from one chat's Pi.
#[derive(Clone)]
struct Report {
    chat: ChatId,
    generation: u64,
    sender: mpsc::UnboundedSender<Line>,
    /// [`Pi::stamping`].
    stamping: std::sync::Arc<std::sync::Mutex<()>>,
}

impl Report {
    /// Stamps a line and sends it as one step, so lines reach the channel in the order they were
    /// stamped, whichever chat's Pi they came from. False once the driver has gone.
    fn send(&self, read: Read) -> bool {
        let _order = self
            .stamping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let line = Line {
            chat: self.chat.clone(),
            generation: self.generation,
            read,
            at: now(),
        };
        self.sender.send(line).is_ok()
    }
}

/// What shows that a control has had its effect.
#[derive(Clone)]
enum Effect {
    /// The turn it interrupted has ended.
    TurnEnded(String),
    /// The session item shows this setting with this value.
    Setting(String, String),
    /// A session other than this one is running.
    NewSession(Option<String>),
    /// A compaction has ended.
    Compacted,
}

/// What a command the driver sent waits for from Pi's response.
enum Waiting {
    /// One of the questions a starting Pi is asked ([`Pi::OPEN`]).
    Start,
    /// A prompt. The response says whether a run started for it, or it joined the running one,
    /// or an extension handled it.
    Prompt(MessageId),
    /// A control, which a refusal settles. What its success leads to comes after.
    Control(RequestId, Then),
}

/// What a control's successful response leads to.
#[derive(Clone, Copy)]
enum Then {
    /// Nothing: an event Pi sends shows the effect.
    Nothing,
    /// The session item shows the setting. Pi says nothing when a setting keeps its value, so
    /// the item is shown again if nothing has settled the control yet.
    ShowSession,
    /// A new session has started: the driver asks what its session item shows.
    Reopen,
}

/// A Pi that starts, until it has answered everything the session item shows.
struct Start {
    /// The session it is to come up in, if one is wanted, and how it takes that up.
    session: Option<(String, Resume)>,
    /// How many of the questions it has answered ([`Pi::OPEN`]).
    answered: usize,
    /// When it has had long enough.
    due: std::time::Instant,
}

/// How a starting Pi takes up a session.
#[derive(Clone, Copy, PartialEq)]
enum Resume {
    /// Opens the session's file, and exits if there is none.
    Open,
    /// Opens the session's file, or starts an empty session with that id if there is none.
    Create,
}

/// A record to write to a Pi, by when, and who waits to hear what came of it.
struct Write {
    bytes: Vec<u8>,
    deadline: Instant,
    written: oneshot::Sender<Written>,
}

/// What came of a record handed to the task that writes to a Pi. It says so once, and only after
/// it is settled: a record not written in full by its deadline never reaches Pi whole, as the task
/// has dropped Pi's standard input, and its queue, before it says so.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Written {
    /// Every byte, the record's last newline included, is in the pipe.
    Yes,
    /// Pi's input closed: it has gone.
    Failed,
    /// Pi did not read it by the deadline: it has stopped reading.
    Stalled,
}

/// A running Pi.
struct Process {
    writes: mpsc::UnboundedSender<Write>,
    report: Report,
    child: Option<Child>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Process {
    /// How a Pi that closed its output ended. One that has not within a moment is stopped, as it
    /// is dropped.
    async fn ended(mut self) -> Option<ExitStatus> {
        let child = self.child.as_mut()?;
        tokio::time::timeout(EXIT_WAIT, child.wait())
            .await
            .ok()?
            .ok()
    }
}

/// Stops Pi: its standard input closes, and the program gets SIGTERM, then SIGKILL if it has not
/// gone within [`STOP_GRACE`]. A script that runs Pi elsewhere cleans up on SIGTERM:
/// `tools/pi/pi.sh` kills its container, which SIGKILL would leave running whatever Pi was doing.
impl Drop for Process {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort(); // the writer holds Pi's standard input
        let Some(mut child) = self.child.take() else {
            return;
        };
        let pid = (child.id())
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        if let Some(pid) = pid {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if tokio::time::timeout(STOP_GRACE, child.wait())
                    .await
                    .is_err()
                {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                }
            });
        }
    }
}

/// One chat: its Pi, its translator, and what waits on Pi.
#[derive(Default)]
struct Chat {
    translator: Translator,
    process: Option<Process>,
    /// Which Pi the chat is on: lines from an earlier one are dropped.
    generation: u64,
    /// Controls waiting for their effect.
    effects: Vec<(RequestId, Effect)>,
    /// Commands sent that Pi has not responded to, by id.
    waiting: HashMap<String, Waiting>,
    /// Prompts Pi started a run for, or steered into a run not yet named: the next turn responds
    /// to them.
    pending: Vec<MessageId>,
    /// The prompts the running turn responds to.
    prompts: Vec<MessageId>,
    /// The turn `prompts` belong to.
    turn: Option<String>,
    /// The chat's Pi is starting: what comes next in the chat waits for it.
    start: Option<Start>,
    /// The folder the chat's Pi was started in, when the chat chose one (D-101).
    folder: Option<PathBuf>,
}

/// A file the agent asked to send, waiting for the core to say how it went.
struct FileCall {
    chat: ChatId,
    /// The Pi that asked: an answer goes only to it.
    generation: u64,
    /// The id of the extension's dialog, which the answer names.
    dialog: String,
}

impl Chat {
    /// Takes a control off the list of those waiting for their effect; false if it was not there.
    fn unsettled(&mut self, request: &RequestId) -> bool {
        let before = self.effects.len();
        self.effects.retain(|(r, _)| r != request);
        self.effects.len() != before
    }
}

/// The Pi driver: a Pi for each chat of one agent.
pub struct Pi {
    setup: Setup,
    version: Option<String>,
    chats: HashMap<ChatId, Chat>,
    /// Every session a chat has had, or was to resume, and the chat: a session belongs to its chat
    /// for good.
    owners: HashMap<String, ChatId>,
    /// Sessions known to have held a message, so Pi has written their file: those in the setup's
    /// file, and those seen since.
    held: HashSet<String>,
    /// The setup's file lacks some of `held`, since a write to it failed: it is written whole at
    /// the next session seen to hold a message.
    unsaved: bool,
    lines: mpsc::UnboundedReceiver<Line>,
    sender: mpsc::UnboundedSender<Line>,
    /// Held while a reader stamps a line and sends it, and while [`Pi::arrival`] looks, so that no
    /// line is stamped and not yet sent when it does: each chat's Pi has a reader task of its own,
    /// and on a runtime of several threads two could otherwise send out of the order they stamped.
    stamping: std::sync::Arc<std::sync::Mutex<()>>,
    /// Lines taken off `lines` to see when the oldest reached the driver, and not yet handled:
    /// handled next, in order ([`Pi::arrival`]).
    backlog: VecDeque<Line>,
    /// Events, and files to send, read and not yet handed to the core.
    ready: Ready,
    /// The chats that wait for their Pi to start.
    waits: Waits,
    /// When the line being taken now was read from its Pi, for what it makes ready.
    read_at: Option<std::time::Instant>,
    /// Files the agent asked to send that the core has not answered for, by the driver's id.
    files: HashMap<String, FileCall>,
    /// The folder that holds the driver's extension, removed with the driver.
    extension: tempfile::TempDir,
    next_id: u64,
    /// How long a chat waits for its Pi to start, and a request for its record to be written.
    patience: Duration,
    /// The kinds of record the driver does not know, from every chat.
    unknown: Unknown,
    /// What the core's log is to say of a chat's Pi that went or did not start ([`Pi::tell`]).
    notes: mpsc::UnboundedReceiver<Note>,
    noting: mpsc::UnboundedSender<Note>,
}

impl Pi {
    /// Asks Pi its version, which RPC does not say, and is ready to start a Pi for each chat.
    pub async fn start(setup: Setup) -> Result<Self, Unstarted> {
        let mut command = Command::new(&setup.program);
        command
            .args(&setup.args)
            .arg("--version")
            .current_dir(&setup.cwd)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(PATIENCE, command.output()).await;
        let output = output.map_err(|_| Unstarted::Silent)?;
        let output = output.map_err(|error| Unstarted::run_in(&setup.cwd, &error))?;
        if !output.status.success() {
            return Err(Unstarted::Ended(Some(output.status)));
        }
        let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
        // A folder of the driver's own, which only its user can open, holds the extension.
        let extension = tempfile::Builder::new()
            .prefix("marmot-agent-pi-")
            .tempdir()?;
        std::fs::write(extension.path().join("send-file.ts"), EXTENSION)?;
        let held = match std::fs::read_to_string(&setup.held) {
            Ok(text) => text.lines().map(String::from).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
            Err(e) => return Err(e.into()),
        };
        let (sender, lines) = mpsc::unbounded_channel();
        let (noting, notes) = mpsc::unbounded_channel();
        Ok(Self {
            setup,
            version: (!version.is_empty()).then_some(version),
            chats: HashMap::new(),
            owners: HashMap::new(),
            held,
            unsaved: false,
            lines,
            sender,
            stamping: std::sync::Arc::default(),
            backlog: VecDeque::new(),
            ready: Ready::default(),
            waits: Waits::default(),
            read_at: None,
            files: HashMap::new(),
            extension,
            next_id: 1,
            patience: PATIENCE,
            unknown: Unknown::default(),
            notes,
            noting,
        })
    }

    /// How long a chat's Pi has to start, and to read a record, before it is stopped: [`PATIENCE`]
    /// unless set.
    pub fn set_patience(&mut self, patience: Duration) {
        self.patience = patience;
    }

    /// Notes that a session has held a message, here and in the setup's file, so that the driver
    /// knows it after a restart. A note that cannot be written is tried again, with every other,
    /// the next time a session is seen to hold a message.
    fn hold(&mut self, session: &str) {
        if !self.held.insert(session.to_string()) && !self.unsaved {
            return;
        }
        // After a failed write, a new line first ends any part of one it left.
        let text: String = if self.unsaved {
            std::iter::once("\n".to_string())
                .chain(self.held.iter().map(|s| format!("{s}\n")))
                .collect()
        } else {
            format!("{session}\n")
        };
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600); // like the core's own state
        let file = options.open(&self.setup.held);
        let written = file.and_then(|mut file| {
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            file.sync_data()
        });
        self.unsaved = written.is_err();
    }

    fn id(&mut self) -> String {
        let id = self.next_id;
        self.next_id += 1;
        id.to_string()
    }

    /// Starts the chat's Pi in `folder`, on `session` if one is named, and asks it the first of the
    /// questions. What comes of it is read like all it writes: [`Pi::answered`] says that it is
    /// up, and [`Pi::unstarted`] that it did not come up.
    fn spawn(
        &mut self,
        chat: &ChatId,
        session: Option<(String, Resume)>,
        folder: Option<&Path>,
    ) -> Result<(), Unstarted> {
        let extension = self.extension.path().join("send-file.ts");
        let mut command = self.setup.command(chat, folder, &extension);
        command
            .args(["--mode", "rpc"])
            .arg("--extension")
            .arg(&extension);
        if let Some((session, resume)) = &session {
            let flag = match resume {
                Resume::Open => "--session",
                Resume::Create => "--session-id",
            };
            command.args([flag, session]);
        }
        let mut child = command.spawn().map_err(|error| {
            let folder = folder.unwrap_or(&self.setup.cwd);
            Unstarted::run_in(folder, &error)
        })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(Unstarted::Io(io::ErrorKind::BrokenPipe));
        };
        let version = self.version.clone();
        let c = self.chats.entry(chat.clone()).or_default();
        c.generation += 1;
        c.translator.set_version(version);
        let report = Report {
            chat: chat.clone(),
            generation: c.generation,
            sender: self.sender.clone(),
            stamping: self.stamping.clone(),
        };
        let reading = report.clone();
        let reader = tokio::spawn(async move {
            // Split on LF only, as Pi's framing asks: tokio's lines do.
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(text)) = lines.next_line().await {
                if !reading.send(Read::Text(mended(text))) {
                    return;
                }
            }
            reading.send(Read::Closed);
        });
        let (writes, queue) = mpsc::unbounded_channel::<Write>();
        let writer = tokio::spawn(write_records(stdin, queue));
        c.process = Some(Process {
            writes,
            report,
            child: Some(child),
            reader,
            writer,
        });
        c.start = Some(Start {
            session,
            answered: 0,
            due: now() + self.patience,
        });
        c.folder = folder.map(Path::to_path_buf);
        self.ask(chat);
        Ok(())
    }

    /// The questions about what the session item shows: the state, the models, the thinking
    /// levels and the commands.
    const OPEN: [&str; 4] = [
        "get_state",
        "get_available_models",
        "get_available_thinking_levels",
        "get_commands",
    ];

    /// Asks a starting Pi the next question, if one is left. One that cannot be asked has gone, and
    /// its output's end says so.
    fn ask(&mut self, chat: &ChatId) {
        let start = self.chats.get(chat).and_then(|c| c.start.as_ref());
        let Some(command) = start.and_then(|start| Self::OPEN.get(start.answered)) else {
            return;
        };
        let id = self.id();
        let record = json!({"id": id, "type": command}).to_string();
        if (self.send(chat, Some((&id, Waiting::Start)), &record)).is_ok() {
            self.feed(chat, Direction::Out, &record, Vec::new());
        }
    }

    /// A starting Pi answered a question. After the last one it is up. The state comes first, and
    /// must name a session, the one wanted if one is. It is checked before the translator reads it:
    /// a Pi in another session must not replace the chat's.
    fn answered(&mut self, chat: &ChatId, response: &str) {
        let c = self.chats.get_mut(chat).expect("a chat that was read");
        let Some(start) = &mut c.start else {
            return;
        };
        if start.answered == 0 {
            let state: Value = serde_json::from_str(response).unwrap_or(Value::Null);
            let now = state["data"]["sessionId"].as_str();
            let wanted = start.session.as_ref().map(|(session, _)| session.as_str());
            if now.is_none() || wanted.is_some_and(|w| now != Some(w)) {
                self.unstarted(chat, Unstarted::Session);
                return;
            }
        }
        start.answered += 1;
        let up = start.answered == Self::OPEN.len();
        let start = c.start.take_if(|_| up);
        self.feed(chat, Direction::In, response, Vec::new());
        if let Some((session, Resume::Open)) = start.and_then(|start| start.session) {
            self.hold(&session); // Pi found its file
        }
        self.ask(chat);
    }

    /// The chat's Pi did not come up, and is stopped. The message it was started for is refused. A
    /// new session it was started for is settled by an error, and a message behind that one gets a
    /// Pi of its own.
    ///
    /// Pi writes a session's file only once it holds a message. A session that never did, such as
    /// a new one the core restarted after, is made again, empty, with its id. One known to have
    /// held a message, even before a restart, is not: its history is gone, and the chat is told.
    fn unstarted(&mut self, chat: &ChatId, mut why: Unstarted) {
        let c = self.chats.get_mut(chat).expect("a chat");
        let (start, folder) = (c.start.take(), c.folder.clone());
        let for_message = c.effects.is_empty();
        drop(c.process.take());
        self.close(chat);
        let mut detail = None;
        if let (Unstarted::Ended(_), Some((session, Resume::Open))) =
            (why, start.and_then(|start| start.session))
        {
            if self.held.contains(&session) {
                detail = Some(HISTORY_GONE.into());
            } else {
                match self.spawn(chat, Some((session, Resume::Create)), folder.as_deref()) {
                    Ok(()) => return,
                    Err(again) => why = again,
                }
            }
        }
        let refusal = self.not_started(why);
        if for_message {
            self.waits.refuse(chat, Refusal { detail, ..refusal });
        }
    }

    /// Hands a record to the chat's Pi, to be written within the patience. A command with an id
    /// waits as `waiting` says. What is given back says, once it is settled, what came of the
    /// record. The caller feeds the record to the translator once it is written.
    fn send(
        &mut self,
        chat: &ChatId,
        command: Option<(&str, Waiting)>,
        text: &str,
    ) -> Result<oneshot::Receiver<Written>, Refusal> {
        let deadline = Instant::now() + self.patience;
        let Some(c) = self.chats.get_mut(chat) else {
            return Err(Refusal::new(Reason::Failed));
        };
        let Some(process) = c.process.as_ref() else {
            return Err(Refusal::new(Reason::Failed));
        };
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\n');
        let (written, done) = oneshot::channel();
        let write = Write {
            bytes,
            deadline,
            written,
        };
        if process.writes.send(write).is_err() {
            return Err(Refusal::new(Reason::Failed));
        }
        if let Some((id, waiting)) = command {
            c.waiting.insert(id.to_string(), waiting);
        }
        Ok(done)
    }

    /// Hands a record to the chat's Pi, waits until it is written, and only then feeds it to the
    /// chat's translator; the events it makes settle `settles`. If it could not be written,
    /// nothing waits for its response and the translator never sees it: an answer that did not
    /// reach Pi leaves its question waiting, to be closed unanswered when Pi's end is read.
    async fn hand(
        &mut self,
        chat: &ChatId,
        command: Option<(&str, Waiting)>,
        text: &str,
        settles: Vec<RequestId>,
    ) -> Result<(), Refusal> {
        self.write(chat, command, text).await?;
        self.feed(chat, Direction::Out, text, settles);
        Ok(())
    }

    /// Hands a record to the chat's Pi and waits to hear what came of it. If it was not written,
    /// nothing waits for its response.
    ///
    /// A Pi that has not read the record within the patience has stopped working (D-066,
    /// D-098): the task that writes to it has already let go of its input, so the record never
    /// reaches it or a later Pi. It is stopped, and what it left open is closed. The request is
    /// refused, and so does not also count as one of the controls the stop fails, or as a prompt
    /// Pi had not taken.
    async fn write(
        &mut self,
        chat: &ChatId,
        command: Option<(&str, Waiting)>,
        text: &str,
    ) -> Result<(), Refusal> {
        let id = command.as_ref().map(|(id, _)| id.to_string());
        let done = self.send(chat, command, text)?;
        // The writer says by the deadline; if it is gone, so is Pi.
        let written = done.await.unwrap_or(Written::Failed);
        if written == Written::Yes {
            return Ok(());
        }
        if let Some(c) = self.chats.get_mut(chat)
            && let Some(id) = id
        {
            c.waiting.remove(&id);
        }
        if written == Written::Stalled {
            self.stopped(chat); // Pi stopped reading
            self.tell(std::future::ready(Note::Went(Exit::GivenUp)));
        }
        Err(Refusal::new(Reason::Failed))
    }

    /// Reads one line, while Pis may be starting. One that has not come up in time never will.
    async fn read_on(&mut self) {
        let starting = |(chat, c): (&ChatId, &Chat)| Some((c.start.as_ref()?.due, chat.clone()));
        let first = (self.chats.iter())
            .filter_map(starting)
            .min_by_key(|(due, _)| *due);
        let Some((due, chat)) = first else {
            self.read().await;
            return;
        };
        // What was read from it in time is taken first, as the core may have been busy since. But
        // it is given up all the same, after as long again, while other Pis write without a pause.
        let late = now() > due + self.patience;
        if late || (tokio::time::timeout_at(due.into(), self.read()).await).is_err() {
            self.unstarted(&chat, Unstarted::Silent);
        }
    }

    /// Reads one line from any chat's Pi and handles it, the oldest first. The driver holds a
    /// sender, so the channel never closes.
    async fn read(&mut self) {
        let line = match self.backlog.pop_front() {
            Some(line) => line,
            None => match self.lines.recv().await {
                Some(line) => line,
                None => return,
            },
        };
        self.handle(line);
    }

    /// When what the driver makes ready now reached it, for [`Driver::arrived`]: when the line
    /// being handled was read from its Pi, or else, for what a request of the core makes, now,
    /// but no later than any line read and not yet handled. The core takes an output that
    /// reached the driver after a control's deadline to mean that everything before it has been
    /// handed over (D-156), so what a request makes, which is handed over first, must not seem to
    /// have come after a line read before it, as another chat's Pi's effect read while an
    /// answer was written.
    fn arrival(&mut self) -> std::time::Instant {
        if let Some(at) = self.read_at {
            return at;
        }
        let _order = self
            .stamping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Ok(line) = self.lines.try_recv() {
            self.backlog.push_back(line);
        }
        self.backlog.front().map_or_else(now, |line| line.at)
    }

    /// Takes a line from a Pi: what it makes ready arrived when the line was read.
    fn handle(&mut self, line: Line) {
        self.read_at = Some(line.at);
        self.take(line);
        self.read_at = None;
    }

    fn take(&mut self, line: Line) {
        let chat = line.chat;
        let Some(c) = self.chats.get_mut(&chat) else {
            return;
        };
        if line.generation != c.generation {
            return; // from a Pi the chat has let go
        }
        let text = match line.read {
            Read::Text(text) if c.process.is_some() => text,
            Read::Closed if c.start.is_some() => {
                // How it ended comes as a line of its own, as nothing waits for it here. The chat's
                // next Pi may start only once it has gone.
                if let Some(process) = c.process.take() {
                    let report = process.report.clone();
                    tokio::spawn(async move { report.send(Read::Ended(process.ended().await)) });
                }
                return;
            }
            Read::Closed => {
                if let Some(process) = self.stopped(&chat) {
                    self.tell(async { Note::Went(Exit::Ended(process.ended().await)) });
                }
                return;
            }
            Read::Ended(status) if c.start.is_some() => {
                self.unstarted(&chat, Unstarted::Ended(status));
                return;
            }
            _ => return,
        };
        let record: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if record["type"] == "extension_ui_request"
            && record["method"] == "input"
            && record["title"] == SEND_FILE_REQUEST
        {
            let generation = c.generation;
            self.file_call(&chat, generation, &record);
            return;
        }
        if c.start.is_some()
            && record["type"] == "extension_ui_request"
            && DIALOGS.iter().any(|d| record["method"] == *d)
        {
            // Pi 1.6.0 reads no answer before it is ready: the start has failed.
            self.unstarted(&chat, Unstarted::Asked);
            return;
        }
        let id = (record["type"] == "response")
            .then(|| record["id"].as_str())
            .flatten();
        let waiting = id.and_then(|id| c.waiting.remove(id));
        let taken = record["success"].as_bool() == Some(true)
            && record["data"]["cancelled"].as_bool() != Some(true);
        let mut settles = Vec::new();
        let mut then = None;
        match waiting {
            None => {}
            Some(Waiting::Start) => {
                self.answered(&chat, &text);
                return;
            }
            Some(Waiting::Prompt(message)) if taken => {
                match record["data"]["disposition"].as_str() {
                    // A run started for it. Pi says so after the run before it has ended, and
                    // before the new one reports anything: the next turn responds to it.
                    Some("started") => c.pending.push(message),
                    // Steered into the running turn, or one starting that is not yet named.
                    Some("queued") if c.turn.is_some() => c.prompts.push(message),
                    Some("queued") => c.pending.push(message),
                    _ => {} // an extension handled it, and no turn responds to it
                }
            }
            Some(Waiting::Prompt(_)) => {} // Pi refused it, and the refusal's error says so
            // A control Pi refused, or an extension cancelled, is settled by the error that says
            // so.
            Some(Waiting::Control(request, _)) if !taken => {
                if c.unsettled(&request) {
                    settles.push(request);
                }
            }
            Some(Waiting::Control(request, after)) => then = Some((request, after)),
        }
        self.feed(&chat, Direction::In, &text, settles);
        match then {
            Some((request, Then::ShowSession)) => {
                let c = self.chats.get_mut(&chat).expect("a chat that was fed");
                if !c.effects.iter().any(|(r, _)| *r == request) {
                    return; // settled by the edit Pi's own record made
                }
                let kind = format!("response to {}", record["command"].as_str().unwrap_or(""));
                let events = c.translator.show_session(&kind, &text);
                if !events.is_empty() {
                    c.unsettled(&request);
                }
                let mut settles = vec![request];
                for event in events {
                    self.ready_event(&chat, event, std::mem::take(&mut settles));
                }
            }
            Some((_, Then::Reopen)) => {
                // Pi takes commands as they come, so these go only once the new session is there.
                for command in Self::OPEN {
                    let id = self.id();
                    let record = json!({"id": id, "type": command}).to_string();
                    if self.send(&chat, None, &record).is_ok() {
                        self.feed(&chat, Direction::Out, &record, Vec::new());
                    }
                }
            }
            Some((_, Then::Nothing)) | None => {}
        }
    }

    /// Feeds a record to a chat's translator and makes its events ready.
    fn feed(&mut self, chat: &ChatId, direction: Direction, text: &str, settles: Vec<RequestId>) {
        let c = self.chats.get_mut(chat).expect("a chat that was fed");
        let events = c.translator.feed(direction, text);
        for kind in c.translator.take_unknown() {
            self.unknown.saw(&kind);
        }
        if let Some(session) = c.translator.session() {
            self.owners.insert(session.to_string(), chat.clone());
        }
        let mut settles = settles;
        for event in events {
            self.ready_event(chat, event, std::mem::take(&mut settles));
        }
    }

    /// Makes an event ready for the core, with the prompts a turn responds to and the controls
    /// whose effect it shows.
    fn ready_event(&mut self, chat: &ChatId, event: AgentEvent, mut settles: Vec<RequestId>) {
        let header = event.header();
        if let (Body::Turn(_), Some(session)) = (event.body(), &header.session) {
            self.hold(session.as_str()); // a run starts with a message
        }
        let c = self.chats.get_mut(chat).expect("a chat that was fed");
        let turn = header.turn.as_ref().map(|t| t.as_str().to_string());
        let ended = !matches!(header.state, State::Running | State::Waiting);
        let session = header.session.as_ref().map(|s| s.as_str().to_string());
        c.effects.retain(|(request, effect)| {
            let shown = match (effect, event.body()) {
                (Effect::TurnEnded(t), Body::Turn(_)) => ended && turn.as_deref() == Some(t),
                (Effect::Setting(id, value), Body::Session(s)) => (s.settings.iter())
                    .any(|setting| setting.id == *id && setting.value.as_ref() == Some(value)),
                (Effect::NewSession(old), Body::Session(_)) => {
                    header.state == State::Running && session != *old
                }
                // Only a compaction that was asked for: Pi says why on its end.
                (Effect::Compacted, Body::Notice(_)) => {
                    ended && header.item.as_str().starts_with("compaction:") && manual(&event)
                }
                _ => false,
            };
            if shown {
                settles.push(request.clone());
            }
            !shown
        });
        let prompts = match (event.body(), turn) {
            (Body::Turn(_), Some(turn)) => {
                if c.turn.as_ref() != Some(&turn) {
                    c.turn = Some(turn);
                    c.prompts = std::mem::take(&mut c.pending);
                }
                if ended {
                    c.turn = None;
                    std::mem::take(&mut c.prompts)
                } else {
                    c.prompts.clone()
                }
            }
            _ => Vec::new(),
        };
        let at = self.arrival();
        self.ready.push(
            at,
            Output::Event(Emitted {
                event,
                chat: Some(chat.clone()),
                prompts,
                settles,
            }),
        );
    }

    /// The extension's `send_file` tool asks to send a file: the request goes to the core, or, if
    /// it names no path, is answered at once, since the tool waits for the answer. A path the agent
    /// gives relative to the folder Pi works in is made whole here: the core takes only an absolute
    /// one. An absolute path stays as it is, and any `..` is left for the core to follow.
    fn file_call(&mut self, chat: &ChatId, generation: u64, record: &Value) {
        let dialog = record["id"].as_str().unwrap_or_default().to_string();
        let asked: Value = (record["placeholder"].as_str())
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or(Value::Null);
        let Some(path) = asked["path"].as_str().filter(|p| !p.is_empty()) else {
            let refused = Err(Refusal {
                reason: Reason::Invalid,
                detail: Some("it was not given a path.".into()),
                unanswered: false,
                ended: false,
            });
            let reply = file_reply(&dialog, &refused);
            let _ = self.send(chat, None, &reply); // a Pi that has gone needs no answer
            return;
        };
        let c = self.chats.get(chat).expect("a chat that was read");
        let folder = c.folder.clone().unwrap_or_else(|| self.setup.cwd.clone());
        let id = format!("file-{}", self.id());
        let call = FileCall {
            chat: chat.clone(),
            generation,
            dialog,
        };
        self.files.insert(id.clone(), call);
        let at = self.arrival();
        self.ready.push(
            at,
            Output::SendFile(SendFile {
                id,
                chat: chat.clone(),
                path: folder.join(path),
            }),
        );
    }

    /// A chat's Pi has gone, or is let go: its translator closes what it can. Nothing Pi sends can
    /// show the effect of a control still waiting for one, so each such control has failed, and an
    /// error the driver makes settles it; so does a prompt Pi had not yet taken. The events the
    /// driver makes here settle nothing else. The chat keeps its session, and the next prompt
    /// resumes it in a new Pi. The Pi is given back, and is stopped as it is dropped.
    fn stopped(&mut self, chat: &ChatId) -> Option<Process> {
        let c = self.chats.get_mut(chat).expect("a chat");
        let process = c.process.take()?;
        self.close(chat);
        Some(process)
    }

    /// Closes what a Pi that has gone left open in its chat, as [`Pi::stopped`] says.
    fn close(&mut self, chat: &ChatId) {
        // The tool that asked has gone with its Pi: nothing waits for how its file went.
        self.files.retain(|_, call| call.chat != *chat);
        let c = self.chats.get_mut(chat).expect("a chat");
        let untaken =
            !c.pending.is_empty() || (c.waiting.values()).any(|w| matches!(w, Waiting::Prompt(_)));
        c.start = None;
        c.waiting.clear();
        c.pending.clear();
        let failed: Vec<RequestId> = c.effects.drain(..).map(|(r, _)| r).collect();
        let events = c.translator.harness_stopped();
        let error = (!failed.is_empty() || untaken).then(|| c.translator.stopped_before_acting());
        for event in events {
            self.ready_event(chat, event, Vec::new());
        }
        if let Some(error) = error {
            self.ready_event(chat, error, failed);
        }
    }

    /// Has the core say in its log that a chat's Pi went or did not start, once `note` is known
    /// and a moment has passed: a stop of the agent's service ends every Pi too, and the core has
    /// heard of it by then.
    fn tell(&self, note: impl Future<Output = Note> + Send + 'static) {
        let noting = self.noting.clone();
        tokio::spawn(async move {
            let note = note.await;
            tokio::time::sleep(STOP_HEARD).await;
            let _ = noting.send(note);
        });
    }

    /// A chat's Pi did not start, which the log says with the reason: what the message or the
    /// request that needed it is refused with.
    fn not_started(&self, why: Unstarted) -> Refusal {
        self.tell(std::future::ready(Note::Unstarted(why)));
        Refusal::new(Reason::Failed)
    }

    /// The chat a session belongs to, among the chats that have it now.
    fn chat_of(&self, session: &str) -> Option<ChatId> {
        (self.chats.iter())
            .find(|(_, c)| c.translator.session() == Some(session))
            .map(|(chat, _)| chat.clone())
    }

    /// Whether the chat's Pi is starting: what comes next in the chat waits for it.
    fn starting(&self, chat: &ChatId) -> bool {
        self.chats.get(chat).is_some_and(|c| c.start.is_some())
    }

    /// Whether the chat has a Pi on the session the message should go to, or will never have for
    /// it: [`Waits::refusal`] then says why. If not, one is starting: on the session the message
    /// names, or else on the chat's own.
    fn prepare(&mut self, prompt: &Prompt) -> bool {
        if self.waits.refuses(prompt) {
            return true;
        }
        let chat = &prompt.chat.id;
        if !prompt.attachments.is_empty() {
            self.waits.refuse(chat, Refusal::new(Reason::NotSupported));
            return true;
        }
        // The core names a session only to resume it (D-065), so it is the chat's from now on, not
        // only once a Pi has it open. One that belongs to another chat would show its history here.
        let wanted = prompt.session.as_ref().map(|s| s.as_str().to_string());
        if let Some(wanted) = &wanted
            && self.owners.entry(wanted.clone()).or_insert(chat.clone()) != chat
        {
            self.waits.refuse(chat, Refusal::new(Reason::Invalid));
            return true;
        }
        if self.starting(chat) {
            return false;
        }
        let c = self.chats.entry(chat.clone()).or_default();
        let current = c.translator.session().map(String::from);
        if c.process.is_some() {
            if wanted.is_none() || wanted == current {
                return true;
            }
            if c.translator.running() {
                self.waits.refuse(chat, Refusal::new(Reason::Busy));
                return true;
            }
            drop(self.stopped(chat)); // Pi holds one session: another needs a new Pi
        }
        let session = wanted.or(current).map(|session| (session, Resume::Open));
        match self.spawn(chat, session, prompt.chat.folder.as_deref()) {
            Ok(()) => false,
            Err(why) => {
                let refusal = self.not_started(why);
                self.waits.refuse(chat, refusal);
                true
            }
        }
    }

    /// Waits until the driver is ready for the message, for a caller that did not ask first. The
    /// core does, and never waits here.
    async fn until_ready(&mut self, prompt: &Prompt) -> Result<(), Refusal> {
        let chat = &prompt.chat.id;
        while !self.ready(Next::Prompt(prompt)) {
            self.until_started(chat).await;
            self.waits.end(chat, now());
        }
        self.waits.refusal(prompt).map_or(Ok(()), Err)
    }

    /// Waits until no Pi is starting in the chat, for a caller that did not ask first.
    async fn until_started(&mut self, chat: &ChatId) {
        while self.starting(chat) {
            self.read_on().await;
        }
    }

    /// Sends a control that settles once its effect shows. The effect waits only once the control
    /// has reached Pi: one that did not is refused, and leaves nothing to clean up.
    async fn effect(
        &mut self,
        chat: &ChatId,
        request: &RequestId,
        effect: Effect,
        record: Value,
        then: Then,
    ) -> Result<(), Refusal> {
        self.until_started(chat).await;
        let id = self.id();
        let mut record = record;
        record["id"] = Value::String(id.clone());
        let record = record.to_string();
        let waiting = Waiting::Control(request.clone(), then);
        self.write(chat, Some((&id, waiting)), &record).await?;
        let c = self
            .chats
            .get_mut(chat)
            .expect("a chat that was written to");
        c.effects.push((request.clone(), effect));
        self.feed(chat, Direction::Out, &record, Vec::new());
        Ok(())
    }
}

/// Writes the records queued for a Pi, in order, each by its deadline, and says what came of
/// each once it is settled. On the first that is not written in full, Pi's input and the queue
/// are dropped before anyone hears, so nothing more ever reaches that Pi.
async fn write_records<W: AsyncWrite + Unpin>(
    mut stdin: W,
    mut queue: mpsc::UnboundedReceiver<Write>,
) {
    while let Some(write) = queue.recv().await {
        let writing = async {
            stdin.write_all(&write.bytes).await?;
            stdin.flush().await
        };
        // The write is polled before the deadline: one that finishes at the deadline
        // counts. One that does not is dropped, so its last newline never goes.
        let written = match tokio::time::timeout_at(write.deadline, writing).await {
            Ok(Ok(())) => Written::Yes,
            Ok(Err(_)) => Written::Failed,
            Err(_) => Written::Stalled,
        };
        if written != Written::Yes {
            // Nothing more can reach this Pi before anyone hears, nor anything queued:
            // those waiting for it hear that it failed. If Pi has gone, its output ends
            // too, and the reader says so.
            drop(stdin);
            drop(queue);
            let _ = write.written.send(written);
            return;
        }
        let _ = write.written.send(written);
    }
}

/// The driver's answer to the `send_file` tool's dialog: whether the file was sent, and if not, why,
/// in words the model reads, as the tool gives them.
fn file_reply(dialog: &str, result: &Result<(), Refusal>) -> String {
    let (sent, text) = match result {
        Ok(()) => (true, "Sent.".to_string()),
        Err(refusal) => match &refusal.detail {
            Some(detail) => (false, format!("Not sent: {detail}")),
            None => (false, "Not sent.".to_string()),
        },
    };
    let value = json!({"sent": sent, "text": text}).to_string();
    json!({"type": "extension_ui_response", "id": dialog, "value": value}).to_string()
}

/// Whether an event is the end of a compaction that was asked for, as `compaction_end` says.
fn manual(event: &AgentEvent) -> bool {
    event.native().is_some_and(|native| {
        let record: Value = serde_json::from_str(native.payload.get()).unwrap_or(Value::Null);
        record["type"] == "compaction_end" && record["reason"] == "manual"
    })
}

impl Driver for Pi {
    fn harness(&self) -> Harness {
        Harness {
            name: "pi".into(),
            version: self.version.clone(),
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: true,
            // A message sent during a turn is steered into it, before Pi's next model call.
            mid_turn: MidTurn::Fold,
            sessions: Sessions::Core,
            resume: true,
            // Pi asks nobody before it acts.
            approvals: false,
            files_in: FilesIn::None,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    fn folder(&self) -> Option<PathBuf> {
        Some(self.setup.cwd.clone())
    }

    fn ready(&mut self, next: Next<'_>) -> bool {
        let due = now() + self.patience;
        if !self.waits.begin(next, due) {
            return false; // until the core is told to ask again
        }
        let ready = match next {
            Next::Prompt(prompt) => self.prepare(prompt),
            Next::Control(chat) => !self.starting(chat),
        };
        if ready {
            self.waits.end(next.chat(), due);
        }
        ready
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        self.until_ready(&prompt).await?;
        let chat = prompt.chat.id.clone();
        let id = self.id();
        // Steering is ignored while Pi is idle, and needed while it runs: always ask for it, so
        // a prompt sent as a run starts or ends is never refused.
        let record = json!({
            "id": id,
            "type": "prompt",
            "message": prompt.words(),
            "streamingBehavior": "steer",
        });
        // Pi's response says which turn responds to it.
        let waiting = Waiting::Prompt(prompt.message.clone());
        (self.hand(&chat, Some((&id, waiting)), &record.to_string(), Vec::new())).await
    }

    async fn answer(&mut self, answer: Answer) -> Result<(), Refusal> {
        let mut refusal = Refusal::new(Reason::UnknownItem);
        let mut found = None;
        for (chat, c) in &self.chats {
            match c.translator.reply(&answer) {
                Ok(reply) => {
                    found = Some((chat.clone(), reply));
                    break;
                }
                Err(r) if r.reason == Reason::UnknownItem => {}
                Err(r) => refusal = r,
            }
        }
        let (chat, reply) = found.ok_or(refusal)?;
        // The question's next edit, made from the reply, shows the answer: it settles it.
        self.hand(&chat, None, &reply, vec![answer.request]).await
    }

    async fn control(&mut self, control: Control) -> Result<(), Refusal> {
        let request = control.request.clone();
        match &control.action {
            Action::Interrupt { turn, .. } => {
                let chat = (self.chats.iter())
                    .find(|(_, c)| c.translator.turn() == Some(turn.as_str()))
                    .map(|(chat, _)| chat.clone())
                    .ok_or_else(|| Refusal::new(Reason::NothingToDo))?;
                // Pi responds once the turn has stopped; the turn's end settles the control.
                let effect = Effect::TurnEnded(turn.as_str().to_string());
                let record = json!({"type": "abort"});
                (self.effect(&chat, &request, effect, record, Then::Nothing)).await
            }
            Action::NewSession { chat, session } => {
                let folder = chat.folder.clone();
                let chat = chat.id.clone();
                self.until_started(&chat).await;
                let c = self.chats.entry(chat.clone()).or_default();
                if c.process.is_some() && c.translator.running() {
                    return Err(Refusal::new(Reason::Busy));
                }
                // Two waiting at once would both be settled by the first switch, which is a
                // session other than the old one for each: one at a time.
                if (c.effects.iter()).any(|(_, e)| matches!(e, Effect::NewSession(_))) {
                    return Err(Refusal::new(Reason::Busy));
                }
                // Only a session other than the one the chat is in shows the effect. The core
                // names the session it saved, and none before it has seen one, so the driver's own
                // comes first: an edit of the chat's session must not settle the request.
                let old = (c.translator.session().map(str::to_string))
                    .or_else(|| session.as_ref().map(|s| s.as_str().to_string()));
                // Pi works where it was started: a session in another folder needs a new Pi
                // there (D-101). The Pi it replaces is let go, as one that stopped.
                if c.process.is_some() && c.folder != folder {
                    self.stopped(&chat);
                }
                let c = self.chats.get_mut(&chat).expect("a chat");
                let effect = Effect::NewSession(old);
                if c.process.is_none() {
                    // No Pi to ask: a new one starts a new session, which shows once it is up.
                    let started = self.spawn(&chat, None, folder.as_deref());
                    started.map_err(|why| self.not_started(why))?;
                    let c = self.chats.get_mut(&chat).expect("a chat");
                    c.effects.push((request, effect));
                    return Ok(());
                }
                // An extension can ask the chat before Pi switches sessions, and the answer can
                // come only once this request has returned: Pi's response is read later. A
                // refusal or a cancel settles the control; a new session's item does otherwise.
                let record = json!({"type": "new_session"});
                (self.effect(&chat, &request, effect, record, Then::Reopen)).await
            }
            Action::Set {
                session,
                setting,
                value,
            } => {
                let chat = self
                    .chat_of(session.as_str())
                    .ok_or_else(|| Refusal::new(Reason::UnknownItem))?;
                let record = match setting.as_str() {
                    "model" => {
                        let (provider, model) = value
                            .split_once('/')
                            .ok_or_else(|| Refusal::new(Reason::Invalid))?;
                        json!({"type": "set_model", "provider": provider, "modelId": model})
                    }
                    "thinking" => json!({"type": "set_thinking_level", "level": value}),
                    _ => return Err(Refusal::new(Reason::NotSupported)),
                };
                let effect = Effect::Setting(setting.clone(), value.clone());
                (self.effect(&chat, &request, effect, record, Then::ShowSession)).await
            }
            Action::Own { session, id } => {
                if id != "compact" {
                    return Err(Refusal::new(Reason::NotSupported));
                }
                let chat = self
                    .chat_of(session.as_str())
                    .ok_or_else(|| Refusal::new(Reason::UnknownItem))?;
                // A second compaction would make Pi abort the first: one at a time.
                let c = self.chats.get_mut(&chat).expect("a chat");
                if (c.effects.iter()).any(|(_, e)| matches!(e, Effect::Compacted)) {
                    return Err(Refusal::new(Reason::Busy));
                }
                // Pi responds once the summary is written, which can take a while: the request
                // returns now, and the compaction's end settles it.
                let record = json!({"type": "compact"});
                (self.effect(&chat, &request, Effect::Compacted, record, Then::Nothing)).await
            }
        }
    }

    async fn next_event(&mut self) -> Option<Output> {
        loop {
            if let Some(output) = self.ready.pop() {
                return Some(output);
            }
            let over = self.waits.iter().find(|wait| !self.starting(&wait.chat));
            if let Some(chat) = over.map(|wait| wait.chat.clone()) {
                self.waits.end(&chat, now());
                let at = self.arrival();
                self.ready.push(at, Output::AskAgain(chat));
            } else {
                self.read_on().await;
            }
        }
    }

    fn notes(&mut self) -> Vec<Note> {
        let mut notes = self.unknown.take();
        notes.extend(std::iter::from_fn(|| self.notes.try_recv().ok()));
        notes
    }

    fn arrived(&self) -> Option<std::time::Instant> {
        self.ready.arrived()
    }

    /// The core says how a file the agent asked to send went: the tool's dialog is answered, in
    /// the Pi that asked, if it is still running. A Pi that has stopped reading is stopped, as for
    /// any record (D-098).
    async fn file_sent(&mut self, id: String, result: Result<(), Refusal>) {
        let Some(call) = self.files.remove(&id) else {
            return;
        };
        let current = self.chats.get(&call.chat).map(|c| c.generation);
        if current != Some(call.generation) {
            return;
        }
        let reply = file_reply(&call.dialog, &result);
        let _ = self.write(&call.chat, None, &reply).await;
    }
}

/// Now, on the runtime's clock, as [`Driver::arrived`] gives it.
fn now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// A Pi that reads again right at a record's deadline either gets the record whole, and the
    /// writer says so, or never gets its last newline, nor anything queued after it, and the
    /// writer says it was not written. Pi starts reading from a few milliseconds before the
    /// deadline to just after it, so runs land on either side of the race and on it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_record_is_written_whole_or_never_reaches_pi() {
        let mut record = vec![b'x'; 63];
        record.push(b'\n');
        for run in 0..60u64 {
            let (pi, mut reads) = tokio::io::duplex(16); // the pipe holds less than the record
            let (writes, queue) = mpsc::unbounded_channel();
            let writer = tokio::spawn(write_records(pi, queue));
            let deadline = Instant::now() + Duration::from_millis(20);
            let (written, first) = oneshot::channel();
            let (also, second) = oneshot::channel();
            let bytes = record.clone();
            writes
                .send(Write {
                    bytes,
                    deadline,
                    written,
                })
                .unwrap();
            let bytes = b"after\n".to_vec();
            (writes.send(Write {
                bytes,
                deadline: deadline + Duration::from_secs(5),
                written: also,
            }))
            .unwrap();
            // Pi reads again at the deadline, until its input ends or both records are in.
            let reader = tokio::spawn(async move {
                let early = Duration::from_micros(500 * (run % 6));
                tokio::time::sleep_until(deadline + Duration::from_micros(500) - early).await;
                let mut got = Vec::new();
                let mut buf = [0u8; 64];
                while got.iter().filter(|b| **b == b'\n').count() < 2 {
                    match reads.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                got
            });
            let first = first.await.unwrap_or(Written::Failed);
            let second = second.await.unwrap_or(Written::Failed);
            drop(writes);
            let got = reader.await.unwrap();
            writer.await.unwrap();
            if first == Written::Yes {
                assert_eq!(second, Written::Yes);
                assert_eq!(got, [record.as_slice(), b"after\n"].concat());
            } else {
                assert_eq!(first, Written::Stalled);
                assert_ne!(second, Written::Yes);
                assert!(
                    !got.contains(&b'\n'),
                    "a record not written reached Pi whole"
                );
            }
        }
    }
}
