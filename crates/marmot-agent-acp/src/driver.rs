//! The driver the core holds: runs an ACP agent over a [`Link`], and gives each chat a translator of
//! its own.
//!
//! One agent process serves every chat of one agent identity. ACP names the session in every
//! notification and request from the agent, so each goes to the chat whose session it names, and a
//! reply goes to the chat that made the request. The translator sees both directions, except
//! for the driver's own title lookups, which give it only that session's metadata.
//! An answer or a control is settled once, by the event that shows its effect, or by the agent
//! refusing it.
//!
//! What a message needs first and the agent takes a while over, a session or the end of a turn, the
//! driver asks for as the core asks whether it is ready ([`Driver::ready`]), and then goes on reading,
//! so that only the message's chat waits (D-244).
//!
//! The agent can be any command: `opencode acp`, `cursor-agent acp`, or Goose through
//! `tools/goose/goose-acp.sh`, which runs it in a throwaway container.
//!
//! When file sending is on ([`Acp::serve_files`]; on unless the settings switch it off, D-110), an
//! agent that takes MCP servers over HTTP is given the driver's own on every session it
//! opens, with one tool, `send_file` (D-090, [`crate::mcp`]). A call goes to the chat whose session
//! it names, only when the token it carries was given to that chat, or, for OpenCode, to a chat in
//! the same folder; a call that names no session (Cursor) goes to the chat of its token. It becomes
//! a request for the core to send the file.

use crate::mcp::{self, Call, Named, Owner, Server, Tokens};
use crate::translate::{REQUESTS, kind_name};
use crate::{Direction, Translator};
use agent_client_protocol_schema::v1 as acp;
use base64::Engine as _;
use marmot_agent_driver::{
    Action, Answer, Capabilities, ChatId, Control, Driver, Emitted, Ending, Exit, FilesIn, Harness,
    Link, LinkEvent, MessageId, MidTurn, Next, Note, Output, Prompt, Ready, Reason, Refusal,
    RequestId, SendFile, Sessions, Unknown, Unstarted, Waits, mended, now,
};
use marmot_agent_events::{AgentEvent, Body, State};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Command;

/// What a request the driver sent is for.
enum Purpose {
    /// The session that a message waits for: this one, taken up again, or a new one.
    Pick(Option<String>),
    /// A prompt: the turn it starts responds to this message.
    Prompt(MessageId),
    /// A prompt sent into this running turn with the agent's steering extension.
    Steer(MessageId, String),
    /// A prompt sent into this running turn while the first still runs (Antigravity).
    Fold(MessageId, String),
    /// A control, settled by its effect or by the agent refusing it.
    Control(RequestId),
    /// A setting changed: settled by the agent's reply, whatever it changed.
    Set(RequestId),
    /// A best-effort lookup of OpenCode's session title, outside the turn.
    Title { session: String, retry: bool },
}

/// What shows that a control has had its effect.
#[derive(Clone)]
enum Effect {
    /// The turn it interrupted has ended.
    TurnEnded(String),
    /// A session other than this one is running.
    NewSession(Option<String>),
}

/// One chat: its translator, the controls waiting for their effect, the request picking its
/// session, while one is waiting, with the folder it opens the session in, and the folder its
/// session works in once the agent has opened it there.
struct Chat {
    translator: Translator,
    effects: Vec<(RequestId, Effect)>,
    picking: Option<String>,
    opening: Option<String>,
    cwd: Option<String>,
}

/// Which chats a token for the driver's MCP server may send for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Its own chat: the agent keeps the servers of each session (Goose, Cursor).
    Chat,
    /// Every chat in its folder: OpenCode keeps one server of a name for every session in a
    /// folder, the one handed over last, so a call carries the token of whichever chat opened a
    /// session there last, and must name its session.
    Folder,
}

/// Where the core's word on a file goes: the tool call waiting for it.
type FileReply = tokio::sync::oneshot::Sender<Result<(), Refusal>>;

/// A message for a chat, which its translator is fed once it is written. The events it makes
/// settle `settles`.
struct Sent {
    chat: ChatId,
    text: String,
    settles: Vec<RequestId>,
}

/// The ACP driver: one agent process, serving every chat of one agent.
pub struct Acp {
    link: Link<Sent>,
    /// The driver's name for the agent, until the agent names itself.
    name: String,
    version: Option<String>,
    /// What the agent said it can do: take up a session again, with or without replaying it.
    load: bool,
    resume: bool,
    /// OpenCode can list titles but does not push them. A short turn may finish before
    /// its title is ready, so give each chat one delayed retry.
    list_titles: bool,
    title_retries: HashMap<ChatId, tokio::time::Instant>,
    /// Whether `agentCapabilities.promptCapabilities.image` is true (inline `image` blocks).
    prompt_image: bool,
    /// The folder a new session works in.
    cwd: String,
    next_id: i64,
    /// The `initialize` request and its reply, which every chat's translator reads first.
    greeting: Vec<(Direction, String)>,
    chats: HashMap<ChatId, Chat>,
    /// Each chat's session, by the agent's session id.
    sessions: HashMap<String, ChatId>,
    /// Every session a chat has had, and the chat: a session belongs to its chat for good.
    owners: HashMap<String, ChatId>,
    /// The driver's requests the agent has not answered, by id: the chat each is for, and what for.
    requests: HashMap<String, (ChatId, Purpose)>,
    /// The prompt behind each `session/prompt` sent, by its id, until its turn starts.
    starting: HashMap<String, MessageId>,
    /// The prompts each running turn responds to.
    prompts: HashMap<(ChatId, String), Vec<MessageId>>,
    /// Whether the agent takes a message into a running turn (`_session/steering`, which
    /// OpenCode announces in `initialize`), and the ids of those it said it took.
    steers: bool,
    steered: HashSet<String>,
    /// Whether the agent takes a second `session/prompt` into the running turn (Antigravity from
    /// 1.5.28, D-213).
    folds: bool,
    /// Messages for a session no chat has yet, each with that session, as it was found by its
    /// name or its tool call, kept while a session is being picked.
    early: Vec<(String, String)>,
    /// Events read, and files asked to be sent, not yet handed to the core.
    ready: Ready,
    /// The chats that wait for the agent to open a session, or to end what it is doing.
    waits: Waits,
    /// Messages for no chat.
    unrouted: u64,
    /// The kinds of message the driver does not know, from every chat.
    unknown: Unknown,
    /// Chats whose turn the driver asked the agent to cancel, until the turn ends. A request the
    /// agent makes meanwhile is answered as cancelled at once.
    cancelling: HashSet<ChatId>,
    /// Sessions in which Goose is running something by itself: it says so in
    /// `_meta.goose.activeRunId`, and refuses a prompt until it clears it.
    busy: HashSet<String>,
    /// Each tool call seen, by its id, with the session it was in. Cursor's `cursor/update_todos`
    /// names its tool call and no session.
    calls: HashMap<String, Vec<String>>,
    /// Whether the agent takes MCP servers over HTTP, and which chats its tokens may send for.
    takes_http: bool,
    scope: Scope,
    /// Whether the agent names, in every call of its tool, the session that made it (OpenCode,
    /// Goose): a call of such an agent that names none is refused.
    names_caller: bool,
    /// The driver's MCP server, once the settings switch file sending on and the agent takes it,
    /// and the token for it of each chat and folder.
    mcp: Option<Server>,
    tokens: Tokens,
    issued: HashMap<Owner, String>,
    /// The tool calls handed to the core, by the driver's id for each, with their chat, until the
    /// core answers.
    files: HashMap<String, (ChatId, FileReply)>,
    next_file: u64,
}

