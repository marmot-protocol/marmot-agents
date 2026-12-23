//! What an ACP agent says, turned into agent events.
//!
//! The translator reads every message on the connection, in both directions, in the order they
//! went. It needs the client's side too: a turn is the client's `session/prompt`, and the client's
//! reply to a permission request is how it knows the answer. It does no input or output of its own,
//! so it is tested by replaying recordings (`fixtures/recordings/acp`), and must produce the events
//! the prototype produces for each (`expected/` beside them).
//!
//! What only ACP brings:
//!
//! - **A turn has no id.** It starts with the client's `session/prompt` and ends with the reply to
//!   it. The translator names it after the session and that request's id, so the driver must never
//!   use a request id twice in a session, across a restart too.
//! - **Words and thinking arrive in chunks.** An item is sent whole, never as the text so far
//!   (D-012). The chunks of one message become one `message` or `reasoning` item, sent when anything
//!   else arrives or the turn ends. Its native message is the list of the chunks' `params`, in order,
//!   each the exact text that arrived.
//! - **`session/load` replays the conversation** before the agent replies to it. The chat already
//!   holds all of it, so nothing in the replay becomes an event.
//!
//! The native message of any other event is the whole `params` of the agent's message, or the whole
//! `result` or `error` of a reply, as the exact text that arrived. For a session list, only the
//! entry for this chat belongs to it. An event the driver makes up carries none.

use agent_client_protocol_schema::MaybeUndefined;
use agent_client_protocol_schema::v1::{
    ContentBlock, CreateElicitationRequest, CreateElicitationResponse, ElicitationAction,
    ElicitationContentValue, ElicitationMode, ElicitationScope, InitializeResponse,
    LoadSessionResponse, NewSessionResponse, PlanEntryStatus, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionResponse, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOptions, SessionInfo, SessionNotification, SessionUpdate,
    SetSessionConfigOptionResponse, StopReason, ToolCallContent, ToolCallStatus,
    ToolKind as AcpKind,
};
use marmot_agent_driver::{Answer, Given, Reason, Refusal};
use marmot_agent_events::body::{
    AnswerVia, Answered, Approval, ApprovalAnswer, Asked, Change, ChangeKind, Choice, Command,
    Context, Effect, Error, Message, Notice, NoticeKind, Offered, Plan, PlanEntry, PlanEntryState,
    Question, Reasoning, Session, Setting, StartedBy, Tool, ToolKind, Turn, Usage,
};
use marmot_agent_events::{AgentEvent, Body, Header, Native, State};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Which way a message went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// From the agent to the driver.
    In,
    /// From the driver to the agent.
    Out,
}

/// A JSON-RPC message, with its parts kept as the text that arrived.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(default, borrow)]
    id: Option<&'a RawValue>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default, borrow)]
    params: Option<&'a RawValue>,
    #[serde(default, borrow)]
    result: Option<&'a RawValue>,
    #[serde(default, borrow)]
    error: Option<&'a RawValue>,
}

/// What an error reply says.
#[derive(Deserialize)]
struct ErrorReply {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

/// A request the client sent: its method, the session it names, and where it was sent.
struct Sent {
    method: String,
    session: Option<String>,
    owner: Owner,
}

/// A request from the agent that the client has not answered.
enum Asked_ {
    /// Each choice's id, and the option id the agent takes for it.
    Approval {
        item: String,
        options: Vec<(String, String)>,
    },
    /// For each question, each option's id and the value the form takes for it, and the field
    /// that holds an answer of one's own, if the form has one.
    Question {
        item: String,
        values: HashMap<String, Vec<(String, String)>>,
        custom: HashMap<String, String>,
    },
}

/// The message or thinking being streamed.
#[derive(Clone)]
struct Streamed {
    kind: Chunk,
    texts: String,
    payloads: Vec<String>,
    owner: Owner,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chunk {
    Message,
    Thought,
}

impl Chunk {
    fn name(self) -> &'static str {
        match self {
            Self::Message => "agent_message_chunk",
            Self::Thought => "agent_thought_chunk",
        }
    }
}

/// What the agent has said about a tool call, merged: a later update replaces each field it has.
#[derive(Default)]
struct ToolCall {
    title: Option<String>,
    name: Option<String>,
    kind: Option<AcpKind>,
    status: Option<ToolCallStatus>,
    content: Option<Vec<ToolCallContent>>,
    locations: Option<Vec<String>>,
    raw_input: Option<Value>,
    raw_output: Option<Value>,
}

/// The session and turn an event belongs to.
type Owner = (Option<String>, Option<String>);

/// Turns the messages of one ACP connection into agent events, for one chat.
pub struct Translator {
    harness: String,
    version: Option<String>,
    session: Option<String>,
    turn: Option<String>,
    /// Events made in each session, for each event's `seq`.
    seq: HashMap<Option<String>, u64>,
    /// Items not yet finished, in the order they started, with their last event.
    open: Vec<(String, AgentEvent)>,
    /// Each session item's body as it was last sent.
    sessions: HashMap<String, Session>,
    /// The client's requests not yet answered, by the id's key (`key`).
    sent: HashMap<String, Sent>,
    /// The agent's requests not yet answered, by the id's key (`key`).
    asked: HashMap<String, Asked_>,
    /// Every item id an event was made for, so that no new item takes one already used.
    items: HashSet<String>,
    /// The session being replayed by `session/load`, until the reply.
    loading: Option<String>,
    /// The id of the message or thinking being streamed.
    buffer: Option<String>,
    /// Every message and thinking streamed, by id, with its chunks so far.
    streamed: HashMap<String, Streamed>,
    tools: HashMap<String, ToolCall>,
    /// The last event sent for each tool call: its state, title, text and body.
    last_tool: HashMap<String, (State, String, String, Tool)>,
    /// Tool calls whose permission was refused in this turn.
    declined: HashSet<String>,
    /// The client asked to cancel the turn.
    cancelled: bool,
    config: Vec<SessionConfigOption>,
    commands: Vec<Command>,
    /// The session's title, as the agent last stated it (D-177).
    title: Option<String>,
    /// How full the context window is, as `usage_update` last reported it (D-197).
    context: Option<Context>,
    /// Items each turn made with no id of the agent's.
    counted: HashMap<Option<String>, u64>,
    /// The id of the `session/prompt` that started the turn, by its key (`key`).
    turn_request: Option<String>,
    /// The ids of the `session/prompt` requests sent during the turn that the agent has not yet
    /// answered, in order. Antigravity takes one into the running turn and answers the one before
    /// it with `end_turn` at once: that reply hands the turn to the next of these (D-213).
    later_requests: Vec<String>,
    /// Cursor's to-do list in this turn, as it last stood.
    todos: Vec<Value>,
    unreadable: u64,
    unknown: Vec<String>,
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    /// A translator for a new connection, to an agent that names itself in its reply to
    /// `initialize`.
    pub fn new() -> Self {
        Self::named("acp")
    }

    /// A translator for a new connection, with the driver's own name for the agent, which events
    /// carry until the agent names itself. Cursor never does.
    pub fn named(harness: &str) -> Self {
        Self {
            harness: harness.into(),
            version: None,
            session: None,
            turn: None,
            seq: HashMap::new(),
            open: Vec::new(),
            sessions: HashMap::new(),
            sent: HashMap::new(),
            asked: HashMap::new(),
            items: HashSet::new(),
            loading: None,
            buffer: None,
            streamed: HashMap::new(),
            tools: HashMap::new(),
            last_tool: HashMap::new(),
            declined: HashSet::new(),
            cancelled: false,
            config: Vec::new(),
            commands: Vec::new(),
            title: None,
            context: None,
            counted: HashMap::new(),
            turn_request: None,
            later_requests: Vec::new(),
            todos: Vec::new(),
            unreadable: 0,
            unknown: Vec::new(),
        }
    }

    /// What the agent sent that the driver has no rule for, in the order it came.
    pub fn unknown(&self) -> &[String] {
        &self.unknown
    }

    /// How many messages could not be read: not JSON-RPC, or not the shape ACP gives them.
    pub fn unreadable(&self) -> u64 {
        self.unreadable
    }

