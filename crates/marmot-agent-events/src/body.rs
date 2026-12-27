//! The fields each item type carries.
//!
//! These follow the table "What each type carries" in `docs/design/event-model.md`. A field that
//! is absent is left out of the JSON. A field this module does not name is passed over when an
//! event is read: the list of fields is still a proposal, and an event must stay readable to a
//! core that is older than the driver that sent it.

use crate::event::ItemId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// An item type together with its own fields.
// A tool's fields are the largest, and larger still when `serde_json` keeps the order of an
// object's keys, which the official ACP types switch on for every crate built with them. An
// event is made once per step of an agent's work, so the size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub enum Body {
    /// A turn started or ended.
    Turn(Turn),
    /// Text the agent says to the people in the chat.
    Message(Message),
    /// The agent's thinking.
    Reasoning(Reasoning),
    /// A tool the agent used.
    Tool(Tool),
    /// The agent wants permission for one action.
    Approval(Approval),
    /// The agent asks the person something.
    Question(Question),
    /// The agent's plan or to-do list.
    Plan(Plan),
    /// Work that runs beside a turn or outlives it.
    Task(Task),
    /// Something a person should know that is not the agent's own words.
    Notice(Notice),
    /// Something failed outside any one item.
    Error(Error),
    /// A session with the harness.
    Session(Session),
}

impl Body {
    /// The eleven item types, by their names on the wire.
    pub const TYPES: [&'static str; 11] = [
        "turn",
        "message",
        "reasoning",
        "tool",
        "approval",
        "question",
        "plan",
        "task",
        "notice",
        "error",
        "session",
    ];
}

// ---------------------------------------------------------------------------------------- turn

/// A turn: who or what started it, and once it has ended, how long it took and what it used.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Turn {
    /// What started the turn.
    pub started_by: StartedBy,
    /// How long the turn took, once it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// What the turn used, once it has ended and the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// What started a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum StartedBy {
    /// A person's message.
    User,
    /// The agent itself, after background work.
    Agent,
    /// A control, such as compacting the conversation.
    Control,
}

/// The tokens a turn used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Usage {
    /// Tokens read by the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Tokens written by the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

// ------------------------------------------------------------------------------------- message

/// Text the agent says. The text itself is the event's `text`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Message {
    /// Whether this is a remark made while working or the final answer, when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
    /// For a subagent's message: the item it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ItemId>,
}

/// Where in a turn a message falls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// A remark made while the agent is still working.
    Commentary,
    /// The agent's answer.
    Final,
}

// ----------------------------------------------------------------------------------- reasoning

/// The agent's thinking. It carries nothing beyond the event's `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Reasoning {}

// ---------------------------------------------------------------------------------------- tool

/// A tool the agent used.
///
/// The fields a tool has depend on its kind, but not strictly: a command that only reads files
/// has the kind `read` and still has a `command`. So they are all optional.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Tool {
    /// Which sort of tool it is.
    pub kind: ToolKind,
    /// The tool's own name, such as `shell`.
    pub name: String,
    /// A command: what was run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// A command: the folder it ran in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// A command: its exit code, once it has finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// How long the tool took, once it has finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// What the tool printed or returned, once it has finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// An edit: the files it changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// A search: what was searched for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// A file the tool read, such as an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Any other tool: what it was called with, as the harness gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Why the tool failed, when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Tool {
    /// A tool of which only the kind and the name are known.
    pub fn new(kind: ToolKind, name: &str) -> Self {
        Self {
            kind,
            name: name.into(),
            command: None,
            cwd: None,
            exit_code: None,
            duration_ms: None,
            output: None,
            changes: Vec::new(),
            query: None,
            path: None,
            input: None,
            error: None,
        }
    }
}

/// The sort of tool. A harness that gives only a tool name leaves the driver to decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// A shell command.
    Command,
    /// A change to files.
    Edit,
    /// Reading a file.
    Read,
    /// A search, of files or of the web.
    Search,
    /// Fetching a web address.
    Fetch,
    /// A tool on an MCP server.
    Mcp,
    /// Work handed to a subagent.
    Subagent,
    /// Anything else.
    Other,
}

/// One file changed by an edit.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Change {
    /// The file.
    pub path: String,
    /// The change, as a diff.
    pub diff: String,
    /// Whether the file was added, changed or deleted, when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeKind>,
}

/// What an edit did to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// The file is new.
    Add,
    /// The file existed and was changed.
    Update,
    /// The file was removed.
    Delete,
}

// ------------------------------------------------------------------------------------ approval

