//! What the driver sends Codex, built from the driver's own types.
//!
//! Each function returns one JSON-RPC message as the text to write. The requests that depend on a
//! session, such as a prompt or an answer, are built by the [`Translator`](crate::Translator),
//! which knows the session; the ones here need nothing but their arguments.

use marmot_agent_driver::{Prompt, Reason, Refusal};
use serde_json::{Value, json};

/// The sandbox a session starts in: what Codex's commands may touch without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sandbox {
    /// Read anything, write nothing.
    ReadOnly,
    /// Write inside the working folder and the temporary folders.
    #[default]
    WorkspaceWrite,
    /// No sandbox.
    DangerFullAccess,
}

impl Sandbox {
    fn word(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }
}

/// When Codex asks before it acts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ApprovalPolicy {
    /// Before anything but a few commands known to be safe.
    Untrusted,
    /// When a command fails in the sandbox.
    OnFailure,
    /// When the model decides to, and before anything outside the sandbox.
    #[default]
    OnRequest,
    /// Never.
    Never,
}

impl ApprovalPolicy {
    fn word(self) -> &'static str {
        match self {
            Self::Untrusted => "untrusted",
            Self::OnFailure => "on-failure",
            Self::OnRequest => "on-request",
            Self::Never => "never",
        }
    }
}

/// Where a session works and what it may do, from the core's configuration (D-061). The driver
/// sends all three whenever it starts or resumes a session: a session resumed without them came
/// back with a wider sandbox than it started with (rule 10 of the event model).
#[derive(Clone, PartialEq, Eq)]
pub struct Setup {
    /// The working folder, an absolute path.
    pub cwd: String,
    /// The sandbox. The default keeps writes inside the working folder and the temporary folders.
    pub sandbox: Sandbox,
    /// When Codex asks. The default asks before anything outside the sandbox.
    pub approval_policy: ApprovalPolicy,
}

/// Leaves out the working folder: a path is not logged (D-071).
impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setup")
            .field("sandbox", &self.sandbox)
            .field("approval_policy", &self.approval_policy)
            .finish_non_exhaustive()
    }
}

impl Setup {
    /// A working folder with the safe defaults.
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            sandbox: Sandbox::default(),
            approval_policy: ApprovalPolicy::default(),
        }
    }

    fn params(&self) -> serde_json::Map<String, Value> {
        let mut params = serde_json::Map::new();
        params.insert("cwd".into(), self.cwd.clone().into());
        params.insert("approvalPolicy".into(), self.approval_policy.word().into());
        params.insert("sandbox".into(), self.sandbox.word().into());
        params
    }
}

/// The first message on a connection.
pub fn initialize(id: i64) -> String {
    let client =
        json!({"name": "marmot-agent", "title": "Marmot", "version": env!("CARGO_PKG_VERSION")});
    // Codex's settings calls and collaboration modes are experimental.
    let params = json!({"clientInfo": client, "capabilities": {"experimentalApi": true}});
    request(id, "initialize", params)
}

/// The notice that follows Codex's reply to `initialize`.
pub fn initialized() -> String {
    json!({"method": "initialized"}).to_string()
}

/// The name of the driver's own tool, which sends a file to the chat (D-090).
pub const SEND_FILE: &str = "send_file";

/// The tool every session the driver starts is given, so the agent can send a file to the chat
/// (D-090). Codex keeps it with the session, so a resumed session has it too.
pub fn send_file_tool() -> Value {
    json!({
        "type": "function",
        "name": SEND_FILE,
        "description": "Send a file from the working folder to the chat, as an attachment the people in the chat can open. Give its path, relative to the working folder or absolute.",
        "inputSchema": {
            "type": "object",
            "properties": {"path": {"type": "string", "description": "The file to send."}},
            "required": ["path"],
            "additionalProperties": false,
        },
    })
}