impl Acp {
    /// Starts the agent with `command`, its program and arguments, in `cwd`, and greets it. `name`
    /// is the driver's name for the agent, such as `opencode`, which events carry until the agent
    /// names itself.
    pub async fn start(command: &[String], cwd: &str, name: &str) -> Result<Self, Unstarted> {
        let (program, args) = command
            .split_first()
            .ok_or(Unstarted::Program(io::ErrorKind::NotFound))?;
        let link = Link::start(
            Command::new(program).args(args).current_dir(cwd),
            Ending::Kill,
        )?;
        Self::greet(link, cwd, name).await
    }

    /// Greets an agent that is already running, over its output and input.
    pub async fn connect(
        output: impl AsyncRead + Unpin + Send + 'static,
        input: impl AsyncWrite + Unpin + Send + 'static,
        cwd: &str,
        name: &str,
    ) -> Result<Self, Unstarted> {
        Self::greet(Link::connect(output, input), cwd, name).await
    }

    async fn greet(mut link: Link<Sent>, cwd: &str, name: &str) -> Result<Self, Unstarted> {
        // Request ids start from the time, so a turn, which is named after the request that
        // started it, never takes the name of a turn from before a restart.
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
        let id = millis * 1000;
        let hello = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                // The agent reads and writes files and runs commands itself; the client shows
                // forms, which is how an agent asks a question.
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                    "elicitation": {"form": {}},
                },
                "clientInfo": {"name": "marmot-agent", "version": env!("CARGO_PKG_VERSION")},
            },
        })
        .to_string();
        let answers = |line: String| {
            let line = mended(line);
            let message: Value = serde_json::from_str(&line).ok()?;
            (message["id"] == id && message.get("method").is_none()).then_some((line, message))
        };
        let (line, message) = link.greet(&hello, answers).await?;
        if let Some(error) = message.get("error") {
            return Err(Unstarted::Refused(error["code"].as_i64()));
        }
        let mut acp = Self {
            link,
            name: name.to_string(),
            version: None,
            load: false,
            resume: false,
            list_titles: false,
            title_retries: HashMap::new(),
            prompt_image: false,
            cwd: cwd.to_string(),
            next_id: id + 1,
            greeting: Vec::new(),
            chats: HashMap::new(),
            sessions: HashMap::new(),
            owners: HashMap::new(),
            requests: HashMap::new(),
            starting: HashMap::new(),
            prompts: HashMap::new(),
            steers: false,
            steered: HashSet::new(),
            folds: false,
            early: Vec::new(),
            ready: Ready::default(),
            waits: Waits::default(),
            unrouted: 0,
            unknown: Unknown::default(),
            cancelling: HashSet::new(),
            busy: HashSet::new(),
            calls: HashMap::new(),
            takes_http: false,
            scope: Scope::Chat,
            names_caller: false,
            mcp: None,
            tokens: Tokens::default(),
            issued: HashMap::new(),
            files: HashMap::new(),
            next_file: 0,
        };
        let result = &message["result"];
        acp.version = result["agentInfo"]["version"].as_str().map(String::from);
        acp.load = result["agentCapabilities"]["loadSession"].as_bool() == Some(true);
        acp.resume = result["agentCapabilities"]["sessionCapabilities"]["resume"].is_object();
        acp.prompt_image =
            result["agentCapabilities"]["promptCapabilities"]["image"].as_bool() == Some(true);
        acp.steers = result["_meta"]["steering"]["supported"].as_bool() == Some(true);
        let name = result["agentInfo"]["name"].as_str().unwrap_or_default();
        let is_antigravity = name.eq_ignore_ascii_case("Antigravity ACP Server");
        // OpenCode, Goose and Cursor declare `mcpCapabilities.http: true`; Antigravity 1.5.18
        // omits `mcpCapabilities` while still connecting to streamable HTTP MCP servers per
        // session. An explicit `false` is still respected.
        acp.takes_http = result["agentCapabilities"]["mcpCapabilities"]["http"]
            .as_bool()
            .unwrap_or(is_antigravity);
        acp.folds = is_antigravity && acp.version.as_deref().is_some_and(folds_prompts);
        if name.eq_ignore_ascii_case("opencode") {
            acp.scope = Scope::Folder;
            acp.list_titles =
                result["agentCapabilities"]["sessionCapabilities"]["list"].is_object();
        }
        acp.names_caller = is_antigravity
            || ["opencode", "goose"]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n));
        acp.greeting = vec![(Direction::Out, hello), (Direction::In, line)];
        Ok(acp)
    }

    /// Gives the agent the driver's `send_file` tool from now on, when it takes MCP servers over
    /// HTTP: starts the driver's MCP server on the loopback address. True when the agent has the
    /// tool. Off unless called, which the core does unless the settings say `send_files = false`
    /// (D-110).
    pub async fn serve_files(&mut self) -> io::Result<bool> {
        if self.takes_http && self.mcp.is_none() {
            self.mcp = Some(Server::start(self.tokens.clone()).await?);
        }
        Ok(self.mcp.is_some())
    }

    /// How long the agent has to read a message, to open a session, or to end a turn it was asked to
    /// cancel or a run it took up by itself, before the driver gives up on it: a minute unless set.
    pub fn set_patience(&mut self, patience: Duration) {
        self.link.set_patience(patience);
    }

    /// Messages that went to no chat.
    pub fn unrouted(&self) -> u64 {
        self.unrouted
    }

    fn id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Sends a message for a chat, without waiting until it is written; the events it makes settle
    /// `settles`. A request is kept, with what it is for, until the agent answers it.
    fn queue(
        &mut self,
        chat: &ChatId,
        request: Option<(String, Purpose)>,
        text: String,
        settles: Vec<RequestId>,
    ) {
        if let Some((id, purpose)) = request {
            if let Purpose::Prompt(message) = &purpose {
                self.starting.insert(id.clone(), message.clone());
            }
            self.requests.insert(id, (chat.clone(), purpose));
        }
        let sent = Sent {
            chat: chat.clone(),
            text: text.clone(),
            settles,
        };
        if let Some(sent) = self.link.queue(&text, Some(sent)) {
            self.feed(&sent.chat, Direction::Out, &sent.text, sent.settles);
        }
    }

    /// Waits until all that was sent is written, for one of the core's requests, which fails if the
    /// agent does not read it in time or has gone (D-066).
    async fn flush(&mut self) -> Result<(), Refusal> {
        while self.link.is_busy() {
            let event = self.link.next(None, &self.ready).await;
            self.take(event);
        }
        match self.link.exit() {
            None => Ok(()),
            Some(_) => Err(Refusal::new(Reason::Failed)),
        }
    }

    /// Makes a request for a chat: its id, and the message to send.
    fn make(&mut self, chat: &ChatId, method: &str, params: Value) -> (String, String) {
        let id = self.id();
        let text =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let id = id.to_string();
        if matches!(method, "session/new" | "session/load" | "session/resume")
            && let Some(c) = self.chats.get_mut(chat)
        {
            c.picking = Some(id.clone());
            c.opening = params["cwd"].as_str().map(String::from);
        }
        (id, text)
    }

    /// Sends a request for a chat, waits until it is written, and gives back its id.
    async fn request(
        &mut self,
        chat: &ChatId,
        method: &str,
        params: Value,
        purpose: Purpose,
    ) -> Result<String, Refusal> {
        let (id, text) = self.make(chat, method, params);
        self.queue(chat, Some((id.clone(), purpose)), text, Vec::new());
        self.flush().await?;
        Ok(id)
    }

    /// Reads on: does what follows from what comes next, takes a call of the agent's tool, or looks a
    /// title up again. With `by`, this holds up everything else, and the agent is given up then for
    /// sure. Safe to drop: nothing of a line, nor a call, is lost.
    async fn read(&mut self, by: Option<Instant>) {
        // A cancelled turn can go on until its file has gone, which is not up to the agent.
        let due = (self.waits.iter().filter(|wait| !self.filing(&wait.chat)))
            .map(|wait| wait.due)
            .min();
        let retry = (self.title_retries.iter()).min_by_key(|(_, at)| **at);
        let retry = retry.map(|(chat, at)| (chat.clone(), *at));
        tokio::select! {
            event = async {
                match by {
                    Some(due) => self.link.next_by(due, &self.ready).await,
                    None => self.link.next(due, &self.ready).await,
                }
            } => self.take(event),
            Some(call) = async { self.mcp.as_mut()?.calls.recv().await } => self.tool_call(call),
            Some(chat) = async {
                let (chat, at) = retry?;
                tokio::time::sleep_until(at).await;
                Some(chat)
            } => self.lookup_title(&chat, true),
        }
    }

    fn take(&mut self, event: LinkEvent<Sent>) {
        match event {
            LinkEvent::Wrote(sent) => {
                if let Some(sent) = sent {
                    self.feed(&sent.chat, Direction::Out, &sent.text, sent.settles);
                }
            }
            LinkEvent::Line(at, line) => {
                self.ready.read(at);
                self.route(&mended(line));
            }
            LinkEvent::Over(exit) => self.stopped(exit),
        }
    }

    /// A new session, a newer lookup or a pushed title supersedes any outstanding request.
    /// Even an agent that never answers costs at most one entry per chat.
    fn forget_lookup(&mut self, chat: &ChatId) {
        self.title_retries.remove(chat);
        self.requests.retain(|_, (owner, purpose)| {
            owner != chat || !matches!(purpose, Purpose::Title { .. })
        });
    }

    /// Queue the request without waiting until it is written, or for the reply. The turn has already
    /// ended. The most recently active session should be on the first page for its folder.
    fn lookup_title(&mut self, chat: &ChatId, retry: bool) {
        self.forget_lookup(chat);
        let Some(session) = self
            .translator(chat)
            .and_then(Translator::session)
            .map(String::from)
        else {
            return;
        };
        let id = self.id();
        let request = json!({"jsonrpc": "2.0", "id": id, "method": "session/list",
            "params": {"cwd": self.folder_of(chat)}});
        self.link.queue(&request.to_string(), None);
        self.requests.insert(
            id.to_string(),
            (chat.clone(), Purpose::Title { session, retry }),
        );
    }

    /// The agent calls the driver's tool. The call goes to the chat whose session it names, which
    /// must be the chat the call's token was given to, or, for OpenCode, a chat whose session works
    /// in the token's folder: OpenCode keeps one server for every session in a folder, so its
    /// calls carry whichever chat's token came last there, and must name their session. A call that
    /// names none goes to the chat of its token, for an agent that never names it (Cursor); Goose
    /// and OpenCode always do, so one of theirs that names none is refused. A call naming a session no chat has, or
    /// another chat's, or naming it in a shape the driver cannot read, is refused, never guessed. A
    /// relative path is made whole from the chat's folder; the core takes only an absolute one,
    /// and follows any `..` itself.
    fn tool_call(&mut self, call: Call) {
        let refuse = |call: Call, detail: &str| {
            let refused = Refusal {
                reason: Reason::Invalid,
                detail: Some(detail.into()),
                unanswered: false,
                ended: false,
            };
            let _ = call.reply.send(Err(refused));
        };
        let chat = match (&call.session, self.scope) {
            (Named::Session(session), scope) => {
                (self.owners.get(session).cloned()).filter(|owner| match scope {
                    Scope::Chat => *owner == call.owner.chat,
                    Scope::Folder => self.folder_of(owner) == call.owner.folder,
                })
            }
            (Named::Nothing, Scope::Chat) if !self.names_caller => Some(call.owner.chat.clone()),
            (Named::Nothing, _) | (Named::Malformed, _) => None,
        };
        let Some(chat) = chat.filter(|c| self.chats.contains_key(c)) else {
            return refuse(call, "the driver cannot tell which chat asked.");
        };
        let Some(path) = call.path.clone().filter(|p| !p.is_empty()) else {
            return refuse(call, "the tool was not given a path.");
        };
        let path = PathBuf::from(self.folder_of(&chat)).join(path);
        self.next_file += 1;
        let id = format!("file-{}", self.next_file);
        self.files.insert(id.clone(), (chat.clone(), call.reply));
        (self.ready).push(Output::SendFile(SendFile { id, chat, path }));
    }

    /// The folder a chat's session works in: the one the agent last opened it in, or else the
    /// driver's own.
    fn folder_of(&self, chat: &ChatId) -> String {
        (self.chats.get(chat).and_then(|c| c.cwd.clone())).unwrap_or_else(|| self.cwd.clone())
    }

    /// Whether a file the chat's agent asked to send waits for the core's word on it.
    fn filing(&self, chat: &ChatId) -> bool {
        self.files.values().any(|(c, _)| c == chat)
    }

    /// The MCP servers a chat's session in `folder` is given: the driver's, when it serves one,
    /// with the token of that chat and folder. A token that cannot be made leaves the session
    /// without the tool.
    fn servers(&mut self, chat: &ChatId, folder: &str) -> Value {
        let Some(server) = &self.mcp else {
            return json!([]);
        };
        let owner = Owner {
            chat: chat.clone(),
            folder: folder.to_string(),
        };
        let token = match self.issued.get(&owner) {
            Some(token) => token.clone(),
            None => {
                let Ok(token) = mcp::token() else {
                    return json!([]);
                };
                let Ok(mut tokens) = self.tokens.lock() else {
                    return json!([]);
                };
                tokens.insert(token.clone(), owner.clone());
                self.issued.insert(owner, token.clone());
                token
            }
        };
        server.for_session(&token)
    }

    /// Gives a message from the agent to the chat it is for, and answers the agent's requests
    /// that nobody in the chat is asked about.
    #[expect(clippy::too_many_lines, reason = "#506: split it before you change it")]
    fn route(&mut self, line: &str) {
        let message: Value = serde_json::from_str(line).unwrap_or(Value::Null);
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            let named = message["params"]["sessionId"].as_str().map(String::from);
            let call = message["params"]["update"]["toolCallId"].as_str();
            if let (Some(s), Some(call)) = (&named, call) {
                let sessions = self.calls.entry(call.to_string()).or_default();
                if !sessions.contains(s) {
                    sessions.push(s.clone());
                }
            }
            // A request that names only its tool call is for that call's session, when only one
            // session has a call of that id.
            let session = named.or_else(|| {
                let call = message["params"]["toolCallId"].as_str()?;
                match self.calls.get(call).map(Vec::as_slice) {
                    Some([only]) => Some(only.clone()),
                    _ => None,
                }
            });
            let chat = session.as_ref().and_then(|s| self.sessions.get(s)).cloned();
            // Goose says when it runs something by itself, and when it is done.
            if let (Some(s), Some(run)) = (
                &session,
                message["params"]["update"]["_meta"]["goose"].get("activeRunId"),
            ) {
                if run.is_string() {
                    self.busy.insert(s.clone());
                } else {
                    self.busy.remove(s);
                    let idle = chat
                        .as_ref()
                        .filter(|c| self.translator(c).is_some_and(|t| t.turn().is_none()));
                    if let Some(c) = idle.cloned() {
                        self.cancelling.remove(&c);
                    }
                }
            }
            match (&chat, &session) {
                (Some(chat), _) => {
                    let update = &message["params"]["update"];
                    if self.list_titles
                        && method == "session/update"
                        && update["sessionUpdate"] == "session_info_update"
                        && update.get("title").is_some()
                    {
                        self.forget_lookup(chat);
                    }
                    self.feed(chat, Direction::In, line, Vec::new());
                }
                // A session being picked can speak before the reply that picks it.
                (None, Some(s)) if self.picking() => {
                    self.ready.keep(line);
                    self.early.push((s.clone(), line.to_string()));
                    return;
                }
                (None, _) => {
                    self.unrouted += 1;
                    // No translator reads it, which would note a kind it does not know.
                    if method != "session/update" && !REQUESTS.contains(&method) {
                        let name = kind_name(method, message.get("id").is_some());
                        self.unknown.saw(&name);
                    }
                }
            }
            if let Some(id) = message.get("id") {
                // A request no person answers: Cursor's to-do list is taken, anything else is
                // refused, so the agent does not wait for ever. That includes a permission or a
                // form the translator could not read or show, such as a form at a web address,
                // which the driver never offers: refused as the official library refuses a
                // request it cannot read.
                let shown = (chat.as_ref())
                    .and_then(|c| self.translator(c))
                    .is_some_and(|t| t.waits_on(&id.to_string()));
                let reply = match method {
                    _ if chat.is_none() => unclaimed(&message),
                    "session/request_permission" | "elicitation/create" if shown => None,
                    "session/request_permission" | "elicitation/create" => Some(unreadable(id)),
                    _ => unclaimed(&message),
                };
                if let Some(reply) = reply {
                    self.link.queue(&reply.to_string(), None);
                }
                // A turn being cancelled asks nobody: what it asks now is answered as cancelled.
                if let Some(chat) = chat.filter(|c| self.cancelling.contains(c)) {
                    let replies = self
                        .translator(&chat)
                        .map(Translator::cancel_replies)
                        .unwrap_or_default();
                    for reply in replies {
                        self.queue(&chat, None, reply, Vec::new());
                    }
                }
            }
            return;
        }
        let id = message.get("id").map(Value::to_string);
        let Some((chat, purpose)) = id.as_ref().and_then(|id| self.requests.remove(id)) else {
            self.unrouted += 1;
            return;
        };
        let refused = message.get("error").is_some();
        let mut settles = Vec::new();
        let lookup = self.list_titles && !refused && matches!(purpose, Purpose::Prompt(_));
        let mut picked = None;
        match purpose {
            Purpose::Pick(session) => picked = Some(session),
            Purpose::Title { session, retry } => {
                // Never feed the entire page or a lookup error to the chat.
                if !refused
                    && let Some(c) = self.chats.get_mut(&chat)
                    && c.translator.session() == Some(session.as_str())
                {
                    if let Some(events) = c.translator.listed_title(line) {
                        for event in events {
                            self.ready_event(&chat, event, Vec::new(), true, None);
                        }
                    } else if !retry {
                        self.title_retries
                            .insert(chat, tokio::time::Instant::now() + Duration::from_secs(5));
                    }
                }
                return;
            }
            Purpose::Prompt(_) => {
                if refused && let Some(id) = &id {
                    self.starting.remove(id); // no turn will start
                }
            }
            // A prompt joins a running turn only once the agent says it took it. Taken, it is
            // never sent again, even when the turn's end was read first and no longer names it.
            Purpose::Steer(prompt, turn) => {
                if message["result"]["outcome"] == "injected"
                    && let Some(id) = &id
                {
                    self.steered.insert(id.clone());
                    if let Some(prompts) = self.prompts.get_mut(&(chat.clone(), turn)) {
                        prompts.push(prompt);
                    }
                }
            }
            // A prompt the agent takes while a turn runs is answered only when its own work is
            // done, so only a refusal is news: the turn goes on without it.
            Purpose::Fold(prompt, turn) => {
                if refused && let Some(prompts) = self.prompts.get_mut(&(chat.clone(), turn)) {
                    prompts.retain(|p| *p != prompt);
                }
            }
            // The agent refused a control: the event the refusal makes settles it, unless its
            // effect already did.
            Purpose::Control(request) => {
                if refused && self.unsettled(&chat, &request) {
                    settles.push(request);
                }
            }
            // A setting is settled by the reply, refused or not, even one that changed nothing.
            Purpose::Set(request) => settles.push(request),
        }
        // The session works in its folder once the agent has opened it there, and not before.
        if let Some(c) = self.chats.get_mut(&chat)
            && c.picking == id
        {
            c.picking = None;
            let opened = c.opening.take();
            if !refused && opened.is_some() {
                c.cwd = opened;
            }
        }
        self.feed(&chat, Direction::In, line, settles);
        if lookup {
            self.lookup_title(&chat, false);
        }
        // What a session said before it was picked goes to it now. What names a session still
        // unknown waits while a session is being picked. Then no chat has that session: it is
        // passed over, and a request among it answered, so the agent does not wait for ever.
        for (session, line) in std::mem::take(&mut self.early) {
            let known = self.sessions.contains_key(&session);
            if !known && self.picking() {
                self.early.push((session, line));
                continue;
            }
            self.ready.let_go(&line);
            if known {
                self.route(&line);
                continue;
            }
            self.unrouted += 1;
            let message: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if let Some(reply) = unclaimed(&message) {
                self.link.queue(&reply.to_string(), None);
            }
        }
        if let Some(wanted) = picked {
            self.picked(&chat, wanted.as_deref());
        }
    }

    /// Whether a request to start or take up a session is waiting for the agent, in any chat.
    fn picking(&self) -> bool {
        self.chats.values().any(|c| c.picking.is_some())
    }

    /// Takes a control off the list of those waiting for their effect; false if it was not there.
    fn unsettled(&mut self, chat: &ChatId, request: &RequestId) -> bool {
        let Some(c) = self.chats.get_mut(chat) else {
            return false;
        };
        let before = c.effects.len();
        c.effects.retain(|(r, _)| r != request);
        c.effects.len() != before
    }

    /// Feeds a message to a chat's translator and makes its events ready.
    fn feed(&mut self, chat: &ChatId, direction: Direction, text: &str, settles: Vec<RequestId>) {
        let Some(c) = self.chats.get_mut(chat) else {
            return;
        };
        let before = c.translator.session().map(String::from);
        let events = c.translator.feed(direction, text);
        for kind in c.translator.take_unknown() {
            self.unknown.saw(&kind);
        }
        let after = c.translator.session().map(String::from);
        let turn_request = c.translator.turn_request().map(String::from);
        // Cancelling lasts until the turn ends, and until Goose ends a run of its own.
        let own_run = after.as_ref().is_some_and(|s| self.busy.contains(s));
        if c.translator.turn().is_none() && !own_run {
            self.cancelling.remove(chat);
        }
        if before != after {
            if self.list_titles {
                self.forget_lookup(chat);
            }
            if let Some(old) = before {
                self.sessions.remove(&old);
            }
            if let Some(new) = after {
                self.owners.insert(new.clone(), chat.clone());
                self.sessions.insert(new, chat.clone());
            }
        }
        // What a message settles goes with the event it made itself, the last: the translator
        // first sends any text it was holding.
        let mut settles = settles;
        let last = events.len().saturating_sub(1);
        for (at, event) in events.into_iter().enumerate() {
            let settled = if at == last {
                std::mem::take(&mut settles)
            } else {
                Vec::new()
            };
            self.ready_event(chat, event, settled, true, turn_request.as_deref());
        }
    }

    /// Makes an event ready for the core. An event the agent sent shows the effect of a control;
    /// one the driver made when the agent stopped does not (`seen` false): that control failed,
    /// and the core settles it so (D-058).
    fn ready_event(
        &mut self,
        chat: &ChatId,
        event: AgentEvent,
        mut settles: Vec<RequestId>,
        seen: bool,
        turn_request: Option<&str>,
    ) {
        let Some(c) = self.chats.get_mut(chat) else {
            return;
        };
        let header = event.header();
        let turn = header.turn.as_ref().map(|t| t.as_str().to_string());
        let ended = !matches!(header.state, State::Running | State::Waiting);
        let session = header.session.as_ref().map(|s| s.as_str().to_string());
        c.effects.retain(|(request, effect)| {
            let shown = seen
                && match (effect, event.body()) {
                    (Effect::TurnEnded(t), Body::Turn(_)) => ended && turn.as_deref() == Some(t),
                    (Effect::NewSession(old), Body::Session(_)) => {
                        header.state == State::Running && session != *old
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
                let key = (chat.clone(), turn);
                if !self.prompts.contains_key(&key) {
                    let prompt = turn_request.and_then(|r| self.starting.remove(r));
                    self.prompts
                        .insert(key.clone(), prompt.into_iter().collect());
                }
                if ended {
                    self.prompts.remove(&key).unwrap_or_default() // nothing more comes for it
                } else {
                    self.prompts[&key].clone()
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

    /// The agent has gone: each translator closes what it can, and nothing more will come.
    fn stopped(&mut self, exit: Exit) {
        // What a message waited for can fail the same way with the next agent when it is the
        // message's own session, or a run that comes back after every restart. Given up, the agent
        // failed only the chats whose time is over.
        let late = (exit == Exit::GivenUp).then(now);
        let (chats, requests, busy) = (&self.chats, &self.requests, &self.busy);
        self.waits.ended(|wait| {
            let Some(c) = chats.get(&wait.chat) else {
                return false;
            };
            let picking = c.picking.as_ref().and_then(|id| requests.get(id));
            let own_session = matches!(picking, Some((_, Purpose::Pick(_))));
            let own_run = c.translator.turn().is_none()
                && c.translator.session().is_some_and(|s| busy.contains(s));
            (own_session || own_run) && late.is_none_or(|now| wait.due <= now)
        });
        let chats: Vec<ChatId> = self.chats.keys().cloned().collect();
        for chat in chats {
            let events = match self.chats.get_mut(&chat) {
                Some(c) => c.translator.harness_stopped(),
                None => continue,
            };
            for event in events {
                self.ready_event(&chat, event, Vec::new(), false, None);
            }
        }
        self.requests.clear();
        self.starting.clear();
        self.steered.clear();
        self.early.clear();
    }
}

/// Whether an Antigravity of this version takes a second `session/prompt` into a running turn:
/// 1.5.28 and after (D-213).
fn folds_prompts(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>());
    matches!((parts.next(), parts.next(), parts.next()),
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) if (a, b, c) >= (1, 5, 28))
}

/// The error for a request of the agent's that the driver cannot take: invalid params, as the
/// official library answers one it cannot read.
fn unreadable(id: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "Invalid params"}})
}