/// The agent wants permission for one action.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Approval {
    /// The item that is waiting for permission, such as the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<ItemId>,
    /// What a person may answer.
    pub choices: Vec<Choice>,
    /// The answer, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ApprovalAnswer>,
}

/// One thing a person may answer to an approval.
///
/// The id is the driver's own. It is never the harness's value for the choice, which can be an
/// object. The driver keeps the harness's value and looks it up by this id when an answer comes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Choice {
    /// The id an answer names.
    pub id: String,
    /// What a button shows: "Allow once".
    pub label: String,
    /// Whether choosing it lets the action happen.
    pub effect: Effect,
}

/// What a choice does. Nothing finer is in the model: "once" and "for this session" are the
/// harness's ideas, and the label carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// The action may happen.
    Allow,
    /// The action may not happen.
    Deny,
}

/// How an approval was answered.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalAnswer {
    /// The id of the choice. Absent when the harness reports a decision the item did not offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
}

// ------------------------------------------------------------------------------------ question

/// The agent asks the person something. One item can hold several questions.
///
/// A question cannot be changed once it is built. Its questions have ids that differ, and its
/// answers are checked against them: an answer to a question marked `secret` names the question
/// and nothing else (D-041). That holds for a question built here and for one read from JSON.
///
/// The native message of the event is the other place a secret answer could be repeated.
/// [`AgentEvent::new`](crate::AgentEvent::new) covers that (D-056).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(try_from = "UncheckedQuestion")]
pub struct Question {
    answer_via: AnswerVia,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<ItemId>,
    questions: Vec<Asked>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<Vec<Answered>>,
}

impl Question {
    /// A question that nobody has answered yet. It is refused if two of its questions share an
    /// id, since an answer could then not say which one it is for.
    pub fn new(
        answer_via: AnswerVia,
        subject: Option<ItemId>,
        questions: Vec<Asked>,
    ) -> Result<Self, BadQuestion> {
        for (place, asked) in questions.iter().enumerate() {
            if questions[..place]
                .iter()
                .any(|earlier| earlier.id == asked.id)
            {
                return Err(BadQuestion::SameId {
                    question: asked.id.clone(),
                });
            }
        }
        Ok(Self {
            answer_via,
            subject,
            questions,
            answer: None,
        })
    }

    /// How the harness expects the answer.
    pub fn answer_via(&self) -> AnswerVia {
        self.answer_via
    }

    /// The item the question belongs to, when it has one.
    pub fn subject(&self) -> Option<&ItemId> {
        self.subject.as_ref()
    }

    /// The questions asked.
    pub fn questions(&self) -> &[Asked] {
        &self.questions
    }

    /// The answers, once there are any: one entry for each question that was answered.
    pub fn answer(&self) -> Option<&[Answered]> {
        self.answer.as_deref()
    }

    /// The same question, answered. It is refused if an answer names a question that was not
    /// asked, or carries the answer to a secret question.
    pub fn answered(mut self, answers: Vec<Answered>) -> Result<Self, BadQuestion> {
        for answer in &answers {
            let Some(asked) = self.questions.iter().find(|q| q.id == answer.question) else {
                return Err(BadQuestion::NotAsked {
                    question: answer.question.clone(),
                });
            };
            if asked.secret && (answer.text.is_some() || !answer.options.is_empty()) {
                return Err(BadQuestion::SecretAnswer {
                    question: answer.question.clone(),
                });
            }
        }
        self.answer = Some(answers);
        Ok(self)
    }
}

/// Why a question item was refused.
#[derive(Clone, PartialEq, Eq)]
pub enum BadQuestion {
    /// Two questions in one item have the same id.
    SameId {
        /// The id they share.
        question: String,
    },
    /// An answer names a question the item did not ask.
    NotAsked {
        /// The id the answer named.
        question: String,
    },
    /// An answer to a secret question carried the answer itself.
    SecretAnswer {
        /// The id of the secret question.
        question: String,
    },
}

impl fmt::Display for BadQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The question's id is left out: the agent wrote it, and an error may be logged (D-071).
        f.write_str(match self {
            Self::SameId { .. } => "two questions have the same id",
            Self::NotAsked { .. } => "an answer names a question that was not asked",
            Self::SecretAnswer { .. } => "the answer to a secret question must not be repeated",
        })
    }
}

impl std::error::Error for BadQuestion {}

/// A question as it is read from JSON, before its answers are checked.
#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct UncheckedQuestion {
    answer_via: AnswerVia,
    #[serde(default)]
    subject: Option<ItemId>,
    questions: Vec<Asked>,
    #[serde(default)]
    answer: Option<Vec<Answered>>,
}

