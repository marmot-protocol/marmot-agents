//! The driver the core holds: runs one Pi for each chat, and feeds each chat's translator.
//!
//! Pi in RPC mode holds one session at a time, so each chat gets a Pi process of its own, started
//! when the chat first needs it, and a [`Link`] to it. A session is resumed by starting Pi with
//! `--session <id>`.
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
//! Pi is waited for only until the driver's patience runs out. One that has not come up by then is
//! stopped, and so is one that has not read a record: it has stopped working (D-066, D-098), and the
//! request is refused as failed. The chat's next prompt starts a new Pi; other chats' Pis run on.
//!
//! Every Pi the driver starts loads the driver's own extension, which gives Pi a tool, `send_file`
//! (D-090). Pi's RPC mode lets a client add no tool, so the tool asks the driver through Pi's
//! extension UI, in an `input` dialog titled [`SEND_FILE_REQUEST`]. The driver takes that dialog
//! as the request: it never reaches the translator, and so never shows as a question. It hands the
//! core a [`SendFile`], and answers the dialog with how the send went, which the tool gives the
//! model as its result. The tool call itself shows as a `tool` item, from Pi's own records.

use crate::translate::DIALOGS;
use crate::{Direction, Translator};
use base64::Engine as _;
use marmot_agent_driver::{
    Action, Answer, Capabilities, ChatId, Control, Driver, Emitted, Ending, Exit, FilesIn, Harness,
    Link, LinkEvent, MessageId, MidTurn, Next, Note, Output, PATIENCE, Prompt, Ready, Reason,
    Refusal, RequestId, STOP_HEARD, SendFile, Sessions, Unknown, Unstarted, Waits, mended, now,
};
use marmot_agent_events::{AgentEvent, Body, State};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::poll_fn;
use std::io;
use std::path::{Path, PathBuf};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::process::Command;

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

/// The largest picture that goes along with a prompt, in bytes: 5 MiB in base64, as for the other
/// harnesses. Pi's `read` tool opens a larger one from its path, and makes it smaller.
const MAX_PICTURE: u64 = 5 * 1024 * 1024 * 3 / 4;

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
            .env(EXTENSION_VARIABLE, extension);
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
    /// When it has had long enough. Pi 1.6.0 reads its standard input only once its extensions'
    /// start-up handlers have finished, so one that waits for an answer would never let it answer.
    due: Instant,
}

/// How a starting Pi takes up a session.
#[derive(Clone, Copy, PartialEq)]
enum Resume {
    /// Opens the session's file, and exits if there is none.
    Open,
    /// Opens the session's file, or starts an empty session with that id if there is none.
    Create,
}

/// A record for a chat's Pi, and what follows once it is written.
#[derive(Default)]
struct Sent {
    /// It is fed to the chat's translator.
    record: String,
    /// A command, by its id, waits for Pi's response.
    waiting: Option<(String, Waiting)>,
    /// A control waits for its effect.
    effect: Option<(RequestId, Effect)>,
    /// What the event it makes settles.
    settles: Vec<RequestId>,
}

/// One chat: its Pi, its translator, and what waits on Pi.
#[derive(Default)]
struct Chat {
    translator: Translator,
    /// The connection to its Pi, while it has one.
    link: Option<Link<Sent>>,
    /// When its Pi was last heard from, counted over all chats ([`Pi::read`]).
    heard: u64,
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
    /// How often any chat's Pi was heard from.
    heard: u64,
    /// Events, and files to send, read and not yet handed to the core.
    ready: Ready,
    /// The chats that wait for their Pi to start.
    waits: Waits,
    /// Files the agent asked to send that the core has not answered for, by the driver's id.
    files: HashMap<String, FileCall>,
    /// The folder that holds the driver's extension, removed with the driver.
    extension: tempfile::TempDir,
    next_id: u64,
    /// How long a chat waits for its Pi to start, and a request for its record to be written.
    patience: Duration,
    /// The kinds of record the driver does not know, from every chat.
    unknown: Unknown,
    /// What the core's log is to say of a chat's Pi that went or did not start, and from when: a stop
    /// of the agent's service ends every Pi too, and the core has heard of it by then.
    notes: VecDeque<(Instant, Note)>,
}