/// The answer to a request of the agent's that no person is asked about, or that no chat takes;
/// none for a message that is not a request. Cursor's to-do list is taken. A permission or a form
/// for a session no chat has is refused as the official library refuses a request for a session
/// it does not have: resource not found, naming the session; one naming no session, as one it
/// cannot read. Anything else the driver does not offer.
fn unclaimed(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let method = message.get("method")?.as_str()?;
    let reply = match method {
        "cursor/update_todos" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "session/request_permission" | "elicitation/create" => {
            match message["params"]["sessionId"].as_str() {
                Some(session) => {
                    let error = acp::Error::session_not_found(session.to_string());
                    json!({"jsonrpc": "2.0", "id": id, "error": error})
                }
                None => unreadable(id),
            }
        }
        _ => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}})
        }
    };
    Some(reply)
}

// -- the core's requests

impl Acp {
    /// Makes a chat's translator the first time the chat is seen.
    fn chat(&mut self, chat: &ChatId) {
        if self.chats.contains_key(chat) {
            return;
        }
        let mut translator = Translator::named(&self.name);
        for (direction, text) in &self.greeting {
            let _ = translator.feed(*direction, text);
        }
        self.chats.insert(
            chat.clone(),
            Chat {
                translator,
                effects: Vec::new(),
                picking: None,
                opening: None,
                cwd: None,
            },
        );
    }