impl TryFrom<UncheckedQuestion> for Question {
    type Error = BadQuestion;

    fn try_from(read: UncheckedQuestion) -> Result<Self, BadQuestion> {
        let question = Self::new(read.answer_via, read.subject, read.questions)?;
        match read.answer {
            Some(answers) => question.answered(answers),
            None => Ok(question),
        }
    }
}

/// How a question is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AnswerVia {
    /// By an answer that points at this item.
    Request,
    /// By the person's next chat message. The harness simply waits for it.
    Message,
}

/// One question in a question item.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Asked {
    /// The id an answer names.
    pub id: String,
    /// A short heading, when the harness gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// The question.
    pub text: String,
    /// The answers offered. Empty when the question takes only free text.
    #[serde(default)]
    pub options: Vec<Offered>,
    /// Whether several options may be chosen.
    #[serde(default)]
    pub multiple: bool,
    /// Whether the person may type an answer of their own.
    #[serde(default)]
    pub allow_text: bool,
    /// Whether the answer is a secret, such as a password. A secret answer is never shown to the
    /// chat, and is accepted only in a two-person chat (D-041).
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
}

/// One answer a question offers.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Offered {
    /// The id an answer names.
    pub id: String,
    /// What a button shows.
    pub label: String,
    /// What choosing it means, when the harness says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The answer to one question.
///
/// It names options by the ids the item offered. For a secret question it names the question and
/// nothing else: the answer itself is never repeated.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Answered {
    /// The id of the question.
    pub question: String,
    /// The ids of the options chosen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// What the person typed, when the question allows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

// ---------------------------------------------------------------------------------------- plan

/// The agent's plan, as text or as a list of steps.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Plan {
    /// The plan as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The plan as steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<PlanEntry>,
}

/// One step of a plan.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanEntry {
    /// The step.
    pub text: String,
    /// How far it has got.
    pub state: PlanEntryState,
}

/// How far a step of a plan has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanEntryState {
    /// Not started.
    Pending,
    /// Being worked on.
    Running,
    /// Finished.
    Done,
}

// ---------------------------------------------------------------------------------------- task

/// Work that runs beside a turn or outlives it: a subagent, a background job.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Task {
    /// The sort of task, in the harness's own word.
    pub kind: String,
    /// What the task is doing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The item that started the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<ItemId>,
}

// -------------------------------------------------------------------------------------- notice

/// Something a person should know that is not the agent's own words.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Notice {
    /// What the notice is about.
    pub kind: NoticeKind,
    /// For `waiting`: how long the agent will wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// For `model_changed`: why, when the harness says. For `refused`: why, in a word such as
    /// `not_allowed` or `busy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// For `status`: whether the agent's core is running or stopped cleanly, when it last checked
    /// in, and how often it refreshes while running (D-197). The core sends it in the owner's
    /// two-person chat alone; a driver does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<Liveness>,
}

impl Notice {
    /// A notice that says no more than what it is about.
    pub fn new(kind: NoticeKind) -> Self {
        Self {
            kind,
            duration_ms: None,
            reason: None,
            liveness: None,
        }
    }
}

/// What a notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// The conversation was compacted.
    Compaction,
    /// The agent is waiting.
    Waiting,
    /// The harness is trying again.
    Retry,
    /// A warning from the harness.
    Warning,
    /// The harness moved to another model.
    ModelChanged,
    /// The output of a command the harness ran itself.
    CommandOutput,
    /// A message, an answer or a control was not acted on, and why, in `reason` (D-010, D-028).
    /// The core sends it; a driver does not.
    Refused,
    /// Whether the agent's core is running or stopped cleanly, with its heartbeat time and
    /// interval (D-197). The core sends it in the owner's two-person chat alone; a driver does
    /// not.
    Status,
}

/// Whether the agent's core is running or stopped cleanly, and how fresh that report is (D-197).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Liveness {
    /// Whether the core is running or stopped cleanly.
    pub status: LivenessStatus,
    /// When the core wrote this update, in whole Unix seconds.
    pub updated_at: u64,
    /// How often the core refreshes this item while running, in whole seconds. An app treats a
    /// `running` status whose `updated_at` is older than `heartbeat_secs` (plus grace for clock
    /// skew and relay delivery) as stale — the core crashed or its machine went offline.
    pub heartbeat_secs: u64,
    /// What has a newer stable release than the one running, the core or its connector, when the
    /// owner turned the update check on (D-210). Left out when nothing does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<Update>,
}