    /// The agent's session followed: the chat's session, once one is picked.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// OpenCode lists the title without sending a session_info_update. Only the matching
    /// SessionInfo is native to this chat. The rest of the page may name other chats.
    /// None means there is no title yet. An unchanged title gives an empty event list.
    pub(crate) fn listed_title(&mut self, line: &str) -> Option<Vec<AgentEvent>> {
        #[derive(Deserialize)]
        struct Page<'a> {
            #[serde(borrow)]
            sessions: Vec<&'a RawValue>,
        }

        let session = self.session()?;
        let reply: Envelope<'_> = serde_json::from_str(line).ok()?;
        let page: Page<'_> = serde_json::from_str(reply.result?.get()).ok()?;
        for row in page.sessions {
            let Ok(info) = serde_json::from_str::<SessionInfo>(row.get()) else {
                continue;
            };
            if info.session_id.0.as_ref() != session {
                continue;
            }
            let title = info.title?;
            // While the title model runs, OpenCode supplies a timestamp in place of its answer.
            let placeholder = "New session - 0000-00-00T00:00:00.000Z";
            if title.trim().is_empty()
                || (title.len() == placeholder.len()
                    && title.replace(|c: char| c.is_ascii_digit(), "0") == placeholder)
            {
                return None;
            }
            self.title = Some(title);
            let mut out = Vec::new();
            self.announce("session/list [session]", row.get(), &mut out);
            return Some(out);
        }
        None
    }