    fn translator(&self, chat: &ChatId) -> Option<&Translator> {
        self.chats.get(chat).map(|c| &c.translator)
    }

    /// Whether the agent has yet to read what was sent, to open the chat's session, or to end what it
    /// was asked to cancel there.
    fn blocked(&self, chat: &ChatId) -> bool {
        let waits = self.picks(chat) || self.cancelling.contains(chat);
        (waits || self.link.is_busy()) && self.link.exit().is_none()
    }

    /// Whether the chat's session is being picked.
    fn picks(&self, chat: &ChatId) -> bool {
        self.chats.get(chat).is_some_and(|c| c.picking.is_some())
    }

    /// Whether the driver can take `next` at once. If not, its chat waits, and what a message needs
    /// first is under way (D-244). A control waits only for a session that is being picked.
    fn ready_for(&mut self, next: Next<'_>, joins: bool) -> bool {
        let due = self.link.due();
        if !self.waits.begin(next, due) {
            return false; // until the core is told to ask again
        }
        let ready = match next {
            Next::Prompt(prompt) => self.prepare(prompt, joins),
            Next::Control(chat) => !self.picks(chat),
        };
        if ready {
            self.waits.end(next.chat(), due);
        }
        ready
    }

    /// Whether the agent can take the message at once, or never will: [`Waits::refusal`] then says
    /// why. If not, this asks the agent for what has to come first. A message during a turn joins
    /// it, if it may (`joins`) and the agent takes one, and otherwise the turn is cancelled
    /// (`mid_turn: restart`). A chat with no session gets one, and so does one whose message names
    /// another, to take up.
    ///
    /// Last comes a run of Goose's own: it carries on, by itself, with the turn a restart cut off
    /// once the session is taken up again, says so in `_meta.goose.activeRunId`, and refuses a
    /// prompt until it clears it. A restart closes that turn (D-070), so the driver cancels the run.
    /// Other agents say nothing of the kind, and are not waited for.
    fn prepare(&mut self, prompt: &Prompt, joins: bool) -> bool {
        if self.link.exit().is_some() || self.waits.refuses(prompt) {
            return true;
        }
        let chat = &prompt.chat.id;
        // The core names a session only to take it up again (D-065).
        let wanted = prompt.session.as_ref().map(|s| s.as_str());
        // A session belongs to its chat for good.
        if (wanted.and_then(|w| self.owners.get(w))).is_some_and(|owner| owner != chat) {
            self.waits.refuse(chat, Refusal::new(Reason::Invalid));
            return true;
        }
        self.chat(chat);
        if self.link.is_busy() || self.picks(chat) {
            return false;
        }
        let translator = &self.chats[chat].translator;
        let session = translator.session();
        if translator.turn().is_some() {
            if joins && self.may_join(chat, prompt) {
                return true;
            }
        } else if session.is_none() || (wanted.is_some() && wanted != session) {
            return !self.pick(chat, wanted, prompt.chat.folder.as_deref());
        } else if !session.is_some_and(|s| self.busy.contains(s)) {
            return true;
        }
        for message in self.cancellation(chat) {
            self.queue(chat, None, message, Vec::new());
        }
        false
    }