/// A program of the agent's that has a newer stable release than the one running (D-210).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Update {
    /// The program: `marmot-agent` for the core, which the built-in drivers ship inside, or a
    /// connector's name as its hello gives it, such as `marmot-agent-claude-code`.
    pub name: String,
    /// The version running.
    pub running: String,
    /// The newest stable release's version.
    pub newest: String,
}

/// Whether the agent's core is running or stopped cleanly (D-197).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LivenessStatus {
    /// The core is running and refreshing this item every `heartbeat_secs`.
    Running,
    /// The core stopped cleanly.
    Stopped,
}

// --------------------------------------------------------------------------------------- error

/// Something failed outside any one item.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Error {
    /// What was being attempted, such as the request the harness refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// The harness's error code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    /// Whether the harness will try again by itself, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub will_retry: Option<bool>,
}

// ------------------------------------------------------------------------------------- session

/// A session with the harness: what an app can set and do in it (D-029, D-030). The first one in
/// a chat is the core's, sent when the agent joins, and names no session (D-175).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Session {
    /// The version of the harness (D-030). A driver that is not told it supplies it (D-044).
    pub harness_version: String,
    /// What can be set: the model, the mode, the permission mode and so on.
    #[serde(default)]
    pub settings: Vec<Setting>,
    /// The harness's own actions, such as compacting.
    #[serde(default)]
    pub actions: Vec<Action>,
    /// The harness's slash commands.
    #[serde(default)]
    pub commands: Vec<Command>,
    /// The harness's own title for the session, when it gives one (D-177). The driver fills it in,
    /// and edits the item when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who in the chat may prompt and who may approve (D-176). The core fills it in, not the
    /// driver, once it knows who is in the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rights: Option<Rights>,
    /// The owner's name for this install, such as "laptop", when the owner set one (D-175).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The owner's key, in hex, when the owner chose to show it (D-175), as a field of the item
    /// and not a `p` tag (D-179).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// What a person in the chat can do with this agent: whether a turn can be stopped, what
    /// happens to a message sent during a turn, and which files it can read (D-196). The core
    /// fills it in from the driver's capabilities, not the driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<SessionCapabilities>,
    /// How full the agent's context window is, in tokens, when the harness reports both numbers
    /// (D-197). The driver fills it in; the core throttles mid-turn edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
}

/// How full an agent's context window is, in tokens (D-197).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Context {
    /// Tokens currently in the context window.
    pub used: u64,
    /// Total capacity of the context window, in tokens.
    pub size: u64,
}

/// What a person in the chat can do with this agent, copied by the core from the driver's
/// capability flags (D-196).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionCapabilities {
    /// Whether a running turn can be stopped.
    pub interrupt: bool,
    /// What the harness does with a prompt that arrives during a turn (D-040).
    pub mid_turn: MidTurn,
    /// Which attachments a prompt may carry.
    pub files_in: FilesIn,
}

/// What a harness does with a prompt that arrives while a turn is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MidTurn {
    /// Folds it into the running turn.
    Fold,
    /// Ends the turn and starts another.
    Restart,
    /// Holds it until the turn ends.
    Queue,
}

/// Which attachments a prompt may carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FilesIn {
    /// None.
    None,
    /// Images only.
    Images,
    /// Any file.
    Any,
}

/// Who in a chat may prompt and who may approve (D-032, D-176).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Rights {
    /// Who may prompt, use controls and answer questions.
    pub prompt: Holders,
    /// Who may answer approvals and change what the agent may do without asking.
    pub approve: Holders,
}

/// Who holds one right in a chat: `"everyone"`, or the keys of the chat's members who hold it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum Holders {
    /// Everyone in the chat.
    Everyone(Everyone),
    /// These members, by their keys in hex: the owner, when in the chat, and those the owner
    /// listed who are in it.
    Members(Vec<String>),
}

/// The word `everyone`.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Everyone {
    /// Everyone in the chat.
    Everyone,
}

/// One setting of a session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Setting {
    /// The id a `set` control names.
    pub id: String,
    /// What an app shows: "Model".
    pub label: String,
    /// The current value, when the harness has said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The values it accepts. Absent when nobody has said what they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    /// Display labels for `options`, keyed by the raw wire value in `options`, when any option's
    /// display name differs from its wire value (e.g. Cursor ACP's
    /// `grok-4.7[context=256k,...]` -> `"grok-4.7"`). Absent when every option's label equals its
    /// value (D-201).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub option_labels: BTreeMap<String, String>,
    /// Whether changing it needs the right to approve (D-043). A setting that decides what the
    /// agent may do without asking does.
    #[serde(default, skip_serializing_if = "is_false")]
    pub approve: bool,
    /// Whether only the owner may change it: one of the core's own settings (D-203), which an app
    /// offers to the owner alone. For display: the core refuses anyone else whatever it says.
    /// Only the core sets it (D-207).
    #[serde(default, skip_serializing_if = "is_false")]
    pub owner_only: bool,
}