impl Pi {
    /// Asks Pi its version, which RPC does not say, and is ready to start a Pi for each chat.
    pub async fn start(setup: Setup) -> Result<Self, Unstarted> {
        let mut command = Command::new(&setup.program);
        (command.args(&setup.args).arg("--version")).current_dir(&setup.cwd);
        let mut link = Link::<()>::start(&mut command, Ending::Kill)?;
        link.close();
        let (due, nothing, mut version) = (link.due(), Ready::default(), String::new());
        loop {
            match link.next_by(due, &nothing).await {
                LinkEvent::Line(_, line) if version.is_empty() => version = line.trim().to_string(),
                // One that has said all it has to say, and takes long to go, has no exit code.
                LinkEvent::Over(Exit::Ended(status)) if status.is_none_or(|s| s.success()) => break,
                LinkEvent::Over(exit) => return Err(exit.into()),
                _ => {}
            }
        }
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
        Ok(Self {
            setup,
            version: (!version.is_empty()).then_some(version),
            chats: HashMap::new(),
            owners: HashMap::new(),
            held,
            unsaved: false,
            heard: 0,
            ready: Ready::default(),
            waits: Waits::default(),
            files: HashMap::new(),
            extension,
            next_id: 1,
            patience: PATIENCE,
            unknown: Unknown::default(),
            notes: VecDeque::new(),
        })
    }