    /// Waits until the driver is ready for `next`, for a caller that did not ask first. The core
    /// does, and never waits here, but for a message the agent did not take into its turn.
    async fn until_ready(&mut self, next: Next<'_>, joins: bool) -> Result<(), Refusal> {
        let chat = next.chat();
        while !self.ready_for(next, joins) {
            // Here too, one that waits on the core's word on a file would never end.
            while self.blocked(chat) && !self.filing(chat) {
                self.read(None).await;
            }
            self.waits.end(chat, self.link.due());
            if self.blocked(chat) {
                return Err(Refusal::new(Reason::Busy));
            }
        }
        let refusal = match next {
            Next::Prompt(prompt) => self.waits.refusal(prompt),
            Next::Control(_) => None,
        };
        match refusal {
            Some(refusal) => Err(refusal),
            None if self.link.exit().is_some() => Err(Refusal::ended()),
            None => Ok(()),
        }
    }

    /// Asks the agent to make `session` the chat's session, or, if it is none, to start a new one. A
    /// session is taken up with `session/resume` when the agent offers it, which replays nothing, and
    /// otherwise with `session/load`, whose replay the translator does not send again. False when the
    /// agent can take up none: the message is refused.
    ///
    /// The session works in `folder`, the chat's, or else the driver's own (D-101).
    fn pick(&mut self, chat: &ChatId, session: Option<&str>, folder: Option<&Path>) -> bool {
        let method = match session {
            None => "session/new",
            Some(_) if self.resume => "session/resume",
            Some(_) if self.load => "session/load",
            Some(_) => {
                self.waits.refuse(chat, Refusal::new(Reason::NotSupported));
                return false;
            }
        };
        let cwd = self.cwd_for(folder);
        let mut params = json!({"cwd": cwd, "mcpServers": self.servers(chat, &cwd)});
        // A session to take up is the chat's from the moment it is asked for, and what the agent
        // replays of it goes to the chat.
        if let Some(s) = session {
            params["sessionId"] = s.into();
            self.owners.insert(s.to_string(), chat.clone());
            self.sessions.insert(s.to_string(), chat.clone());
        }
        let (id, text) = self.make(chat, method, params);
        let purpose = Purpose::Pick(session.map(String::from));
        self.queue(chat, Some((id, purpose)), text, Vec::new());
        true
    }