/// The driver's reply to Codex's call of its own tool: whether the file was sent, and if not, why,
/// in words the model reads.
pub fn tool_reply(id: &Value, result: &Result<(), Refusal>) -> String {
    let (text, success) = match result {
        Ok(()) => ("Sent.".to_string(), true),
        Err(refusal) => match &refusal.detail {
            Some(detail) => (format!("Not sent: {detail}"), false),
            None => ("Not sent.".to_string(), false),
        },
    };
    let content = json!([{"type": "inputText", "text": text}]);
    json!({"id": id, "result": {"contentItems": content, "success": success}}).to_string()
}

/// A new session. Codex keeps it on disk, so it can be resumed after a restart (D-063).
pub(crate) fn thread_start(id: i64, setup: &Setup) -> String {
    let mut params = setup.params();
    params.insert("ephemeral".into(), false.into());
    params.insert("dynamicTools".into(), json!([send_file_tool()]));
    request(id, "thread/start", params.into())
}

/// The prompt written to stdin of the isolated `codex exec` naming call (D-215).
const TITLE_PROMPT: &str = "Write a short 2 to 6 word title for a chat starting with the message \
    below. Use the message's language. Return only the plain title, with no quotes, no markdown, \
    no trailing punctuation, and no paths, secrets, or private details.\n\n";

/// Maximum characters of the user's first message sent to the titling call.
const TITLE_PROMPT_MAX_CHARS: usize = 800;

/// Maximum characters kept in a generated session title.
const TITLE_MAX_CHARS: usize = 80;

/// Minimal `config.toml` written into the temporary `CODEX_HOME` for isolated one-shot session
/// naming: read-only sandbox, no web search, no shell/apps/plugins, and no inherited MCP servers
/// or instructions (D-215).
pub(crate) const ISOLATED_TITLE_CONFIG: &str = "approval_policy = \"on-request\"\n\
sandbox_mode = \"read-only\"\n\
web_search = \"disabled\"\n\
[features]\n\
shell_tool = false\n\
unified_exec = false\n\
apps = false\n\
plugins = false\n";

/// Builds the naming prompt written to stdin of the isolated `codex exec` call (D-215).
pub(crate) fn title_prompt(first_message: &str) -> String {
    let excerpt: String = first_message.chars().take(TITLE_PROMPT_MAX_CHARS).collect();
    format!("{TITLE_PROMPT}{excerpt}")
}

/// Persists a generated title on the user's real thread; Codex echoes `thread/name/updated`.
pub(crate) fn thread_name_set(id: i64, thread: &str, name: &str) -> String {
    request(
        id,
        "thread/name/set",
        json!({"threadId": thread, "name": name}),
    )
}

/// Picks the cheapest fast model advertised by `model/list` for one-shot session naming (D-215).
pub(crate) fn pick_title_model(data: &[Value]) -> Option<String> {
    data.iter().find_map(|entry| {
        let id = entry["id"].as_str().or_else(|| entry["model"].as_str())?;
        let lower = id.to_ascii_lowercase();
        let cheap = lower.contains("luna")
            || lower.contains("mini")
            || lower.contains("spark")
            || lower.contains("nano");
        cheap.then(|| id.to_string())
    })
}

/// Cleans a model's one-shot title reply into a single short line, or `None` if nothing remains.
pub(crate) fn clean_title(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let collapsed: String = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = collapsed
        .trim_matches(['"', '\'', '`', '*'])
        .trim()
        .trim_end_matches(['.', ':', ';'])
        .trim();
    if stripped.is_empty() {
        return None;
    }
    let capped: String = stripped.chars().take(TITLE_MAX_CHARS).collect();
    let capped = capped.trim();
    (!capped.is_empty()).then(|| capped.to_string())
}

/// A session Codex kept, taken up again with the setup sent afresh. Nobody reads the chat's earlier turns here, so
/// Codex is asked to leave them out: a reply that holds them grows with the chat.
pub(crate) fn thread_resume(id: i64, thread: &str, setup: &Setup) -> String {
    let mut params = setup.params();
    params.insert("threadId".into(), thread.into());
    params.insert("excludeTurns".into(), true.into());
    request(id, "thread/resume", params.into())
}