    /// How long a chat's Pi has to start, and to read a record, before it is stopped: a minute unless
    /// set.
    pub fn set_patience(&mut self, patience: Duration) {
        self.patience = patience;
        for link in self.chats.values_mut().filter_map(|c| c.link.as_mut()) {
            link.set_patience(patience);
        }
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
        let mut link = Link::start(&mut command, Ending::Ask)?;
        link.set_patience(self.patience);
        let version = self.version.clone();
        let c = self.chats.entry(chat.clone()).or_default();
        c.translator.set_version(version);
        c.start = Some(Start {
            session,
            answered: 0,
            due: link.due(),
        });
        c.link = Some(link);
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

    /// Asks a starting Pi the next question, if one is left.
    fn ask(&mut self, chat: &ChatId) {
        let start = self.chats.get(chat).and_then(|c| c.start.as_ref());
        let Some(command) = start.and_then(|start| Self::OPEN.get(start.answered)) else {
            return;
        };
        let id = self.id();
        let sent = Sent {
            record: json!({"id": id, "type": command}).to_string(),
            waiting: Some((id, Waiting::Start)),
            ..Sent::default()
        };
        self.queue(chat, sent);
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
        self.stopped(chat);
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

    /// Sends a record to the chat's Pi, if it has one, without waiting until it is written.
    fn queue(&mut self, chat: &ChatId, sent: Sent) {
        let record = sent.record.clone();
        let link = self.chats.get_mut(chat).and_then(|c| c.link.as_mut());
        if let Some(sent) = link.and_then(|link| link.queue(&record, Some(sent))) {
            self.written(chat, sent);
        }
    }

    /// Waits until all that was sent to the chat's Pi is written, for one of the core's requests. If
    /// the chat has no Pi, or its Pi does not read all of it in time or has gone, the request is
    /// refused, and so counts neither as one of the controls that Pi's end fails nor as a prompt Pi
    /// had not taken. An answer that did not reach Pi leaves its question to be closed unanswered.
    async fn flush(&mut self, chat: &ChatId) -> Result<(), Refusal> {
        loop {
            let link = self.chats.get(chat).and_then(|c| c.link.as_ref());
            if !link.ok_or(Refusal::new(Reason::Failed))?.is_busy() {
                return Ok(());
            }
            self.read(Some(chat)).await;
        }
    }

    /// What follows a record once it is written.
    fn written(&mut self, chat: &ChatId, sent: Sent) {
        let c = (self.chats.get_mut(chat)).expect("a chat that was written to");
        c.waiting.extend(sent.waiting);
        c.effects.extend(sent.effect);
        self.feed(chat, Direction::Out, &sent.record, sent.settles);
    }

    /// Reads on: does what follows from what comes next, from the Pi heard from longest ago if
    /// several have something, so that none holds up another. With `only`, it comes from that chat's
    /// Pi, for which one of the core's requests waits: what the others write is kept, with when it
    /// was read, and comes first afterwards, in the order it was read (D-156). Safe to drop.
    async fn read(&mut self, only: Option<&ChatId>) {
        let mut links: Vec<_> = (self.chats.iter_mut())
            .filter_map(|(chat, c)| {
                let due = c.start.as_ref().map(|start| start.due);
                Some((c.heard, chat, due, c.link.as_mut()?))
            })
            .collect();
        links.sort_by_key(|(heard, _, _, link)| (link.oldest().is_none(), link.oldest(), *heard));
        let (chat, event) = poll_fn(|cx| {
            for (_, chat, due, link) in &mut links {
                if only.is_some_and(|only| only != *chat) {
                    link.read_ahead(cx);
                } else if let Poll::Ready(event) = link.poll_next(cx, *due, &self.ready) {
                    return Poll::Ready((ChatId::clone(chat), event));
                }
            }
            Poll::Pending
        })
        .await;
        self.take(&chat, event);
    }

    fn take(&mut self, chat: &ChatId, event: LinkEvent<Sent>) {
        self.heard += 1;
        let c = self.chats.get_mut(chat).expect("a chat with a Pi");
        c.heard = self.heard;
        match event {
            LinkEvent::Wrote(sent) => {
                if let Some(sent) = sent {
                    self.written(chat, sent);
                }
            }
            LinkEvent::Line(at, line) => {
                // A line of another Pi's that was read before this one waits still if this one's
                // Pi is waited for, or if the other has yet to read a message. This one is handed on
                // first, and must not seem to have come after it (D-156).
                let waits = self
                    .chats
                    .values()
                    .filter_map(|c| c.link.as_ref()?.oldest());
                self.ready.read(waits.fold(at, Instant::min));
                self.route(chat, &mended(line));
            }
            LinkEvent::Over(exit) if c.start.is_some() => self.unstarted(chat, exit.into()),
            LinkEvent::Over(exit) => {
                self.stopped(chat);
                self.tell(Note::Went(exit));
            }
        }
    }

    /// Takes a record from a chat's Pi.
    fn route(&mut self, chat: &ChatId, text: &str) {
        let c = self.chats.get_mut(chat).expect("a chat with a Pi");
        let record: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        if record["type"] == "extension_ui_request"
            && record["method"] == "input"
            && record["title"] == SEND_FILE_REQUEST
        {
            self.file_call(chat, &record);
            return;
        }
        if c.start.is_some()
            && record["type"] == "extension_ui_request"
            && DIALOGS.iter().any(|d| record["method"] == *d)
        {
            // Pi 1.6.0 reads no answer before it is ready: the start has failed.
            self.unstarted(chat, Unstarted::Asked);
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
                self.answered(chat, text);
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
        self.feed(chat, Direction::In, text, settles);
        match then {
            Some((request, Then::ShowSession)) => {
                let c = self.chats.get_mut(chat).expect("a chat that was fed");
                if !c.effects.iter().any(|(r, _)| *r == request) {
                    return; // settled by the edit Pi's own record made
                }
                let kind = format!("response to {}", record["command"].as_str().unwrap_or(""));
                let events = c.translator.show_session(&kind, text);
                if !events.is_empty() {
                    c.unsettled(&request);
                }
                let mut settles = vec![request];
                for event in events {
                    self.ready_event(chat, event, std::mem::take(&mut settles));
                }
            }
            Some((_, Then::Reopen)) => {
                // Pi takes commands as they come, so these go only once the new session is there.
                for command in Self::OPEN {
                    let record = json!({"id": self.id(), "type": command}).to_string();
                    let sent = Sent {
                        record,
                        ..Sent::default()
                    };
                    self.queue(chat, sent);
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
        self.ready.push(Output::Event(Emitted {
            event,
            chat: Some(chat.clone()),
            prompts,
            settles,
        }));
    }

    /// The extension's `send_file` tool asks to send a file: the request goes to the core, or, if
    /// it names no path, is answered at once, since the tool waits for the answer. A path the agent
    /// gives relative to the folder Pi works in is made whole here: the core takes only an absolute
    /// one. An absolute path stays as it is, and any `..` is left for the core to follow.
    fn file_call(&mut self, chat: &ChatId, record: &Value) {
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
            self.answer_file(chat, &file_reply(&dialog, &refused));
            return;
        };
        let c = self.chats.get(chat).expect("a chat that was read");
        let folder = c.folder.clone().unwrap_or_else(|| self.setup.cwd.clone());
        let id = format!("file-{}", self.id());
        let call = FileCall {
            chat: chat.clone(),
            dialog,
        };
        self.files.insert(id.clone(), call);
        self.ready.push(Output::SendFile(SendFile {
            id,
            chat: chat.clone(),
            path: folder.join(path),
        }));
    }

    /// Answers the dialog of the extension's tool, which the translator never sees.
    fn answer_file(&mut self, chat: &ChatId, reply: &str) {
        if let Some(link) = self.chats.get_mut(chat).and_then(|c| c.link.as_mut()) {
            link.queue(reply, None);
        }
    }

    /// A chat's Pi has gone, or is let go: its translator closes what it can. Nothing Pi sends can
    /// show the effect of a control still waiting for one, so each such control has failed, and an
    /// error the driver makes settles it; so does a prompt Pi had not yet taken. The events the
    /// driver makes here settle nothing else. The chat keeps its session, and the next prompt
    /// resumes it in a new Pi.
    fn stopped(&mut self, chat: &ChatId) {
        // The tool that asked has gone with its Pi: nothing waits for how its file went.
        self.files.retain(|_, call| call.chat != *chat);
        let c = self.chats.get_mut(chat).expect("a chat");
        let untaken =
            !c.pending.is_empty() || (c.waiting.values()).any(|w| matches!(w, Waiting::Prompt(_)));
        c.link = None;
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

    fn tell(&mut self, note: Note) {
        self.notes.push_back((now() + STOP_HEARD, note));
    }

    /// A chat's Pi did not start, which the log says with the reason: what the message or the
    /// request that needed it is refused with.
    fn not_started(&mut self, why: Unstarted) -> Refusal {
        self.tell(Note::Unstarted(why));
        Refusal::new(Reason::Failed)
    }

    /// The chat a session belongs to, among the chats that have it now.
    fn chat_of(&self, session: &str) -> Option<ChatId> {
        (self.chats.iter())
            .find(|(_, c)| c.translator.session() == Some(session))
            .map(|(chat, _)| chat.clone())
    }

    /// Whether the chat's Pi is starting, has yet to read what it was sent, or is going: what comes
    /// next in the chat waits for it.
    fn blocked(&self, chat: &ChatId) -> bool {
        let waits = |c: &Chat| c.start.is_some() || c.link.as_ref().is_some_and(Link::is_busy);
        self.chats.get(chat).is_some_and(waits)
    }

    /// Whether the chat has a Pi on the session the message should go to, or will never have for
    /// it: [`Waits::refusal`] then says why. If not, the chat is [`blocked`](Pi::blocked), and if it was
    /// not before, a Pi is starting now: on the session the message names, or else on the chat's own.
    fn prepare(&mut self, prompt: &Prompt) -> bool {
        if self.waits.refuses(prompt) {
            return true;
        }
        let chat = &prompt.chat.id;
        // The core names a session only to resume it (D-065), so it is the chat's from now on, not
        // only once a Pi has it open. One that belongs to another chat would show its history here.
        let wanted = prompt.session.as_ref().map(|s| s.as_str().to_string());
        if let Some(wanted) = &wanted
            && self.owners.entry(wanted.clone()).or_insert(chat.clone()) != chat
        {
            self.waits.refuse(chat, Refusal::new(Reason::Invalid));
            return true;
        }
        if self.blocked(chat) {
            return false;
        }
        let c = self.chats.entry(chat.clone()).or_default();
        let current = c.translator.session().map(String::from);
        if c.link.is_some() {
            if wanted.is_none() || wanted == current {
                return true;
            }
            if c.translator.running() {
                self.waits.refuse(chat, Refusal::new(Reason::Busy));
                return true;
            }
            self.stopped(chat); // Pi holds one session: another needs a new Pi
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
            self.unblocked(chat).await;
            self.waits.end(chat, now());
        }
        self.waits.refusal(prompt).map_or(Ok(()), Err)
    }

    /// Waits until the chat is not [`blocked`](Pi::blocked). A message that waits in it too goes on
    /// waiting: a Stop, which the core does not ask about, can come behind one.
    async fn unblocked(&mut self, chat: &ChatId) {
        while self.blocked(chat) {
            self.read(Some(chat)).await;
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
        self.unblocked(chat).await;
        let id = self.id();
        let mut record = record;
        record["id"] = Value::String(id.clone());
        let sent = Sent {
            record: record.to_string(),
            waiting: Some((id, Waiting::Control(request.clone(), then))),
            effect: Some((request.clone(), effect)),
            settles: Vec::new(),
        };
        self.queue(chat, sent);
        self.flush(chat).await
    }
}

/// What Pi reads for a prompt: its words, with a note for each file that says where it is, and the
/// pictures themselves (D-253). A picture has a note too: Pi leaves it out for a model that takes no
/// images, and the agent may be asked to do something with the file.
///
/// Pi's command has one text, so the notes of a slash command follow it as its arguments. They go on
/// the same line: Pi takes all up to the first space for the name of an extension's command.
async fn message(prompt: &Prompt) -> Result<(String, Vec<Value>), Refusal> {
    let mut text = prompt.words();
    let between = if prompt.text.starts_with('/') {
        ' '
    } else {
        '\n'
    };
    let mut images = Vec::new();
    for file in &prompt.attachments {
        if !text.is_empty() {
            text.push(between);
        }
        text.push_str(&file.note()?);
        if file.is_picture()
            && let Some(data) = picture(&file.path).await?
        {
            images.push(json!({"type": "image", "data": data, "mimeType": file.kind()}));
        }
    }
    Ok((text, images))
}

/// A picture as Pi takes it, in base64, or `None` for one that is empty or too large to go along.
async fn picture(path: &Path) -> Result<Option<String>, Refusal> {
    let unread = |_| Refusal::new(Reason::Failed);
    let size = tokio::fs::metadata(path).await.map_err(unread)?.len();
    if size == 0 || size > MAX_PICTURE {
        return Ok(None);
    }
    let bytes = tokio::fs::read(path).await.map_err(unread)?;
    Ok(Some(
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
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
            files_in: FilesIn::Any,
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
            Next::Control(chat) => !self.blocked(chat),
        };
        if ready {
            self.waits.end(next.chat(), due);
        }
        ready
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        self.until_ready(&prompt).await?;
        let chat = prompt.chat.id.clone();
        let (message, images) = message(&prompt).await?;
        let id = self.id();
        // Steering is ignored while Pi is idle, and needed while it runs: always ask for it, so
        // a prompt sent as a run starts or ends is never refused.
        let mut record = json!({
            "id": id,
            "type": "prompt",
            "message": message,
            "streamingBehavior": "steer",
        });
        if !images.is_empty() {
            record["images"] = images.into();
        }
        let sent = Sent {
            record: record.to_string(),
            // Pi's response says which turn responds to it.
            waiting: Some((id, Waiting::Prompt(prompt.message.clone()))),
            ..Sent::default()
        };
        self.queue(&chat, sent);
        self.flush(&chat).await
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
        let (chat, record) = found.ok_or(refusal)?;
        let sent = Sent {
            record,
            // The question's next edit, made from the reply, shows the answer: it settles it.
            settles: vec![answer.request],
            ..Sent::default()
        };
        self.queue(&chat, sent);
        self.flush(&chat).await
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
                self.unblocked(&chat).await;
                let c = self.chats.entry(chat.clone()).or_default();
                if c.link.is_some() && c.translator.running() {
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
                if c.link.is_some() && c.folder != folder {
                    self.stopped(&chat);
                }
                let c = self.chats.get_mut(&chat).expect("a chat");
                let effect = Effect::NewSession(old);
                if c.link.is_none() {
                    // No Pi to ask: a new one starts a new session, which shows once it is up.
                    let started = self.spawn(&chat, None, folder.as_deref());
                    started.map_err(|why| self.not_started(why))?;
                    let c = self.chats.get_mut(&chat).expect("a chat");
                    c.effects.push((request, effect));
                    // If it goes before it has the first question, an event settles the control.
                    let _ = self.flush(&chat).await;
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
            let over = self.waits.iter().find(|wait| !self.blocked(&wait.chat));
            if let Some(chat) = over.map(|wait| wait.chat.clone()) {
                self.waits.end(&chat, now());
                self.ready.push(Output::AskAgain(chat));
            } else {
                self.read(None).await;
            }
        }
    }

    fn notes(&mut self) -> Vec<Note> {
        let (mut notes, now) = (self.unknown.take(), now());
        while let Some((_, note)) = self.notes.pop_front_if(|(from, _)| *from <= now) {
            notes.push(note);
        }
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
        self.answer_file(&call.chat, &file_reply(&call.dialog, &result));
        let _ = self.flush(&call.chat).await;
    }
}