    /// The agent has answered for the session a message waits for, `wanted` or a new one. One it did
    /// not open is not the chat's, and the message is refused: the chat shows why.
    fn picked(&mut self, chat: &ChatId, wanted: Option<&str>) {
        let session = self.translator(chat).and_then(Translator::session);
        if session.is_some() && (wanted.is_none() || session == wanted) {
            return;
        }
        if let Some(wanted) = wanted {
            self.sessions.remove(wanted);
            self.owners.remove(wanted);
        }
        self.waits.refuse(chat, Refusal::new(Reason::Failed));
    }

    /// The folder a session works in: the chat's, or else the driver's own (D-101).
    fn cwd_for(&self, folder: Option<&Path>) -> String {
        folder.map_or_else(|| self.cwd.clone(), |f| f.to_string_lossy().into_owned())
    }

    /// The chat's running turn and its session, when a message may join it instead of restarting
    /// it. None when no turn is running, for a slash command, which OpenCode reads as plain text
    /// when steered, for a message for a turn being stopped, which would end with the turn, and
    /// for a message for another session.
    fn running_turn(&self, chat: &ChatId, prompt: &Prompt) -> Option<(String, Option<String>)> {
        if prompt.text.starts_with('/') || self.cancelling.contains(chat) {
            return None;
        }
        let translator = self.translator(chat)?;
        let turn = translator.turn().map(String::from)?;
        let session = translator.session().map(String::from);
        if prompt.session.is_some()
            && prompt.session.as_ref().map(|s| s.as_str()) != session.as_deref()
        {
            return None;
        }
        Some((turn, session))
    }