/// The models Codex offers. The reply fills the model setting's options.
pub fn model_list(id: i64) -> String {
    request(id, "model/list", json!({}))
}

/// The collaboration modes Codex offers. The reply fills the mode setting's options.
pub fn collaboration_mode_list(id: i64) -> String {
    request(id, "collaborationMode/list", json!({}))
}

pub(crate) fn request(id: i64, method: &str, params: Value) -> String {
    json!({"id": id, "method": method, "params": params}).to_string()
}

/// A prompt as Codex's input: its text (with non-image attachments noted by their staged inbox
/// paths), followed by each raster image as a `localImage` input (D-062, D-197, D-236).
/// A slash command's own text item stays exact as typed (D-031); any directly attached non-image
/// file notes go in a separate text item.
pub(crate) fn input(prompt: &Prompt) -> Result<Value, Refusal> {
    let slash = prompt.text.starts_with('/');
    let mut body = text(prompt);
    let mut slash_notes = String::new();
    let mut images = Vec::new();
    for attachment in &prompt.attachments {
        if !attachment.path.is_absolute() {
            return Err(Refusal::new(Reason::Invalid));
        }
        let Some(path) = attachment.path.to_str() else {
            return Err(Refusal::new(Reason::Invalid));
        };
        if path.is_empty() || path.chars().any(char::is_control) {
            return Err(Refusal::new(Reason::Invalid));
        }
        let media_type = normalize_media_type(&attachment.media_type);
        if is_local_image(&media_type) {
            images.push(json!({"type": "localImage", "path": path}));
        } else {
            let name = sanitize_attachment_name(&attachment.name, &attachment.path);
            let target = if slash { &mut slash_notes } else { &mut body };
            if !target.is_empty() {
                target.push('\n');
            }
            target.push_str(&format!("[attached file: {name} ({media_type}) at {path}]"));
        }
    }
    let mut input = Vec::with_capacity(1 + usize::from(!slash_notes.is_empty()) + images.len());
    input.push(json!({"type": "text", "text": body, "text_elements": []}));
    if !slash_notes.is_empty() {
        input.push(json!({"type": "text", "text": slash_notes, "text_elements": []}));
    }
    input.extend(images);
    Ok(input.into())
}

fn is_local_image(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp"
    )
}

fn collapse_newlines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_break = false;
    for ch in raw.chars() {
        if ch == '\0' {
            continue;
        }
        if matches!(ch, '\r' | '\n') {
            if !in_break {
                out.push(' ');
                in_break = true;
            }
        } else {
            out.push(ch);
            in_break = false;
        }
    }
    out.trim().to_string()
}

fn normalize_media_type(raw: &str) -> String {
    let base = raw.split(';').next().unwrap_or("");
    let normalized = collapse_newlines(base).to_ascii_lowercase();
    if normalized.is_empty() {
        "application/octet-stream".into()
    } else {
        normalized
    }
}

fn sanitize_attachment_name(raw: &str, path: &std::path::Path) -> String {
    let clean = collapse_newlines(raw);
    if !clean.is_empty() {
        return clean;
    }
    path.file_name()
        .map(|n| collapse_newlines(&n.to_string_lossy()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "file".into())
}

/// What Codex reads for a message. Codex has one user per thread, so in a group the text names
/// who wrote it, and a reply quotes the message it answers (D-062). A slash command goes exactly
/// as typed (D-031).
fn text(prompt: &Prompt) -> String {
    if prompt.text.starts_with('/') {
        return prompt.text.clone();
    }
    let mut text = String::new();
    if let Some(quoted) = &prompt.reply_to {
        let said = format!("{}: {}", quoted.author.name, quoted.text);
        for line in said.lines() {
            text.push_str("> ");
            text.push_str(line);
            text.push('\n');
        }
        text.push('\n');
    }
    if prompt.chat.group {
        text.push_str(&prompt.sender.name);
        text.push_str(": ");
    }
    text.push_str(&prompt.text);
    text
}