impl Setting {
    /// A setting that needs no right to approve, and whose options show as they are written.
    pub fn new(id: &str, label: &str, value: Option<String>, options: Option<Vec<String>>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value,
            options,
            option_labels: BTreeMap::new(),
            approve: false,
            owner_only: false,
        }
    }

    /// Human-readable display text for the current `value`, using `option_labels` when present
    /// and falling back to the raw `value`.
    pub fn display_value(&self) -> Option<&str> {
        self.value
            .as_deref()
            .map(|v| self.option_labels.get(v).map(String::as_str).unwrap_or(v))
    }
}

/// An action of the harness's own.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Action {
    /// The id a control names.
    pub id: String,
    /// What an app shows.
    pub label: String,
    /// What it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One slash command. Its name and its hint are always present. A description is the first thing
/// left out when the item would be too large (D-045).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Command {
    /// The command, without its slash.
    pub name: String,
    /// What it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What to type after it. Empty when the command takes nothing.
    pub hint: String,
}

// The signature is serde's: `skip_serializing_if` passes a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

// What these types print for debugging names the type and nothing it holds: no text, no ids the
// agent wrote, no answers (D-071).
crate::opaque_debug!(
    Turn,
    Message,
    Tool,
    Change,
    Approval,
    Choice,
    ApprovalAnswer,
    Question,
    Asked,
    Offered,
    Answered,
    Plan,
    PlanEntry,
    Task,
    Notice,
    Error,
    Session,
    Rights,
    Holders,
    Setting,
    Action,
    Command
);

/// Names the item type, and nothing it holds (D-071).
impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Turn(_) => "turn",
            Self::Message(_) => "message",
            Self::Reasoning(_) => "reasoning",
            Self::Tool(_) => "tool",
            Self::Approval(_) => "approval",
            Self::Question(_) => "question",
            Self::Plan(_) => "plan",
            Self::Task(_) => "task",
            Self::Notice(_) => "notice",
            Self::Error(_) => "error",
            Self::Session(_) => "session",
        };
        write!(f, "Body::{name}")
    }
}

/// Names what was wrong, and not the question's id, which the agent wrote (D-071).
impl fmt::Debug for BadQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SameId { .. } => "BadQuestion::SameId",
            Self::NotAsked { .. } => "BadQuestion::NotAsked",
            Self::SecretAnswer { .. } => "BadQuestion::SecretAnswer",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_option_labels_omitted_when_empty_and_round_tripped_when_present() {
        let plain = Setting {
            id: "mode".into(),
            label: "Mode".into(),
            value: Some("build".into()),
            options: Some(vec!["build".into()]),
            option_labels: BTreeMap::new(),
            approve: false,
            owner_only: false,
        };
        let encoded = serde_json::to_string(&plain).expect("serialize");
        assert!(!encoded.contains("option_labels"));
        let decoded: Setting = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, plain);
        assert_eq!(decoded.display_value(), Some("build"));

        let mut labels = BTreeMap::new();
        labels.insert("default[]".into(), "Auto".into());
        let labelled = Setting {
            id: "model".into(),
            label: "Model".into(),
            value: Some("default[]".into()),
            options: Some(vec!["default[]".into()]),
            option_labels: labels,
            approve: false,
            owner_only: false,
        };
        let encoded = serde_json::to_string(&labelled).expect("serialize");
        assert!(encoded.contains("\"option_labels\""));
        let decoded: Setting = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, labelled);
        assert_eq!(decoded.display_value(), Some("Auto"));
    }

    // Contract (D-207): `owner_only` is additive. Left out when false, so a harness's settings
    // are written as before; read as false when absent, so an item from an older core reads; kept
    // when true. Catches the field written on every setting, or required when reading.
    #[test]
    fn setting_owner_only_omitted_when_false_and_read_as_false_when_absent() {
        let older: Setting =
            serde_json::from_str(r#"{"id":"prompt","label":"Who may prompt","approve":true}"#)
                .expect("an older setting reads");
        assert!(!older.owner_only);
        assert!(
            !serde_json::to_string(&older)
                .expect("serialize")
                .contains("owner_only")
        );

        let owners = Setting {
            owner_only: true,
            ..older
        };
        let encoded = serde_json::to_string(&owners).expect("serialize");
        assert!(encoded.contains(r#""owner_only":true"#));
        let decoded: Setting = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, owners);
    }
}