    /// Reads one message, which went the way `direction` says, and gives the events it makes.
    pub fn feed(&mut self, direction: Direction, message: &str) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        let Ok(m) = serde_json::from_str::<Envelope<'_>>(message) else {
            self.unreadable += 1;
            return out;
        };
        // A message with no `params` is passed on as one: read as `{}`, it would make an event
        // whose native message never arrived (D-007).
        let params = m.params.map(RawValue::get);
        if direction == Direction::In && m.method.as_deref() == Some("session/update") {
            match params {
                Some(params) => self.update(params, &mut out),
                None => self.unreadable += 1,
            }
            return out;
        }
        self.flush(&mut out); // anything else ends a message being streamed
        match (direction, m.method.as_deref()) {
            (Direction::Out, Some(method)) => self.client_request(m.id, method, params, &mut out),
            (Direction::Out, None) => self.client_answer(m.id, m.result, &mut out),
            (Direction::In, Some(method)) => self.agent_request(m.id, method, params, &mut out),
            (Direction::In, None) => self.response(&m, &mut out),
        }
        out
    }

    /// The agent process ended. Nothing it was doing will report again, so the driver closes the
    /// open items and the turn.
    pub fn harness_stopped(&mut self) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        self.flush(&mut out);
        self.close_open_items(&mut out);
        let item = format!("turn:{}", show(self.turn.as_deref()));
        if let Some(prev) = self.open_event(&item) {
            let body = prev.body().clone();
            self.emit(
                &mut out,
                &item,
                body,
                State::Cancelled,
                "Interrupted",
                "The agent stopped before the turn finished.",
                None,
            );
        }
        self.sent.clear();
        self.asked.clear();
        self.loading = None;
        self.forget_turn();
        out
    }

    /// What only a turn needs. A session that is resumed needs none of it.
    fn forget_turn(&mut self) {
        self.streamed.clear();
        self.tools.clear();
        self.last_tool.clear();
        self.counted.clear();
        self.declined.clear();
        // A request the agent made in the turn can no longer be answered.
        self.asked.clear();
        self.todos.clear();
        self.turn = None;
        self.turn_request = None;
        self.later_requests.clear();
        self.cancelled = false;
    }

    // -- streamed words and thinking

    fn flush(&mut self, out: &mut Vec<AgentEvent>) {
        let Some(item) = self.buffer.take() else {
            return;
        };
        let Some(s) = self.streamed.get(&item).cloned() else {
            return;
        };
        let (body, title) = match s.kind {
            Chunk::Message => (Body::Message(Message::default()), "Message"),
            Chunk::Thought => (Body::Reasoning(Reasoning::default()), "Thinking"),
        };
        let kind = format!("session/update [{}]", s.kind.name());
        let payload = format!("[{}]", s.payloads.join(","));
        self.emit_owned(
            out,
            s.owner,
            &item,
            body,
            State::Done,
            title,
            &s.texts,
            Some(native(&kind, &payload)),
        );
    }

    fn chunk(
        &mut self,
        kind: Chunk,
        block: &ContentBlock,
        message_id: Option<String>,
        params: &str,
        out: &mut Vec<AgentEvent>,
    ) {
        let ContentBlock::Text(text) = block else {
            let what = serde_json::to_value(block)
                .ok()
                .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            self.unknown.push(format!(
                "session/update [{}] with {what} content",
                kind.name()
            ));
            return;
        };
        let item = match message_id {
            Some(id) => id,
            None => {
                // ACP lets an agent leave the id out. Chunks with none belong to the message being
                // streamed, if it has none either; otherwise they start a new one.
                let prefix = format!("{}:{}:", show(self.turn.as_deref()), kind.name());
                match &self.buffer {
                    Some(current)
                        if current.starts_with(&prefix)
                            && self.streamed.get(current).is_some_and(|s| s.kind == kind) =>
                    {
                        current.clone()
                    }
                    _ => {
                        let n = self.counted.entry(self.turn.clone()).or_default();
                        *n += 1;
                        format!("{prefix}{n}")
                    }
                }
            }
        };
        let same = self.buffer.as_deref() == Some(item.as_str())
            && self.streamed.get(&item).is_some_and(|s| s.kind == kind);
        if !same {
            self.flush(out);
            // A message that goes on after something else came between its chunks is sent again
            // whole, as an edit of the item already sent.
            if self.streamed.get(&item).is_none_or(|s| s.kind != kind) {
                let owner = (self.session.clone(), self.turn.clone());
                self.streamed.insert(
                    item.clone(),
                    Streamed {
                        kind,
                        texts: String::new(),
                        payloads: Vec::new(),
                        owner,
                    },
                );
            }
            self.buffer = Some(item.clone());
        }
        if let Some(s) = self.streamed.get_mut(&item) {
            s.texts.push_str(&text.text);
            s.payloads.push(params.to_string());
        }
    }

    // -- what the client sends

    fn client_request(
        &mut self,
        id: Option<&RawValue>,
        method: &str,
        params: Option<&str>,
        out: &mut Vec<AgentEvent>,
    ) {
        let p: Value = params
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or(Value::Null);
        let session = p
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(id) = id {
            let owner = (self.session.clone(), self.turn.clone());
            self.sent.insert(
                key(id),
                Sent {
                    method: method.to_string(),
                    session: session.clone(),
                    owner,
                },
            );
        }
        match method {
            // ACP v1 has no message during a turn, and OpenCode refuses one. Antigravity takes it
            // and hands the turn over to it. Until the agent answers, the turn stays the first's.
            "session/prompt" if self.turn.is_some() => {
                self.later_requests.extend(id.map(key));
            }
            "session/prompt" => {
                self.turn = Some(format!("{}:{}", show(session.as_deref()), id_text(id)));
                self.turn_request = id.map(key);
                self.cancelled = false;
                let item = format!("turn:{}", show(self.turn.as_deref()));
                let body = Body::Turn(Turn {
                    started_by: StartedBy::User,
                    duration_ms: None,
                    usage: None,
                });
                self.emit(out, &item, body, State::Running, "Working", "", None);
            }
            "session/cancel" => self.cancelled = true,
            "session/load" => self.loading = session,
            _ => {}
        }
    }

    fn client_answer(
        &mut self,
        id: Option<&RawValue>,
        result: Option<&RawValue>,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(asked) = id.and_then(|id| self.asked.remove(&key(id))) else {
            return;
        };
        let item = match &asked {
            Asked_::Approval { item, .. } | Asked_::Question { item, .. } => item.clone(),
        };
        let Some(prev) = self.open_event(&item) else {
            return;
        };
        let result = result.map_or("{}", RawValue::get);
        let (title, body) = (prev.header().title.clone(), prev.body().clone());
        match (asked, body) {
            (Asked_::Approval { options, .. }, Body::Approval(approval)) => {
                let Ok(reply) = serde_json::from_str::<RequestPermissionResponse>(result) else {
                    self.unreadable += 1;
                    return;
                };
                let kind = "response to session/request_permission";
                let RequestPermissionOutcome::Selected(selected) = reply.outcome else {
                    return self.emit(
                        out,
                        &item,
                        Body::Approval(approval),
                        State::Cancelled,
                        &title,
                        "Not answered: the turn was cancelled",
                        Some(native(kind, result)),
                    );
                };
                let option = selected.option_id.0.to_string();
                let chosen = options
                    .iter()
                    .find(|(_, o)| *o == option)
                    .map(|(c, _)| c.clone());
                let choice = approval
                    .choices
                    .iter()
                    .find(|c| Some(&c.id) == chosen.as_ref())
                    .cloned();
                let effect = choice.as_ref().map_or(Effect::Deny, |c| c.effect);
                if effect == Effect::Deny
                    && let Some(subject) = &approval.subject
                {
                    self.declined.insert(subject.as_str().to_string());
                }
                let label = choice.map_or(option, |c| c.label);
                let state = if effect == Effect::Allow {
                    State::Done
                } else {
                    State::Declined
                };
                let body = Body::Approval(Approval {
                    answer: Some(ApprovalAnswer { choice: chosen }),
                    ..approval
                });
                self.emit(
                    out,
                    &item,
                    body,
                    state,
                    &title,
                    &format!("Answered: {label}"),
                    Some(native(kind, result)),
                );
            }
            (Asked_::Question { values, custom, .. }, Body::Question(question)) => {
                let Ok(reply) = serde_json::from_str::<CreateElicitationResponse>(result) else {
                    self.unreadable += 1;
                    return;
                };
                let kind = "response to elicitation/create";
                let content = match reply.action {
                    ElicitationAction::Accept(accept) => accept.content.unwrap_or_default(),
                    other => {
                        let state = if matches!(other, ElicitationAction::Decline) {
                            State::Declined
                        } else {
                            State::Cancelled
                        };
                        return self.emit(
                            out,
                            &item,
                            Body::Question(question),
                            state,
                            &title,
                            "Not answered",
                            Some(native(kind, result)),
                        );
                    }
                };
                let mut answers = Vec::new();
                for q in question.questions() {
                    // An answer of one's own comes in a field of its own.
                    let own = custom.get(&q.id).and_then(|field| content.get(field));
                    if !content.contains_key(&q.id) && own.is_none() {
                        continue;
                    }
                    let given: Vec<Value> = match content.get(&q.id) {
                        None => Vec::new(),
                        Some(ElicitationContentValue::StringArray(xs)) => {
                            xs.iter().cloned().map(Value::String).collect()
                        }
                        Some(other) => vec![serde_json::to_value(other).unwrap_or(Value::Null)],
                    };
                    let labels = values.get(&q.id).cloned().unwrap_or_default();
                    let mut options = Vec::new();
                    let mut typed = Vec::new();
                    for x in given {
                        match x.as_str().and_then(|s| labels.iter().find(|(_, v)| v == s)) {
                            Some((id, _)) => options.push(id.clone()),
                            None => {
                                typed.push(x.as_str().map_or_else(|| x.to_string(), str::to_string))
                            }
                        }
                    }
                    if let Some(ElicitationContentValue::String(own)) = own
                        && !own.is_empty()
                    {
                        typed.push(own.clone());
                    }
                    answers.push(Answered {
                        question: q.id.clone(),
                        options,
                        text: (!typed.is_empty()).then(|| typed.join("\n")),
                    });
                }
                let Ok(question) = question.answered(answers) else {
                    return;
                };
                self.emit(
                    out,
                    &item,
                    Body::Question(question),
                    State::Done,
                    &title,
                    "Answered",
                    Some(native(kind, result)),
                );
            }
            _ => {}
        }
    }

    // -- what the agent sends

    fn update(&mut self, params: &str, out: &mut Vec<AgentEvent>) {
        let Ok(note) = serde_json::from_str::<SessionNotification>(params) else {
            // An update the official types do not know, or one they cannot read.
            let kind = serde_json::from_str::<Value>(params).ok().and_then(|v| {
                v.pointer("/update/sessionUpdate")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            match kind {
                Some(kind) => {
                    self.flush(out);
                    self.unknown.push(format!("session/update [{kind}]"));
                }
                None => self.unreadable += 1,
            }
            return;
        };
        let replaying = self.loading.is_some();
        match note.update {
            SessionUpdate::AgentMessageChunk(c) => {
                if !replaying {
                    self.chunk(
                        Chunk::Message,
                        &c.content,
                        c.message_id.map(|m| m.0.to_string()),
                        params,
                        out,
                    );
                }
            }
            SessionUpdate::AgentThoughtChunk(c) => {
                if !replaying {
                    self.chunk(
                        Chunk::Thought,
                        &c.content,
                        c.message_id.map(|m| m.0.to_string()),
                        params,
                        out,
                    );
                }
            }
            SessionUpdate::UserMessageChunk(_) => self.flush(out), // an echo, or a replay
            SessionUpdate::ToolCall(call) => {
                self.flush(out);
                if !replaying {
                    let id = call.tool_call_id.0.to_string();
                    let t = self.tools.entry(id.clone()).or_default();
                    t.title = Some(call.title);
                    t.name = call.name.or(t.name.take());
                    t.kind = Some(call.kind);
                    t.status = Some(call.status);
                    t.content = Some(call.content);
                    t.locations = Some(
                        call.locations
                            .into_iter()
                            .map(|l| l.path.to_string_lossy().into_owned())
                            .collect(),
                    );
                    if call.raw_input.is_some() {
                        t.raw_input = call.raw_input;
                    }
                    if call.raw_output.is_some() {
                        t.raw_output = call.raw_output;
                    }
                    let session = note.session_id.0.to_string();
                    self.tool(&session, &id, "session/update [tool_call]", params, out);
                }
            }
            SessionUpdate::ToolCallUpdate(update) => {
                self.flush(out);
                if !replaying {
                    let id = update.tool_call_id.0.to_string();
                    let f = update.fields;
                    let t = self.tools.entry(id.clone()).or_default();
                    if f.title.is_some() {
                        t.title = f.title;
                    }
                    if f.name.is_some() {
                        t.name = f.name;
                    }
                    if f.kind.is_some() {
                        t.kind = f.kind;
                    }
                    if f.status.is_some() {
                        t.status = f.status;
                    }
                    if f.content.is_some() {
                        t.content = f.content;
                    }
                    if let Some(locations) = f.locations {
                        t.locations = Some(
                            locations
                                .into_iter()
                                .map(|l| l.path.to_string_lossy().into_owned())
                                .collect(),
                        );
                    }
                    if f.raw_input.is_some() {
                        t.raw_input = f.raw_input;
                    }
                    if f.raw_output.is_some() {
                        t.raw_output = f.raw_output;
                    }
                    let session = note.session_id.0.to_string();
                    self.tool(
                        &session,
                        &id,
                        "session/update [tool_call_update]",
                        params,
                        out,
                    );
                }
            }
            SessionUpdate::Plan(plan) => {
                self.flush(out);
                if !replaying {
                    let entries = plan
                        .entries
                        .into_iter()
                        .map(|e| PlanEntry {
                            text: e.content,
                            state: match e.status {
                                PlanEntryStatus::InProgress => PlanEntryState::Running,
                                PlanEntryStatus::Completed => PlanEntryState::Done,
                                _ => PlanEntryState::Pending,
                            },
                        })
                        .collect();
                    self.plan(entries, "session/update [plan]", params, out);
                }
            }
            SessionUpdate::AvailableCommandsUpdate(update) => {
                self.flush(out);
                self.commands = update
                    .available_commands
                    .into_iter()
                    .map(|c| Command {
                        hint: serde_json::to_value(&c.input)
                            .ok()
                            .and_then(|v| v.get("hint").and_then(Value::as_str).map(str::to_string))
                            .unwrap_or_default(),
                        name: c.name,
                        description: Some(c.description),
                    })
                    .collect();
                self.announce("session/update [available_commands_update]", params, out);
            }
            SessionUpdate::ConfigOptionUpdate(update) => {
                self.flush(out);
                self.config = update.config_options;
                self.announce("session/update [config_option_update]", params, out);
            }
            // The session's title, or null to clear it (D-177). Goose also sends one with no title.
            SessionUpdate::SessionInfoUpdate(info) => {
                self.flush(out);
                let title = match info.title {
                    MaybeUndefined::Undefined => return,
                    MaybeUndefined::Null => None,
                    MaybeUndefined::Value(title) => Some(title),
                };
                if self.session.as_deref() == Some(note.session_id.0.as_ref()) {
                    self.title = title;
                    self.announce("session/update [session_info_update]", params, out);
                }
            }
            // How full the context window is (D-197).
            SessionUpdate::UsageUpdate(usage) => {
                self.flush(out);
                if self.session.as_deref() == Some(note.session_id.0.as_ref()) && usage.size > 0 {
                    self.context = Some(Context {
                        used: usage.used,
                        size: usage.size,
                    });
                    self.announce("session/update [usage_update]", params, out);
                }
            }
            other => {
                self.flush(out);
                let kind = serde_json::to_value(&other)
                    .ok()
                    .and_then(|v| {
                        v.get("sessionUpdate")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                self.unknown.push(format!("session/update [{kind}]"));
            }
        }
    }

    fn tool(
        &mut self,
        session: &str,
        id: &str,
        kind_name: &str,
        params: &str,
        out: &mut Vec<AgentEvent>,
    ) {
        let Some(t) = self.tools.get(id) else {
            return;
        };
        // A tool call's id is the agent's own for one session; the item is named after both.
        let item = format!("{session}:{id}");
        if (self.harness == "opencode" && t.name.as_deref() == Some("question"))
            || (self.harness == "antigravity-acp-server"
                && t.name.as_deref() == Some("ask_question"))
            || (self.harness == "openrig"
                && id.contains('#')
                && t.status != Some(ToolCallStatus::Failed))
        {
            // OpenCode's `question` and Antigravity's `ask_question` ask through a form, which
            // becomes the one question item (rule 4 of the event model). So does a question of an
            // OpenRig team, whose tool call is `<task>#<question>`; it is shown only when it fails,
            // to say that the answer was not recorded.
            return;
        }
        if self.harness == "cursor"
            && t.raw_input
                .as_ref()
                .and_then(|r| r.get("_toolName"))
                .and_then(Value::as_str)
                == Some("updateTodos")
        {
            // Cursor's to-do tool: its list comes in `cursor/update_todos`, which becomes the plan.
            return;
        }
        let acp_kind = t.kind.unwrap_or(AcpKind::Other);
        let acp_name = serde_json::to_value(acp_kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "other".into());
        let kind = match acp_kind {
            AcpKind::Execute => ToolKind::Command,
            AcpKind::Edit | AcpKind::Delete | AcpKind::Move => ToolKind::Edit,
            AcpKind::Read => ToolKind::Read,
            AcpKind::Search => ToolKind::Search,
            AcpKind::Fetch => ToolKind::Fetch,
            _ => ToolKind::Other,
        };
        let mut state = match t.status.unwrap_or(ToolCallStatus::Pending) {
            ToolCallStatus::Completed => State::Done,
            ToolCallStatus::Failed => State::Failed,
            _ => State::Running,
        };
        if state == State::Failed && self.declined.contains(&item) {
            state = State::Declined;
        } else if state == State::Failed && self.cancelled {
            state = State::Cancelled;
        }
        let raw = t.raw_input.as_ref().and_then(Value::as_object);
        let raw_str = |key: &str| {
            raw.and_then(|r| r.get(key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let content = t.content.as_deref().unwrap_or_default();
        let texts = texts(content);
        let output = (!texts.is_empty()).then(|| texts.join("\n"));
        let path = t
            .locations
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|p| !p.is_empty())
            .cloned();
        let title_text = t.title.clone().unwrap_or_default();
        let mut body = Tool {
            kind,
            name: t.name.clone().filter(|n| !n.is_empty()).unwrap_or(acp_name),
            command: None,
            cwd: None,
            exit_code: None,
            duration_ms: None,
            output,
            changes: Vec::new(),
            query: None,
            path: None,
            input: None,
            error: None,
        };
        let text = match kind {
            ToolKind::Command => {
                // ACP gives a command no field of its own. OpenCode puts it in `rawInput.command`,
                // Antigravity in `rawInput.CommandLine`; until one is there, the title stands in.
                body.command = raw_str("command").or_else(|| raw_str("CommandLine"));
                body.cwd = raw
                    .and_then(|r| r.get("cwd"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                // Nor an exit code. OpenCode puts one in `rawOutput.metadata.exit`, Cursor in
                // `rawOutput.exitCode`, Goose in `rawOutput.exit_code`.
                let ro = t.raw_output.as_ref();
                body.exit_code = [
                    ro.and_then(|o| o.get("metadata"))
                        .and_then(|m| m.get("exit")),
                    ro.and_then(|o| o.get("exitCode")),
                    ro.and_then(|o| o.get("exit_code")),
                ]
                .into_iter()
                .flatten()
                .find_map(Value::as_i64);
                if state == State::Done && body.exit_code.is_some_and(|c| c != 0) {
                    state = State::Failed;
                }
                if body.output.is_none() {
                    // Cursor sends a command's output only there.
                    let streams: Vec<&str> = ["stdout", "stderr"]
                        .into_iter()
                        .filter_map(|k| ro.and_then(|o| o.get(k)).and_then(Value::as_str))
                        .filter(|s| !s.is_empty())
                        .collect();
                    body.output = (!streams.is_empty()).then(|| streams.join("\n"));
                }
                body.command.clone().unwrap_or(title_text)
            }
            ToolKind::Edit => {
                body.changes = content
                    .iter()
                    .filter_map(|c| match c {
                        ToolCallContent::Diff(d) => Some(Change {
                            path: d.path.to_string_lossy().into_owned(),
                            change: Some(if d.old_text.is_none() {
                                ChangeKind::Add
                            } else {
                                ChangeKind::Update
                            }),
                            diff: changed_lines(d.old_text.as_deref(), &d.new_text),
                        }),
                        _ => None,
                    })
                    .collect();
                body.path = path.clone();
                let paths = body
                    .changes
                    .iter()
                    .map(|c| c.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                if !paths.is_empty() {
                    paths
                } else {
                    path.unwrap_or(title_text)
                }
            }
            ToolKind::Read => {
                body.path = path.clone();
                path.unwrap_or(title_text)
            }
            ToolKind::Search => {
                body.query = raw_str("pattern").or_else(|| raw_str("query"));
                body.query.clone().unwrap_or(title_text)
            }
            _ => {
                body.input = t.raw_input.clone();
                title_text
            }
        };
        let title = tool_title(kind, state);
        let now = (state, title.clone(), text.clone(), body.clone());
        if self.last_tool.get(id) == Some(&now) {
            return;
        }
        self.last_tool.insert(id.to_string(), now);
        self.emit(
            out,
            &item,
            Body::Tool(body),
            state,
            &title,
            &text,
            Some(native(kind_name, params)),
        );
    }

    fn agent_request(
        &mut self,
        id: Option<&RawValue>,
        method: &str,
        params: Option<&str>,
        out: &mut Vec<AgentEvent>,
    ) {
        const READ: [&str; 3] = [
            "session/request_permission",
            "elicitation/create",
            "cursor/update_todos",
        ];
        let Some(params) = params else {
            // Each request the driver reads holds its `params`; one without says nothing, and
            // changes nothing it has seen, such as the plan a to-do list replaces.
            if READ.contains(&method) {
                self.unreadable += 1;
            } else {
                self.unknown.push(format!("{method} (request)"));
            }
            return;
        };
        let key = id.map(key).unwrap_or_default();
        match method {
            "session/request_permission" => {
                let Ok(p) = serde_json::from_str::<RequestPermissionRequest>(params) else {
                    self.unreadable += 1;
                    return;
                };
                // The tool item, named after the session and the tool call.
                let subject = format!("{}:{}", p.session_id.0, p.tool_call.tool_call_id.0);
                let mut choices = Vec::new();
                let mut options = Vec::new();
                for (n, o) in p.options.iter().enumerate() {
                    let kind = serde_json::to_value(o.kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let effect = if kind.starts_with("allow") {
                        Effect::Allow
                    } else {
                        Effect::Deny
                    };
                    choices.push(Choice {
                        id: format!("c{n}"),
                        label: o.name.clone(),
                        effect,
                    });
                    options.push((format!("c{n}"), o.option_id.0.to_string()));
                }
                // An approval is named after its tool call; one asked again is named by `fresh`.
                let item = self.fresh("approval", &subject, &key);
                let f = &p.tool_call.fields;
                let command = f
                    .raw_input
                    .as_ref()
                    .and_then(|r| r.get("command").or_else(|| r.get("CommandLine")))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let text = command
                    .or_else(|| f.title.clone().filter(|t| !t.is_empty()))
                    .unwrap_or_default();
                let what = match f.kind {
                    Some(AcpKind::Execute) => "command",
                    Some(AcpKind::Edit | AcpKind::Delete | AcpKind::Move) => "edit",
                    _ => "action",
                };
                self.asked.insert(
                    key,
                    Asked_::Approval {
                        item: item.clone(),
                        options,
                    },
                );
                let body = Body::Approval(Approval {
                    subject: Some(subject.into()),
                    choices,
                    answer: None,
                });
                self.emit(
                    out,
                    &item,
                    body,
                    State::Waiting,
                    &format!("Allow this {what}?"),
                    &text,
                    Some(native(&format!("{method} (request)"), params)),
                );
            }
            "elicitation/create" => {
                let Ok(p) = serde_json::from_str::<CreateElicitationRequest>(params) else {
                    self.unreadable += 1;
                    return;
                };
                let ElicitationMode::Form(form) = &p.mode else {
                    self.unknown.push(format!("{method} (request)"));
                    return;
                };
                let subject = match &form.scope {
                    // The tool item, named after the session and the tool call.
                    ElicitationScope::Session(scope) => scope
                        .tool_call_id
                        .as_ref()
                        .map(|t| format!("{}:{}", scope.session_id.0, t.0)),
                    _ => None,
                };
                // The fields come in the order of their names: the official types keep them in a
                // sorted map.
                let schema = serde_json::to_value(&form.requested_schema).unwrap_or(Value::Null);
                let props = schema.get("properties").and_then(Value::as_object);
                // OpenCode adds `<name>_custom`, and Antigravity adds `<name>_other`, beside a
                // question with choices: a free-text answer to that question, not a second one.
                let is_antigravity = self.harness == "antigravity-acp-server";
                let custom: HashMap<String, String> = props
                    .into_iter()
                    .flat_map(|p| p.keys())
                    .filter_map(|n| {
                        let base = n.strip_suffix("_custom").or_else(|| {
                            is_antigravity.then(|| n.strip_suffix("_other")).flatten()
                        })?;
                        props?
                            .contains_key(base)
                            .then(|| (base.to_string(), n.clone()))
                    })
                    .collect();
                let mut questions = Vec::new();
                let mut values = HashMap::new();
                for (name, f) in props.into_iter().flatten() {
                    if custom.values().any(|c| c == name) {
                        continue;
                    }
                    let many = f.get("type").and_then(Value::as_str) == Some("array");
                    let src = if many {
                        f.get("items").cloned().unwrap_or(Value::Null)
                    } else {
                        f.clone()
                    };
                    let listed = |key: &str| {
                        src.get(key)
                            .and_then(Value::as_array)
                            .filter(|a| !a.is_empty())
                            .cloned()
                    };
                    let offered: Vec<(String, Option<String>, Option<String>)> =
                        match listed("oneOf").or_else(|| listed("anyOf")) {
                            Some(list) => list
                                .iter()
                                .map(|o| {
                                    let value = o
                                        .get("const")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string();
                                    let title = o
                                        .get("title")
                                        .and_then(Value::as_str)
                                        .filter(|t| !t.is_empty())
                                        .map(str::to_string);
                                    let description = o
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    (value, title, description)
                                })
                                .collect(),
                            None => src
                                .get("enum")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(|v| (v.to_string(), Some(v.to_string()), None))
                                .collect(),
                        };
                    let title = f.get("title").and_then(Value::as_str).map(str::to_string);
                    let text = f
                        .get("description")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .or_else(|| title.clone().filter(|t| !t.is_empty()))
                        .unwrap_or_else(|| name.clone());
                    values.insert(
                        name.clone(),
                        offered
                            .iter()
                            .enumerate()
                            .map(|(k, (v, _, _))| (format!("o{k}"), v.clone()))
                            .collect::<Vec<_>>(),
                    );
                    questions.push(Asked {
                        id: name.clone(),
                        header: title,
                        text,
                        allow_text: offered.is_empty() || custom.contains_key(name),
                        options: offered
                            .into_iter()
                            .enumerate()
                            .map(|(k, (value, label, description))| Offered {
                                id: format!("o{k}"),
                                label: label.unwrap_or(value),
                                description,
                            })
                            .collect(),
                        multiple: many,
                        secret: false,
                    });
                }
                // A question is named after its tool call, or else its turn and request; one asked
                // again is named by `fresh`.
                let named = match &subject {
                    Some(s) => s.clone(),
                    None => format!("{}:{}", show(self.turn.as_deref()), id_text(id)),
                };
                let item = self.fresh("question", &named, &key);
                // OpenRig names who asks in the message only, and why in the tool call only.
                if self.harness == "openrig"
                    && let ElicitationScope::Session(scope) = &form.scope
                    && let Some(q) = questions.first_mut()
                {
                    let why = scope
                        .tool_call_id
                        .as_ref()
                        .and_then(|t| self.tools.get(t.0.as_ref()))
                        .and_then(|t| t.content.as_deref())
                        .map(texts)
                        .unwrap_or_default();
                    q.text = [vec![p.message.as_str()], why].concat().join("\n\n");
                }
                let text = questions
                    .first()
                    .map_or_else(|| p.message.clone(), |q| q.text.clone());
                let Ok(question) =
                    Question::new(AnswerVia::Request, subject.map(Into::into), questions)
                else {
                    self.unreadable += 1;
                    return;
                };
                self.asked.insert(
                    key,
                    Asked_::Question {
                        item: item.clone(),
                        values,
                        custom,
                    },
                );
                self.emit(
                    out,
                    &item,
                    Body::Question(question),
                    State::Waiting,
                    "Question",
                    &text,
                    Some(native(&format!("{method} (request)"), params)),
                );
            }
            "cursor/update_todos" => self.update_todos(method, params, out),
            _ => self.unknown.push(format!("{method} (request)")),
        }
    }

    /// Cursor's to-do list, which it sends instead of ACP's plan. `merge` updates the entries it
    /// names by id and adds new ones; otherwise the list replaces the last. The official types do
    /// not know the method, so it is read as JSON.
    fn update_todos(&mut self, method: &str, params: &str, out: &mut Vec<AgentEvent>) {
        let Ok(p) = serde_json::from_str::<Value>(params) else {
            self.unreadable += 1;
            return;
        };
        let given: Vec<Value> = p
            .get("todos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|t| t.is_object())
            .cloned()
            .collect();
        if p.get("merge").and_then(Value::as_bool).unwrap_or(false) {
            let mut fresh = given;
            let mut merged = Vec::new();
            for old in std::mem::take(&mut self.todos) {
                match fresh.iter().position(|t| t.get("id") == old.get("id")) {
                    Some(at) => merged.push(fresh.remove(at)),
                    None => merged.push(old),
                }
            }
            merged.extend(fresh);
            self.todos = merged;
        } else {
            self.todos = given;
        }
        let entries: Vec<PlanEntry> = self
            .todos
            .iter()
            .map(|t| PlanEntry {
                text: t
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                state: match t.get("status").and_then(Value::as_str) {
                    Some("in_progress") => PlanEntryState::Running,
                    Some("completed") => PlanEntryState::Done,
                    _ => PlanEntryState::Pending,
                },
            })
            .collect();
        self.plan(entries, &format!("{method} (request)"), params, out);
    }

    /// The turn's plan item, from ACP's plan or Cursor's to-do list.
    fn plan(
        &mut self,
        entries: Vec<PlanEntry>,
        kind: &str,
        params: &str,
        out: &mut Vec<AgentEvent>,
    ) {
        let done = !entries.is_empty() && entries.iter().all(|e| e.state == PlanEntryState::Done);
        let text = entries
            .iter()
            .map(|e| {
                let mark = if e.state == PlanEntryState::Done {
                    'x'
                } else {
                    ' '
                };
                format!("[{mark}] {}", e.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let item = format!("plan:{}", show(self.turn.as_deref()));
        let state = if done { State::Done } else { State::Running };
        let body = Body::Plan(Plan {
            text: None,
            entries,
        });
        self.emit(
            out,
            &item,
            body,
            state,
            "Plan",
            &text,
            Some(native(kind, params)),
        );
    }

    fn response(&mut self, m: &Envelope<'_>, out: &mut Vec<AgentEvent>) {
        let id = m.id.map(key).unwrap_or_default();
        let sent = self.sent.remove(&id);
        let method = sent.as_ref().map(|s| s.method.clone());
        let shown = show(method.as_deref());
        if let Some(error) = m.error {
            let reply: ErrorReply = serde_json::from_str(error.get()).unwrap_or(ErrorReply {
                code: None,
                message: None,
            });
            if method.as_deref() == Some("session/load") {
                self.loading = None;
            }
            let owner = sent.map_or((None, None), |s| s.owner);
            let item = format!("error:{}:{}", show(owner.0.as_deref()), id_text(m.id));
            let message = reply.message.unwrap_or_default();
            let kind = format!("error response to {shown}");
            let mut body = Body::Error(Error {
                request: method.clone(),
                code: reply.code,
                will_retry: None,
            });
            let (mut state, mut title, mut text) = (
                State::Failed,
                "The agent refused a request",
                message.as_str(),
            );
            if self.harness == "openrig"
                && method.as_deref() == Some("session/load")
                && reply.code == Some(-32602)
            {
                // OpenRig has no task of this session: it never had one, or OpenRig erased them.
                // The driver starts a new session, and the chat is told (D-174, D-216).
                body = Body::Notice(Notice {
                    kind: NoticeKind::Warning,
                    duration_ms: None,
                    reason: None,
                    liveness: None,
                });
                state = State::Done;
                title = "OpenRig has no tasks from this conversation";
                text = "A new one starts with this message.";
            }
            self.emit_owned(
                out,
                owner,
                &item,
                body,
                state,
                title,
                text,
                Some(native(&kind, error.get())),
            );
            self.later_requests.retain(|r| *r != id);
            if method.as_deref() == Some("session/prompt") && self.turn_request == Some(id) {
                let native = native(&kind, error.get());
                self.end_turn(State::Failed, &message, None, Some(native), out);
            }
            return;
        }
        // A reply holds a result or an error. Read from nothing, one with neither would make an
        // event whose native message never arrived (D-007), so it is unreadable. A turn it was
        // to end still ends, as failed, as one that stopped for a reason nobody can read; and as
        // an event the driver makes up, it carries no native message.
        let Some(result) = m.result.map(RawValue::get) else {
            self.unreadable += 1;
            match method.as_deref() {
                Some("session/load") => self.loading = None,
                Some("session/prompt") if self.turn_request.as_deref() == Some(id.as_str()) => {
                    self.end_turn(State::Failed, "The turn stopped", None, None, out);
                }
                _ => {}
            }
            return;
        };
        let kind = format!("response to {shown}");
        match method.as_deref() {
            Some("initialize") => match serde_json::from_str::<InitializeResponse>(result) {
                Ok(r) => {
                    if let Some(info) = r.agent_info {
                        self.version = Some(info.version);
                        if !info.name.is_empty() {
                            self.harness = info.name.to_lowercase().replace(' ', "-");
                        }
                    }
                }
                Err(_) => self.unreadable += 1,
            },
            Some("session/new") => match serde_json::from_str::<NewSessionResponse>(result) {
                Ok(r) => {
                    self.use_session(r.session_id.0.to_string(), out);
                    if let Some(config) = r.config_options {
                        self.config = config;
                    }
                    self.announce(&kind, result, out);
                }
                Err(_) => self.unreadable += 1,
            },
            Some("session/load") => {
                self.loading = None;
                match serde_json::from_str::<LoadSessionResponse>(result) {
                    Ok(r) => self.resumed(
                        sent.and_then(|s| s.session),
                        r.config_options,
                        &kind,
                        result,
                        out,
                    ),
                    Err(_) => self.unreadable += 1,
                }
            }
            Some("session/resume") => match serde_json::from_str::<ResumeSessionResponse>(result) {
                Ok(r) => self.resumed(
                    sent.and_then(|s| s.session),
                    r.config_options,
                    &kind,
                    result,
                    out,
                ),
                Err(_) => self.unreadable += 1,
            },
            Some("session/set_config_option") => {
                match serde_json::from_str::<SetSessionConfigOptionResponse>(result) {
                    Ok(r) => {
                        if !r.config_options.is_empty() {
                            self.config = r.config_options;
                        }
                        // The session item goes again even if nothing changed: it shows the
                        // setting as it stands, and settles the request.
                        if let Some(sid) = &self.session {
                            self.sessions.remove(&format!("session:{sid}"));
                        }
                        self.announce(&kind, result, out);
                    }
                    Err(_) => self.unreadable += 1,
                }
            }
            // The reply to a prompt sent during a turn ends nothing.
            Some("session/prompt") if self.turn_request.as_deref() != Some(id.as_str()) => {
                self.later_requests.retain(|r| *r != id);
            }
            // The agent took a prompt sent during the turn and answers the one before it: the turn
            // goes on, as the next prompt's, with its tool calls open.
            Some("session/prompt")
                if !self.later_requests.is_empty()
                    && serde_json::from_str::<PromptResponse>(result)
                        .is_ok_and(|r| r.stop_reason == StopReason::EndTurn) =>
            {
                self.turn_request = Some(self.later_requests.remove(0));
            }
            Some("session/prompt") => match serde_json::from_str::<PromptResponse>(result) {
                Ok(r) => {
                    let state = match r.stop_reason {
                        StopReason::EndTurn => State::Done,
                        StopReason::Cancelled => State::Cancelled,
                        _ => State::Failed,
                    };
                    let stop = serde_json::to_value(r.stop_reason)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let text = if matches!(state, State::Done | State::Cancelled) {
                        String::new()
                    } else {
                        format!("The turn stopped: {stop}")
                    };
                    let usage = r.usage.map(|u| Usage {
                        input_tokens: Some(u.input_tokens),
                        output_tokens: Some(u.output_tokens),
                    });
                    self.end_turn(state, &text, usage, Some(native(&kind, result)), out);
                }
                Err(_) => {
                    // A reply the types cannot read, such as a stop reason they do not know, still
                    // ends the turn: as failed, which is what an unknown stop reason means.
                    self.unreadable += 1;
                    let v: Value = serde_json::from_str(result).unwrap_or(Value::Null);
                    let stop = v
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let usage = v.get("usage").filter(|u| u.is_object()).map(|u| Usage {
                        input_tokens: u.get("inputTokens").and_then(Value::as_u64),
                        output_tokens: u.get("outputTokens").and_then(Value::as_u64),
                    });
                    let text = format!("The turn stopped: {stop}");
                    let native = native(&kind, result);
                    self.end_turn(State::Failed, &text, usage, Some(native), out);
                }
            },
            _ => {}
        }
    }

    fn resumed(
        &mut self,
        session: Option<String>,
        config: Option<Vec<SessionConfigOption>>,
        kind: &str,
        result: &str,
        out: &mut Vec<AgentEvent>,
    ) {
        if let Some(session) = session {
            self.use_session(session, out);
        }
        if let Some(config) = config {
            self.config = config;
        }
        self.announce(kind, result, out);
    }

    fn end_turn(
        &mut self,
        state: State,
        text: &str,
        usage: Option<Usage>,
        native: Option<Native>,
        out: &mut Vec<AgentEvent>,
    ) {
        self.close_open_items(out);
        let title = match state {
            State::Done => "Finished",
            State::Cancelled => "Interrupted",
            _ => "Failed",
        };
        let item = format!("turn:{}", show(self.turn.as_deref()));
        let body = Body::Turn(Turn {
            started_by: StartedBy::User,
            duration_ms: None,
            usage,
        });
        self.emit(out, &item, body, state, title, text, native);
        self.forget_turn();
    }

    // -- the session

    /// A chat's session is replaced, or resumed. ACP says nothing when a session is over, so the
    /// driver ends the earlier session's item.
    fn use_session(&mut self, sid: String, out: &mut Vec<AgentEvent>) {
        if let Some(old) = self.session.clone()
            && old != sid
        {
            self.end_session(&old, out);
            self.sessions.remove(&format!("session:{sid}"));
            self.sessions.remove(&format!("session:{old}"));
            self.config.clear();
            self.commands.clear();
            self.title = None;
            self.context = None;
        }
        self.session = Some(sid);
    }

    fn end_session(&mut self, sid: &str, out: &mut Vec<AgentEvent>) {
        let item = format!("session:{sid}");
        let Some(prev) = self.open_event(&item) else {
            return;
        };
        let turn = self.turn.take();
        let (body, text) = (prev.body().clone(), prev.header().text.clone());
        self.emit(out, &item, body, State::Done, "Session ended", &text, None);
        self.turn = turn;
    }

    /// The session item: the agent's version, its configuration options and its commands. Sent
    /// only when it differs from the last one sent.
    fn announce(&mut self, kind: &str, payload: &str, out: &mut Vec<AgentEvent>) {
        let Some(sid) = self.session.clone() else {
            return;
        };
        let settings: Vec<Setting> = self
            .config
            .iter()
            .map(|o| {
                let (value, options, option_labels) = match &o.kind {
                    SessionConfigKind::Select(select) => {
                        let mut flat = Vec::new();
                        let mut labels = std::collections::BTreeMap::new();
                        let mut push_opt = |val: String, name: &str| {
                            if !name.is_empty() && name != val {
                                labels.insert(val.clone(), name.to_string());
                            }
                            flat.push(val);
                        };
                        match &select.options {
                            SessionConfigSelectOptions::Ungrouped(options) => {
                                for x in options {
                                    push_opt(x.value.0.to_string(), &x.name);
                                }
                            }
                            SessionConfigSelectOptions::Grouped(groups) => {
                                for g in groups {
                                    for x in &g.options {
                                        push_opt(x.value.0.to_string(), &x.name);
                                    }
                                }
                            }
                            _ => {}
                        }
                        (
                            Some(select.current_value.0.to_string()),
                            (!flat.is_empty()).then_some(flat),
                            labels,
                        )
                    }
                    _ => (None, None, std::collections::BTreeMap::new()),
                };
                Setting {
                    id: o.id.0.to_string(),
                    label: o.name.clone(),
                    value,
                    options,
                    option_labels,
                    approve: matches!(o.category, Some(SessionConfigOptionCategory::Mode)),
                    owner_only: false,
                }
            })
            .collect();
        let body = Session {
            harness_version: self.version.clone().unwrap_or_default(),
            settings,
            actions: Vec::new(),
            commands: self.commands.clone(),
            title: self.title.clone(),
            context: self.context,
            ..Session::default()
        };
        let item = format!("session:{sid}");
        if self.sessions.get(&item) == Some(&body) {
            return;
        }
        self.sessions.insert(item.clone(), body.clone());
        let text = body
            .settings
            .iter()
            .filter_map(|s| s.display_value().map(|v| format!("{}: {v}", s.label)))
            .collect::<Vec<_>>()
            .join(", ");
        let turn = self.turn.take();
        self.emit(
            out,
            &item,
            Body::Session(body),
            State::Running,
            "Session",
            &text,
            Some(native(kind, payload)),
        );
        self.turn = turn;
    }

    // -- events

    /// An item still open, by id.
    fn open_event(&self, item: &str) -> Option<AgentEvent> {
        self.open
            .iter()
            .find(|(open, _)| open == item)
            .map(|(_, e)| e.clone())
    }

    /// The turn ended: anything still running will never report again, so close it.
    fn close_open_items(&mut self, out: &mut Vec<AgentEvent>) {
        let open: Vec<(String, AgentEvent)> = self.open.clone();
        for (item, prev) in open {
            if matches!(
                prev.body(),
                Body::Turn(_) | Body::Task(_) | Body::Session(_)
            ) {
                continue;
            }
            let header = prev.header();
            let (title, text) = (header.title.clone(), header.text.clone());
            let owner = (
                header.session.as_ref().map(|s| s.as_str().to_string()),
                header.turn.as_ref().map(|t| t.as_str().to_string()),
            );
            let body = prev.body().clone();
            self.emit_owned(
                out,
                owner,
                &item,
                body,
                State::Cancelled,
                &title,
                &text,
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        out: &mut Vec<AgentEvent>,
        item: &str,
        body: Body,
        state: State,
        title: &str,
        text: &str,
        native: Option<Native>,
    ) {
        let owner = (self.session.clone(), self.turn.clone());
        self.emit_owned(out, owner, item, body, state, title, text, native);
    }

    /// An event for an item that belongs to `owner`, a session and a turn, which need not be the
    /// current ones.
    #[allow(clippy::too_many_arguments)]
    fn emit_owned(
        &mut self,
        out: &mut Vec<AgentEvent>,
        (session, turn): Owner,
        item: &str,
        body: Body,
        state: State,
        title: &str,
        text: &str,
        native: Option<Native>,
    ) {
        let seq = self.seq.entry(session.clone()).or_default();
        *seq += 1;
        let header = Header {
            harness: self.harness.clone(),
            session: session.map(Into::into),
            turn: turn.map(Into::into),
            subagent: None,
            item: item.into(),
            seq: *seq,
            state,
            title: title.into(),
            text: text.into(),
        };
        let Ok(event) = AgentEvent::new(header, body, native) else {
            return;
        };
        self.items.insert(item.to_string());
        let waiting = matches!(state, State::Running | State::Waiting);
        match self.open.iter().position(|(open, _)| open == item) {
            Some(at) if waiting => self.open[at].1 = event.clone(),
            Some(at) => {
                self.open.remove(at);
            }
            None if waiting => self.open.push((item.to_string(), event.clone())),
            None => {}
        }
        out.push(event);
    }
}

// -- what the driver sends

/// What the transport needs from a translator to send the core's requests, and to answer the
/// agent's requests nobody is asked about.
impl Translator {
    /// The turn running, if one is.
    pub fn turn(&self) -> Option<&str> {
        self.turn.as_deref()
    }

    /// The item id for a request of the agent's of `kind`, an approval or a question, named after
    /// `named`, its tool call. The agent may ask again for the same call, while the first waits or
    /// after: each request is an item of its own, so each takes its own answer. The first is
    /// `{kind}:{named}`. A later one is named after the request's key alone, `{kind}+{key}`, with
    /// any `%` and `:` in the key written `%25` and `%3A`: it holds no `:`, so it is no first, and
    /// no tool call's item, always `{session}:{tool call}`, whatever the agent names its sessions
    /// and tool calls. No name already used is taken again.
    fn fresh(&self, kind: &str, named: &str, key: &str) -> String {
        let first = format!("{kind}:{named}");
        if !self.items.contains(&first) {
            return first;
        }
        let key = key.replace('%', "%25").replace(':', "%3A");
        (0..)
            .map(|n| match n {
                0 => format!("{kind}+{key}"),
                n => format!("{kind}+{key}+{n}"),
            })
            .find(|name| !self.items.contains(name))
            .unwrap_or_default()
    }

    /// The id of the `session/prompt` that started the turn running, by its key (`key`).
    pub fn turn_request(&self) -> Option<&str> {
        self.turn_request.as_deref()
    }

    /// The reply to the agent's request that the answer's item is waiting on, as a JSON-RPC
    /// message. Refused if no request of this agent's is waiting on that item, or if the answer
    /// is not one the request takes.
    pub fn reply(&self, answer: &Answer) -> Result<String, Refusal> {
        let (id, asked) = self
            .asked
            .iter()
            .find(|(_, a)| match a {
                Asked_::Approval { item, .. } | Asked_::Question { item, .. } => {
                    item == answer.item.as_str()
                }
            })
            .ok_or_else(|| Refusal::new(Reason::UnknownItem))?;
        let result = match (asked, &answer.given) {
            (Asked_::Approval { options, .. }, Given::Choice(choice)) => {
                let option = options
                    .iter()
                    .find(|(c, _)| c == choice)
                    .map(|(_, o)| o.clone())
                    .ok_or_else(|| Refusal::new(Reason::Invalid))?;
                json!({"outcome": {"outcome": "selected", "optionId": option}})
            }
            (Asked_::Question { values, custom, .. }, Given::Questions(replies)) => {
                let mut content = serde_json::Map::new();
                for reply in replies {
                    let offered = values
                        .get(&reply.question)
                        .ok_or_else(|| Refusal::new(Reason::Invalid))?;
                    let chosen: Vec<Value> = reply
                        .options
                        .iter()
                        .map(|o| {
                            offered
                                .iter()
                                .find(|(id, _)| id == o)
                                .map(|(_, v)| Value::String(v.clone()))
                                .ok_or_else(|| Refusal::new(Reason::Invalid))
                        })
                        .collect::<Result<_, _>>()?;
                    let many = self.multiple(&answer.item, &reply.question);
                    if many && !chosen.is_empty() {
                        content.insert(reply.question.clone(), Value::Array(chosen));
                    } else if let Some(first) = chosen.into_iter().next() {
                        content.insert(reply.question.clone(), first);
                    }
                    if let Some(text) = reply.text.as_ref().filter(|t| !t.is_empty()) {
                        // Typed text goes in the question's own free-text field, or in the
                        // question itself when it offers no choices.
                        let field = custom.get(&reply.question).cloned();
                        match field {
                            Some(field) => {
                                content.insert(field, Value::String(text.clone()));
                            }
                            None if offered.is_empty() => {
                                content.insert(reply.question.clone(), Value::String(text.clone()));
                            }
                            None => return Err(Refusal::new(Reason::Invalid)),
                        }
                    }
                }
                json!({"action": "accept", "content": content})
            }
            _ => return Err(Refusal::new(Reason::Invalid)),
        };
        Ok(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#
        ))
    }

    /// Whether a question of a waiting question item takes several choices.
    fn multiple(&self, item: &marmot_agent_events::ItemId, question: &str) -> bool {
        self.open
            .iter()
            .find(|(open, _)| open == item.as_str())
            .and_then(|(_, e)| match e.body() {
                Body::Question(q) => q
                    .questions()
                    .iter()
                    .find(|a| a.id == question)
                    .map(|a| a.multiple),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Whether the agent's request with this id waits on an item of this translator's: one it
    /// could read and show. The id is its JSON text as `serde_json` writes a parsed value.
    pub fn waits_on(&self, id: &str) -> bool {
        self.asked.contains_key(id)
    }

    /// Whether the agent waits on an answer to a permission or a question.
    pub fn asking(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The replies that tell the agent nobody will answer the requests still waiting: what ACP
    /// asks of a client that cancels a turn.
    pub fn cancel_replies(&self) -> Vec<String> {
        self.asked
            .iter()
            .map(|(id, asked)| match asked {
                Asked_::Approval { .. } => {
                    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"outcome":{{"outcome":"cancelled"}}}}}}"#)
                }
                Asked_::Question { .. } => {
                    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"action":"cancel"}}}}"#)
                }
            })
            .collect()
    }
}

/// What a tool item is called in its state.
fn tool_title(kind: ToolKind, state: State) -> String {
    let (running, done) = match kind {
        ToolKind::Command => ("Running a command", "Ran a command"),
        ToolKind::Edit => ("Editing a file", "Edited a file"),
        ToolKind::Read => ("Reading a file", "Read a file"),
        ToolKind::Search => ("Searching", "Searched"),
        ToolKind::Fetch => ("Fetching", "Fetched"),
        ToolKind::Subagent => ("Starting a subagent", "Started a subagent"),
        ToolKind::Mcp | ToolKind::Other => ("Using a tool", "Used a tool"),
    };
    match state {
        State::Running => running.into(),
        State::Done => done.into(),
        State::Failed => format!("{running}: failed"),
        State::Declined => format!("{running}: declined"),
        State::Cancelled => format!("{running}: cancelled"),
        State::Waiting => format!("{running}: waiting"),
    }
}

/// A file an ACP agent changed, as a unified diff of one hunk with no context: the lines between
/// the longest common start and end of the old text and the new. ACP sends the whole old and new
/// text; this gives the same diff in the prototype and here.
fn changed_lines(old: Option<&str>, new: &str) -> String {
    let a: Vec<&str> = old.map_or_else(Vec::new, |o| o.split('\n').collect());
    let b: Vec<&str> = new.split('\n').collect();
    let mut start = 0;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let mut end = 0;
    while end < a.len() - start
        && end < b.len() - start
        && a[a.len() - 1 - end] == b[b.len() - 1 - end]
    {
        end += 1;
    }
    let gone = &a[start..a.len() - end];
    let added = &b[start..b.len() - end];
    if gone.is_empty() && added.is_empty() {
        return String::new();
    }
    // A hunk that removes or adds nothing names the line before it, as unified diffs do.
    let old_at = if gone.is_empty() { start } else { start + 1 };
    let new_at = if added.is_empty() { start } else { start + 1 };
    let mut diff = format!("@@ -{old_at},{} +{new_at},{} @@\n", gone.len(), added.len());
    for line in gone {
        diff.push_str(&format!("-{line}\n"));
    }
    for line in added {
        diff.push_str(&format!("+{line}\n"));
    }
    diff
}

fn native(kind: &str, payload: &str) -> Native {
    Native {
        kind: kind.to_string(),
        payload: RawValue::from_string(payload.to_string())
            .unwrap_or_else(|_| RawValue::from_string("{}".into()).expect("valid JSON")),
    }
}

/// A value the agent left out, written as the prototype writes it.
fn show(value: Option<&str>) -> String {
    value.unwrap_or("None").to_string()
}

/// A JSON-RPC id as the key it is known by: its JSON text as `serde_json` writes it, so that one
/// id spelled two ways, such as `"a"` and `"\u0061"`, is one key, and the driver, which writes ids
/// from parsed values, finds it.
fn key(id: &RawValue) -> String {
    serde_json::from_str::<Value>(id.get()).map_or_else(|_| id.get().to_string(), |v| v.to_string())
}

/// A JSON-RPC id as a name: a string as it is, a number as it is written.
fn id_text(id: Option<&RawValue>) -> String {
    match id.map(|id| serde_json::from_str::<Value>(id.get())) {
        Some(Ok(Value::String(s))) => s,
        Some(_) => id.map_or_else(|| "None".into(), |id| id.get().to_string()),
        None => "None".into(),
    }
}

/// The texts a tool call holds.
fn texts(content: &[ToolCallContent]) -> Vec<&str> {
    content
        .iter()
        .filter_map(|c| match c {
            ToolCallContent::Content(c) => match &c.content {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_option_labels_capture_display_names_and_format_plain_text() {
        let mut tr = Translator::new();
        let _ = tr.feed(
            Direction::Out,
            r#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/work","mcpServers":[]}}"#,
        );
        let events = tr.feed(
            Direction::In,
            r#"{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1","configOptions":[
                {"id":"model","name":"Model","category":"model","type":"select",
                 "currentValue":"grok-4.7[context=256k,reasoning_effort=high,fast=true]",
                 "options":[
                    {"value":"default[]","name":"Auto"},
                    {"value":"grok-4.7[context=256k,reasoning_effort=high,fast=true]","name":"grok-4.7"}
                 ]},
                {"id":"mode","name":"Mode","category":"mode","type":"select",
                 "currentValue":"build",
                 "options":[
                    {"value":"build","name":"build"}
                 ]}
            ]}}"#,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].header().text, "Model: grok-4.7, Mode: build");
        let Body::Session(session) = events[0].body() else {
            panic!("expected session event");
        };
        assert_eq!(session.settings.len(), 2);

        let model = &session.settings[0];
        assert_eq!(
            model.value.as_deref(),
            Some("grok-4.7[context=256k,reasoning_effort=high,fast=true]")
        );
        assert_eq!(model.display_value(), Some("grok-4.7"));
        assert_eq!(
            model.options.as_deref(),
            Some(
                &[
                    "default[]".to_string(),
                    "grok-4.7[context=256k,reasoning_effort=high,fast=true]".to_string(),
                ][..]
            )
        );
        assert_eq!(
            model.option_labels.get("default[]").map(String::as_str),
            Some("Auto")
        );
        assert_eq!(
            model
                .option_labels
                .get("grok-4.7[context=256k,reasoning_effort=high,fast=true]")
                .map(String::as_str),
            Some("grok-4.7")
        );

        let mode = &session.settings[1];
        assert!(mode.option_labels.is_empty());
        assert_eq!(mode.display_value(), Some("build"));
    }
}