    /// Whether the agent is offered the message for the chat's running turn. Antigravity is not
    /// while it waits on a permission or a question, over which it refuses a prompt.
    fn may_join(&self, chat: &ChatId, prompt: &Prompt) -> bool {
        let asking = || self.translator(chat).is_some_and(Translator::asking);
        self.running_turn(chat, prompt).is_some() && (self.steers || (self.folds && !asking()))
    }

    /// Sends a prompt into the chat's running turn (`mid_turn: fold`), and waits for the agent's
    /// word on it. False when no turn is running, or the agent did not take it: its turn had just
    /// ended, or it refused. The prompt then goes as any other. So does a slash command, which
    /// OpenCode reads as plain text when steered, and a message for a turn being stopped, which
    /// would end with the turn.
    async fn steer(
        &mut self,
        chat: &ChatId,
        prompt: &Prompt,
        blocks: &[acp::ContentBlock],
    ) -> Result<bool, Refusal> {
        let Some((turn, session)) = self.running_turn(chat, prompt) else {
            return Ok(false);
        };
        let params = json!({"sessionId": session, "prompt": blocks});
        let purpose = Purpose::Steer(prompt.message.clone(), turn);
        let id = (self.request(chat, "_session/steering", params, purpose)).await?;
        let due = self.link.due();
        while self.requests.contains_key(&id) {
            self.read(Some(due)).await;
        }
        if self.link.exit().is_some() {
            // The agent may have taken it, or may yet: nothing more is read from it, so a prompt
            // the core is told failed is never answered (D-066).
            return Err(Refusal::new(Reason::Failed));
        }
        Ok(self.steered.remove(&id))
    }

    /// Sends the prompt to Antigravity while its turn runs, as a second `session/prompt`: the agent
    /// takes the turn over to it and its tool calls and background tasks go on (D-213). The agent's
    /// word on it comes with the end of its work, so none is waited for. False when the prompt must
    /// go the old way, cancelling the turn first: it is a command, the turn is being stopped, or
    /// the agent waits on a permission or a question, which it refuses a prompt over. A refusal
    /// that crosses a request the driver has not yet read is an error event, and the turn goes on.
    async fn fold(
        &mut self,
        chat: &ChatId,
        prompt: &Prompt,
        blocks: &[acp::ContentBlock],
    ) -> Result<bool, Refusal> {
        let Some((turn, session)) = self.running_turn(chat, prompt) else {
            return Ok(false);
        };
        if self.translator(chat).is_some_and(Translator::asking) {
            return Ok(false);
        }
        let params = json!({"sessionId": session, "prompt": blocks});
        let purpose = Purpose::Fold(prompt.message.clone(), turn.clone());
        self.request(chat, "session/prompt", params, purpose)
            .await?;
        if let Some(prompts) = self.prompts.get_mut(&(chat.clone(), turn)) {
            prompts.push(prompt.message.clone());
        }
        Ok(true)
    }

    /// What cancels what the agent does in the chat: it is told that nobody will answer what it is
    /// waiting on, then asked to stop (ACP's `session/cancel`).
    fn cancellation(&mut self, chat: &ChatId) -> Vec<String> {
        self.cancelling.insert(chat.clone());
        let translator = self.translator(chat);
        let mut messages = translator.map_or_else(Vec::new, Translator::cancel_replies);
        let session = translator.and_then(Translator::session);
        let note =
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}});
        messages.push(note.to_string());
        messages
    }

    /// The chat that has the answer's item waiting, and the reply to send it, or else the most
    /// telling refusal.
    fn chat_with_item(&self, answer: &Answer) -> Result<(ChatId, String), Refusal> {
        let mut refusal = Refusal::new(Reason::UnknownItem);
        for (chat, c) in &self.chats {
            match c.translator.reply(answer) {
                Ok(reply) => return Ok((chat.clone(), reply)),
                Err(r) if r.reason == Reason::UnknownItem => {}
                Err(r) => refusal = r,
            }
        }
        Err(refusal)
    }
}

impl Driver for Acp {
    fn harness(&self) -> Harness {
        Harness {
            name: self.name.clone(),
            version: self.version.clone(),
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: true,
            // ACP v1 has no message during a turn: the driver cancels the turn, then prompts,
            // unless the agent takes one with its steering extension.
            mid_turn: if self.steers || self.folds {
                MidTurn::Fold
            } else {
                MidTurn::Restart
            },
            sessions: Sessions::Core,
            resume: self.resume || self.load,
            approvals: true,
            // ACP v1 requires every agent to support `resource_link` in prompts; images also go
            // inline as `image` blocks when `promptCapabilities.image` is true.
            files_in: FilesIn::Any,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    fn folder(&self) -> Option<PathBuf> {
        Some(PathBuf::from(&self.cwd))
    }

    fn ready(&mut self, next: Next<'_>) -> bool {
        self.ready_for(next, true)
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        if self.link.exit().is_some() {
            let refusal = self.waits.refusal(&prompt);
            return Err(refusal.unwrap_or_else(Refusal::ended));
        }
        let blocks = prompt_blocks(&prompt, self.prompt_image).await?;
        self.until_ready(Next::Prompt(&prompt), true).await?;
        let chat = prompt.chat.id.clone();
        // Whether the agent is offered the message for its running turn. It may not take it.
        let offered = self.steers && self.running_turn(&chat, &prompt).is_some();
        if offered && self.steer(&chat, &prompt, &blocks).await? {
            return Ok(());
        }
        if self.folds && self.fold(&chat, &prompt, &blocks).await? {
            return Ok(());
        }
        // It goes as a prompt of its own. The turn that the agent did not take it into is cancelled
        // first. One that waits on the core's word on a file cannot end while the core waits here for
        // it to: the chat is busy.
        let running = self.translator(&chat).and_then(Translator::turn).is_some();
        if running && self.filing(&chat) {
            return Err(Refusal::new(Reason::Busy));
        }
        // If it never ends, the message waits for the next driver, unless this one's agent was
        // offered it (D-180).
        let ready = self.until_ready(Next::Prompt(&prompt), false).await;
        ready.map_err(|refusal| Refusal {
            ended: refusal.ended && !offered,
            ..refusal
        })?;
        let session = self
            .translator(&chat)
            .and_then(Translator::session)
            .map(String::from);
        let params = json!({"sessionId": session, "prompt": blocks});
        self.request(
            &chat,
            "session/prompt",
            params,
            Purpose::Prompt(prompt.message.clone()),
        )
        .await?;
        Ok(())
    }

    async fn answer(&mut self, answer: Answer) -> Result<(), Refusal> {
        if self.link.exit().is_some() {
            return Err(Refusal::ended());
        }
        self.flush().await?; // what is written first may be an answer to the same item
        let (chat, text) = self.chat_with_item(&answer)?;
        // The reply's event, fed back, shows the answer: it settles it.
        self.queue(&chat, None, text, vec![answer.request]);
        self.flush().await
    }

    async fn control(&mut self, control: Control) -> Result<(), Refusal> {
        if self.link.exit().is_some() {
            return Err(Refusal::ended());
        }
        self.flush().await?; // what is written first may cancel the same turn
        let request = control.request.clone();
        match &control.action {
            Action::Interrupt { turn, .. } => {
                let chat = (self.chats.iter())
                    .find(|(_, c)| c.translator.turn() == Some(turn.as_str()))
                    .map(|(chat, _)| chat.clone())
                    .ok_or_else(|| Refusal::new(Reason::NothingToDo))?;
                if let Some(c) = self.chats.get_mut(&chat) {
                    c.effects
                        .push((request, Effect::TurnEnded(turn.as_str().to_string())));
                }
                for message in self.cancellation(&chat) {
                    self.queue(&chat, None, message, Vec::new());
                }
                self.flush().await
            }
            Action::NewSession { chat, session } => {
                let chat_folder = chat.folder.clone();
                let chat = chat.id.clone();
                self.chat(&chat);
                self.until_ready(Next::Control(&chat), true).await?;
                // A session is replaced only when it is idle.
                if self.translator(&chat).and_then(Translator::turn).is_some() {
                    return Err(Refusal::new(Reason::Busy));
                }
                // Only a session other than the one the chat is in shows the effect. The core
                // names the session it saved, and none before it has seen one, so the driver's own
                // comes first: an edit of the chat's session must not settle the request.
                let current = self.translator(&chat).and_then(Translator::session);
                let old = (current.map(str::to_string))
                    .or_else(|| session.as_ref().map(|s| s.as_str().to_string()));
                if let Some(c) = self.chats.get_mut(&chat) {
                    c.effects.push((request.clone(), Effect::NewSession(old)));
                }
                let cwd = self.cwd_for(chat_folder.as_deref());
                let params = json!({"cwd": cwd, "mcpServers": self.servers(&chat, &cwd)});
                self.request(&chat, "session/new", params, Purpose::Control(request))
                    .await?;
                Ok(())
            }
            Action::Set {
                session,
                setting,
                value,
            } => {
                let chat = (self.sessions.get(session.as_str()).cloned())
                    .ok_or_else(|| Refusal::new(Reason::UnknownItem))?;
                let params =
                    json!({"sessionId": session.as_str(), "configId": setting, "value": value});
                self.request(
                    &chat,
                    "session/set_config_option",
                    params,
                    Purpose::Set(request),
                )
                .await?;
                Ok(())
            }
            // An ACP session offers no actions of its own.
            Action::Own { .. } => Err(Refusal::new(Reason::UnknownItem)),
        }
    }

    async fn next_event(&mut self) -> Option<Output> {
        loop {
            if let Some(output) = self.ready.pop() {
                return Some(output);
            }
            let over = self.waits.iter().find(|wait| !self.blocked(&wait.chat));
            if let Some(chat) = over.map(|wait| wait.chat.clone()) {
                self.waits.end(&chat, self.link.due());
                self.ready.push(Output::AskAgain(chat));
            } else if self.link.exit().is_some() {
                return None;
            } else {
                self.read(None).await;
            }
        }
    }

    async fn exit(&mut self) -> Option<Exit> {
        self.link.exit()
    }

    fn notes(&mut self) -> Vec<Note> {
        let mut notes = self.unknown.take();
        if let Some(server) = &mut self.mcp {
            notes.extend(std::iter::from_fn(|| server.notes.try_recv().ok()));
        }
        notes
    }

    fn arrived(&self) -> Option<std::time::Instant> {
        self.ready.arrived()
    }

    async fn file_sent(&mut self, id: String, result: Result<(), Refusal>) {
        // The agent hears it as the tool's result. One that has gone hears nothing.
        if let Some((chat, reply)) = self.files.remove(&id) {
            let _ = reply.send(result);
            self.waits.renew(&chat, self.link.due());
        }
    }
}

/// Raw byte cap so an inline base64 `image` block stays within 5 MiB on the ACP stdio line.
/// Larger images fall back to a `resource_link`.
const MAX_INLINE_IMAGE_BYTES: usize = 5 * 1024 * 1024 * 3 / 4;

/// Turns a prompt and its staged attachments into ACP content blocks: images within
/// [`MAX_INLINE_IMAGE_BYTES`] go as inline base64 `image` blocks when `prompt_image` is true, and
/// all other files (or oversized images, or images when `prompt_image` is false) go as baseline
/// `resource_link` blocks (`file://` URI).
async fn prompt_blocks(
    prompt: &Prompt,
    prompt_image: bool,
) -> Result<Vec<acp::ContentBlock>, Refusal> {
    let mut blocks = vec![acp::ContentBlock::Text(acp::TextContent::new(
        prompt.words(),
    ))];
    for attachment in &prompt.attachments {
        if !attachment.path.is_absolute() {
            return Err(Refusal::new(Reason::Invalid));
        }
        let media_type = attachment
            .media_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let media_type = if media_type.is_empty() {
            "application/octet-stream".to_string()
        } else {
            media_type
        };
        let uri = file_uri(&attachment.path);
        if media_type.starts_with("image/") && prompt_image {
            let meta = tokio::fs::metadata(&attachment.path)
                .await
                .map_err(|_| Refusal::new(Reason::Failed))?;
            if meta.is_file() && meta.len() > 0 && meta.len() <= MAX_INLINE_IMAGE_BYTES as u64 {
                let bytes = tokio::fs::read(&attachment.path)
                    .await
                    .map_err(|_| Refusal::new(Reason::Failed))?;
                if !bytes.is_empty() && bytes.len() <= MAX_INLINE_IMAGE_BYTES {
                    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    blocks.push(acp::ContentBlock::Image(
                        acp::ImageContent::new(data, media_type).uri(uri),
                    ));
                    continue;
                }
            }
        }
        let name = if attachment.name.is_empty() {
            attachment
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "file".into())
        } else {
            attachment.name.clone()
        };
        blocks.push(acp::ContentBlock::ResourceLink(
            acp::ResourceLink::new(name, uri).mime_type(media_type),
        ));
    }
    Ok(blocks)
}

/// Encodes an absolute filesystem path as a `file://` URI, percent-encoding non-unreserved bytes.
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut uri = String::with_capacity("file://".len() + bytes.len());
    uri.push_str("file://");
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri
}
