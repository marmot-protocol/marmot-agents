//! The trait every Rust driver implements.
//!
//! A driver connects one harness to the core. It speaks the harness's own interface, and turns
//! what the harness sends into agent events. It never decides who may prompt or approve, and it
//! never touches keys, groups or relays (D-004, D-010).
//!
//! The trait has the operations of the socket protocol's driver section
//! (`docs/design/socket-protocol.md`), because a connector on the socket does the same job:
//!
//! | On the socket | Here |
//! | --- | --- |
//! | the hello: the harness and its capabilities | [`Driver::harness`], [`Driver::capabilities`] |
//! | nothing: a connector is always ready | [`Driver::ready`], and [`Output::AskAgain`] |
//! | the request `prompt` | [`Driver::prompt`] |
//! | the request `answer` | [`Driver::answer`] |
//! | the request `control` | [`Driver::control`] |
//! | the notification `event` | [`Driver::next_event`], as [`Output::Event`] |
//! | the request `send_file`, from the connector | [`Driver::next_event`], as [`Output::SendFile`] |
//! | the core's response to `send_file` | [`Driver::file_sent`] |
//! | nothing: no connector needs it yet | [`Driver::restart_ends_turns`], [`Driver::give_up`] |
//!
//! The trait and the capabilities are decided (`docs/decisions.md`, D-058). Sending a file
//! (D-090) is built on it, and is a proposal until the project owner accepts it. Nothing here
//! says how these values are written on the socket; that is for the socket to define.
//!
//! Beside the trait stands what every driver built into the core does alike: the connection to its
//! harness ([`Link`]), a prompt's words ([`Prompt::words`]), an event's number and the items still
//! open ([`Items`]), what was read and is not handed over yet ([`Ready`]), and the chats that wait
//! for the harness ([`Waits`]).
//!
//! The trait asks for no async runtime. The connection runs on tokio.

#![cfg_attr(not(test), warn(clippy::too_many_lines))]

mod capabilities;
mod items;
mod line;
mod link;
mod log;
mod request;
mod waits;

pub use capabilities::{ApprovalCommand, Capabilities, FilesIn, MidTurn, Position, Sessions};
pub use items::{Items, show, tool_title};
pub use line::mended;
pub use link::{Ending, Link, LinkEvent, PATIENCE, now};
pub use log::{Exit, Note, STOP_HEARD, Unknown, Unstarted};
use marmot_agent_events::AgentEvent;
pub use request::{
    Action, Answer, Attachment, Chat, ChatId, Control, Given, MessageId, Person, PersonId, Prompt,
    Quoted, Reaction, Reason, Refusal, Reply, RequestId,
};
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::time::Instant;
pub use waits::{Wait, Waits};

/// A harness's name and version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Harness {
    /// The name, such as `codex`. Nothing above a driver may act on it.
    pub name: String,
    /// The version, when the harness has said.
    pub version: Option<String>,
}

/// A program that drives the harness apart from the core, such as a connector on the socket, and
/// its release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connector {
    /// Its name, such as `marmot-agent-claude-code`.
    pub name: String,
    /// Its release version.
    pub version: String,
}

/// An agent event, as a driver hands it to the core, with what it follows from.
#[derive(Clone, PartialEq)]
pub struct Emitted {
    /// The event.
    pub event: AgentEvent,
    /// The chat the event belongs to. A driver knows it from the prompt or the control that led
    /// to the event, and states it whenever it does. The core needs it for a session it has not
    /// seen before: a harness can open a session and report it before any turn starts, and the
    /// turn may never start. Without the chat the core would have to guess where the session
    /// belongs, and a wrong guess shows one chat's activity in another.
    pub chat: Option<ChatId>,
    /// On a turn: the prompts it responds to. Empty on every other item.
    pub prompts: Vec<MessageId>,
    /// The answers and controls whose effect this event shows: the approval that was answered,
    /// the turn that was interrupted, the session whose setting changed (D-028). An event that
    /// follows from no request has none. That is how the core tells a setting someone changed
    /// from one the harness changed by itself, which gets a notice (D-046).
    ///
    /// An event can settle a request by showing that it failed. And a request the driver took
    /// may never be settled by an event at all, if the harness goes first: Codex takes a request
    /// to compact before the turn that does the work has started. When a driver ends, for any
    /// reason, the core settles every answer and control still open with a notice that it failed.
    /// A prompt is not settled this way: one the driver had not taken is reported as not
    /// delivered, and is never sent again (D-037, D-058).
    pub settles: Vec<RequestId>,
}

/// Shows where an event came from and what it settles, and nothing the agent said or did: no
/// text, no fields of the item, no native message. A log must never hold those.
impl fmt::Debug for Emitted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Emitted")
            .field("item", &self.event.header().item)
            .field("state", &self.event.header().state)
            .field("chat", &self.chat)
            .field("prompts", &self.prompts)
            .field("settles", &self.settles)
            .finish_non_exhaustive()
    }
}

/// What a driver hands the core next: an agent event, a file the agent asks to send, or a chat
/// that need wait no longer.
// An event is by far the more common, so it is not boxed to make the rarer request smaller.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Output {
    /// An agent event.
    Event(Emitted),
    /// The agent asks the core to send a file to a chat (D-090). The core checks the file is in a
    /// folder the settings allow, sends it as an encrypted attachment tagged with the chat's
    /// running turn, and tells the driver how it went through [`Driver::file_sent`].
    SendFile(SendFile),
    /// The driver said that it was not ready for what the core has for this chat
    /// ([`Driver::ready`]), and is now, or knows that it will not be. The core asks again.
    AskAgain(ChatId),
}

impl Output {
    /// The event, when this is one.
    pub fn into_event(self) -> Option<Emitted> {
        match self {
            Self::Event(emitted) => Some(emitted),
            Self::SendFile(_) | Self::AskAgain(_) => None,
        }
    }
}

impl From<Emitted> for Output {
    fn from(emitted: Emitted) -> Self {
        Self::Event(emitted)
    }
}

/// A file the agent asks the core to send to a chat (D-090).
#[derive(Clone, PartialEq, Eq)]
pub struct SendFile {
    /// The driver's own id for this request, handed back in [`Driver::file_sent`]. Unique among
    /// the driver's requests that are not settled yet.
    pub id: String,
    /// The chat to send it to.
    pub chat: ChatId,
    /// The file, as an absolute path. A driver resolves a path the agent gave relative to its
    /// working folder before handing it on. The core reads only what is in a folder its settings
    /// allow, after following every link, so a path that leads out is refused.
    pub path: PathBuf,
}

/// Shows the chat, and neither the path nor the driver's id, which a harness made (D-071).
impl fmt::Debug for SendFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendFile")
            .field("chat", &self.chat)
            .finish_non_exhaustive()
    }
}

/// What the core has for a chat, as it asks the driver whether it is ready for it
/// ([`Driver::ready`]).
#[derive(Clone, Copy, Debug)]
pub enum Next<'a> {
    /// A message.
    Prompt(&'a Prompt),
    /// A control for this chat, other than a Stop.
    Control(&'a ChatId),
}

impl Next<'_> {
    /// The chat it is for.
    pub fn chat(&self) -> &ChatId {
        match self {
            Self::Prompt(prompt) => &prompt.chat.id,
            Self::Control(chat) => chat,
        }
    }
}

/// One harness, driven for one agent.
///
/// A request returns as soon as the driver has taken it or refused it. Taking it means the driver
/// has handed it to the harness and answers for what follows. It need not wait for the harness to
/// confirm, because a harness may never say: Codex's answer to one of its approval requests is a
/// reply that gets no reply, and the notice that follows also comes when the turn is interrupted
/// instead. What the harness then does arrives as events, and the event that shows a request's
/// effect names it in [`Emitted::settles`], including when the effect is that it failed.
///
/// A driver is used from one task: every method takes `&mut self`. A caller that waits for an
/// event and for a request at the same time drops the future from [`next_event`] to make the
/// request, so that future must be safe to drop: an event is either returned or still to come,
/// never lost. A request that waits for the harness keeps reading from it meanwhile, and holds
/// back the events it reads for the next call of [`next_event`]. The future from a request is
/// never dropped with the driver kept: the caller waits for it to return, or drops both (D-066).
///
/// So while a request waits, every chat of the agent waits with it. Something that takes the
/// harness a while and that a request needs first, such as a session for its chat, a driver
/// therefore does before it is handed the request: the core asks it whether it is [`ready`]
/// (D-244).
///
/// The smallest driver has a harness that never does anything. It shows the two things every
/// driver shares: the requests are `async fn`, and a driver with nothing to report waits. It does
/// not end.
///
/// ```
/// use marmot_agent_driver::*;
///
/// struct Silent;
///
/// impl Driver for Silent {
///     fn harness(&self) -> Harness {
///         Harness { name: "silent".into(), version: None }
///     }
///
///     fn capabilities(&self) -> Capabilities {
///         Capabilities {
///             interrupt: false,
///             mid_turn: MidTurn::Queue,
///             sessions: Sessions::Core,
///             resume: false,
///             approvals: false,
///             files_in: FilesIn::None,
///             // A harness with no such command still says so. This one has one, to show how.
///             subagents: false,
///             stop_subagent: false,
///             approval_commands: vec![ApprovalCommand { command: "/approve".into(), counts: Position::Start }],
///         }
///     }
///
///     async fn prompt(&mut self, _prompt: Prompt) -> Result<(), Refusal> {
///         Err(Refusal::new(Reason::NotSupported))
///     }
///
///     async fn answer(&mut self, _answer: Answer) -> Result<(), Refusal> {
///         Err(Refusal::new(Reason::UnknownItem))
///     }
///
///     async fn control(&mut self, _control: Control) -> Result<(), Refusal> {
///         Err(Refusal::new(Reason::NotSupported))
///     }
///
///     async fn next_event(&mut self) -> Option<Output> {
///         // Nothing to report, now or later. `None` would say the harness has gone.
///         std::future::pending().await
///     }
/// }
///
/// // The core holds a driver by its type, and can move it between threads.
/// fn held_by_the_core<D: Driver + 'static>(driver: D) -> impl Send {
///     driver
/// }
/// let _ = held_by_the_core(Silent);
/// ```
///
/// [`next_event`]: Driver::next_event
/// [`ready`]: Driver::ready
pub trait Driver: Send {
    /// What the harness is.
    fn harness(&self) -> Harness;

    /// What the harness can do.
    fn capabilities(&self) -> Capabilities;

    /// The folder the driver starts a chat's session in when the chat chose none: the agent's
    /// install folder (D-101). A driver that states one starts each chat's sessions in the folder
    /// [`Chat::folder`] names, when it names one, and the core offers each chat a setting to move
    /// it. `None`, the default, for a harness that keeps a workspace of its own, such as a gateway:
    /// the core then offers no such setting and names no folder.
    fn folder(&self) -> Option<PathBuf> {
        None
    }

    /// The program of its own the driver is, and its release, for the update check (D-210).
    /// `None`, the default, for a driver built into the core, which ships with it.
    fn connector(&self) -> Option<Connector> {
        None
    }

    /// Whether the driver can take `next` now without waiting for the harness. The core asks right
    /// before it hands over a message or a control, and does so at once on a yes. An answer and a
    /// Stop never wait, so the core does not ask about them.
    ///
    /// On a no to a message the driver starts what is missing: it opens the chat's session, or
    /// cancels the turn that has to end first. A control starts nothing, and only waits for what is
    /// under way. The core keeps what it has, and all that comes after it in the chat, and goes on
    /// with the other chats. Once it is worth asking again the driver gives [`Output::AskAgain`]
    /// for the chat from [`next_event`](Driver::next_event). The core may ask sooner. The answer is
    /// no until then and nothing is started twice, so what the driver gave before, such as the end
    /// of the turn that was in the way, is always read first. The core may hand over something else
    /// than it asked about, or nothing, as when it stops.
    ///
    /// Nobody waits for a request meanwhile, so the driver gives the harness only so long, and
    /// watches the time in [`next_event`](Driver::next_event). When the chat cannot be made ready,
    /// it says yes the next time, and refuses the message once it is handed it, so that the chat is
    /// told. A message it was never handed belongs to the next driver when this one ends (D-139).
    ///
    /// `true`, the default, for a driver whose requests do not wait for its harness. A caller that
    /// does not ask gets what a request always gives: the driver then waits itself.
    fn ready(&mut self, next: Next<'_>) -> bool {
        let _ = next;
        true
    }

    /// Pass a message to the harness. During a turn the harness does with it what it does
    /// natively, which [`Capabilities::mid_turn`] names (D-040). A driver may take a message to
    /// hand over later when it has to go after one the harness refused, and then tells the chat if
    /// it is lost (D-218).
    fn prompt(&mut self, prompt: Prompt) -> impl Future<Output = Result<(), Refusal>> + Send;

    /// Pass an answer to the request that is waiting for it.
    fn answer(&mut self, answer: Answer) -> impl Future<Output = Result<(), Refusal>> + Send;

    /// Carry out a control.
    fn control(&mut self, control: Control) -> impl Future<Output = Result<(), Refusal>> + Send;

    /// Whether only starting the harness again ends a turn that it does not stop when it is told to
    /// (D-247). When a Stop has had no effect for a while, the core then tells the chat so, and
    /// that a second Stop from the owner restarts the harness, with all that it does in other
    /// chats. `false`, the default, for a driver that has another way to end such a turn, or
    /// cannot start its harness again.
    fn restart_ends_turns(&self) -> bool {
        false
    }

    /// Gives the harness up, as the driver itself does with one that stopped working: ends it,
    /// closes what is open in every chat, and says which messages may be lost.
    /// [`next_event`](Driver::next_event) gives all that, and then `None`. The core asks this only
    /// of a driver that says yes to [`restart_ends_turns`](Driver::restart_ends_turns), with no
    /// request under way.
    fn give_up(&mut self) {}

    /// The next event, the next file the agent asks to send, or the next chat to ask about again,
    /// in the order the driver produced them. It waits while there is nothing to report, however
    /// long that is.
    ///
    /// `None` means the harness has gone and no more will come. A driver that sees its harness
    /// stop closes what it can first. When a driver ends, for any reason, the core closes the
    /// items still open, as it does when a connector's connection drops (D-034), and settles
    /// answers and controls as [`Emitted::settles`] says (D-058).
    fn next_event(&mut self) -> impl Future<Output = Option<Output>> + Send;

    /// How the harness went, once [`next_event`](Driver::next_event) has given `None`: the core
    /// then says so in its log and ends as failed (D-228). It waits a moment at most for the
    /// harness's exit code. `None`, the default, for a driver whose harness may go and come back,
    /// as a connector's does.
    fn exit(&mut self) -> impl Future<Output = Option<Exit>> + Send {
        async { None }
    }

    /// What the driver has for the core's log since the last call (D-228). The core asks every ten
    /// seconds at least, and once more after the driver ended or as a stop comes. A driver gives
    /// what a stop may have done to its harness only [`STOP_HEARD`] later, so it is not logged.
    fn notes(&mut self) -> Vec<Note> {
        Vec::new()
    }

    /// How a file the driver asked to send went: sent, or refused and why (D-090). The core calls
    /// it once for every [`Output::SendFile`], after the send, and awaits it to the end. A
    /// refusal's detail names no path. A driver whose harness cannot ask to send a file never
    /// hands one over, and need not implement this.
    fn file_sent(
        &mut self,
        id: String,
        result: Result<(), Refusal>,
    ) -> impl Future<Output = ()> + Send {
        let _ = (id, result);
        async {}
    }

    /// When the output the last call of [`next_event`](Driver::next_event) returned reached the
    /// driver: when the driver read it from its harness, or, for a connector, when the core read
    /// its line from the socket. On the clock of the runtime the driver runs in, as tokio's
    /// `Instant::now().into_std()` gives it, which a simulation makes virtual.
    ///
    /// The core settles a control as having had no effect only once it has read every output
    /// that reached it by the control's deadline (D-087), so an effect the driver read while the
    /// core waited on it, and held for later, still counts as in time. A driver that holds what it
    /// reads says when it read each, as [`Ready`] keeps it. It hands its outputs over in the order
    /// they reached it: the core takes one that reached the driver after a deadline to mean that
    /// it has read every output that came before. `None`, the default, has the core take an output
    /// as reaching it when it was handed over.
    fn arrived(&self) -> Option<Instant> {
        None
    }
}

/// What a driver has read from its harness and not yet handed to the core, oldest first, each
/// with when it was read, so that the driver can say when the output it handed over last
/// arrived ([`Driver::arrived`]).
///
/// An output that no line led to, as one that shows what a request wrote, counts as read with the
/// last line before it. So no output seems to have come later than a line that still waits.
#[derive(Debug)]
pub struct Ready {
    outputs: VecDeque<(Instant, Output)>,
    /// When the last line was read that the driver took.
    read: Instant,
    /// About how much memory the outputs take, and the lines that the driver keeps.
    size: usize,
    handed: Option<Instant>,
}

impl Default for Ready {
    fn default() -> Self {
        Self {
            outputs: VecDeque::new(),
            read: now(),
            size: 0,
            handed: None,
        }
    }
}

impl Ready {
    /// The driver takes a line that was read at `at`: what it holds from now on came with it.
    pub fn read(&mut self, at: Instant) {
        self.read = at;
    }

    /// Holds `output`.
    pub fn push(&mut self, output: impl Into<Output>) {
        let output = output.into();
        self.size += size(&output);
        self.outputs.push_back((self.read, output));
    }

    /// Counts a line that the driver keeps to take later, as no chat is known for it yet, until
    /// [`Ready::let_go`].
    pub fn keep(&mut self, line: &str) {
        self.size += link::size(line);
    }

    /// The driver takes a line that it kept, or passes it over.
    pub fn let_go(&mut self, line: &str) {
        self.size -= link::size(line);
    }

    /// Whether the driver holds as much as it may while it goes on reading and can hand nothing on.
    /// See [`Link::next`].
    pub fn is_full(&self) -> bool {
        self.size >= link::ROOM
    }

    /// The oldest output held, which is then handed over.
    pub fn pop(&mut self) -> Option<Output> {
        let (at, output) = self.outputs.pop_front()?;
        self.size -= size(&output);
        self.handed = Some(at);
        Some(output)
    }

    /// When the output handed over last was read: what [`Driver::arrived`] gives.
    pub fn arrived(&self) -> Option<Instant> {
        self.handed
    }

    /// How many outputs are held.
    pub fn len(&self) -> usize {
        self.outputs.len()
    }

    /// Whether none is held.
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty()
    }

    /// The outputs held, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Output> {
        self.outputs.iter().map(|(_, output)| output)
    }
}

/// About how much memory an output takes: most is in what the harness sent, and in its words.
fn size(output: &Output) -> usize {
    let Output::Event(Emitted { event, .. }) = output else {
        return 1024;
    };
    let native = event.native().map_or(0, |n| n.payload.get().len());
    1024 + native + event.header().text.len()
}

#[cfg(test)]
mod tests {
    use super::{
        Action, Answer, Attachment, Chat, Control, Emitted, Given, Person, Prompt, Quoted,
        Reaction, Reason, Refusal, Reply, SendFile,
    };
    use marmot_agent_events::body::{Body, Message};
    use marmot_agent_events::{AgentEvent, Header, Native, State};

    fn alice() -> Person {
        Person {
            id: "u-1".into(),
            name: "Alice Example".into(),
        }
    }

    fn shows(printed: &str, ids: &[&str], private: &[&str]) {
        for id in ids {
            assert!(printed.contains(id), "{id} is missing from {printed}");
        }
        for value in private {
            assert!(!printed.contains(value), "{value} is shown in {printed}");
        }
    }

    // This is a private messenger: a log must never hold what a person wrote, their name, what
    // they answered or chose, what the agent or the harness said, or an id the harness made
    // (D-071). Anything a driver is handed or hands back, printed for debugging, shows the core's
    // own ids and no value.
    #[test]
    fn nothing_printed_for_debugging_shows_a_value() {
        let prompt = Prompt {
            message: "m-31".into(),
            text: "the launch code is 0000".into(),
            chat: Chat {
                id: "c-2".into(),
                group: true,
                name: Some("Family Chat".into()),
                folder: Some("/home/alice/secret-project".into()),
            },
            sender: alice(),
            reply_to: Some(Quoted {
                message: "m-30".into(),
                text: "what is the code?".into(),
                author: alice(),
            }),
            reactions: vec![Reaction {
                emoji: "emoji-7".into(),
                by: alice(),
                text: "I changed the locks".into(),
            }],
            attachments: Vec::new(),
            session: Some("s-1".into()),
            owners_chat: true,
        };
        shows(
            &format!("{prompt:?}"),
            &["m-31", "m-30", "c-2", "u-1"],
            &[
                "s-1",
                "launch code",
                "what is the code",
                "emoji-7",
                "changed the locks",
                "Alice Example",
                "Family Chat",
                "secret-project",
            ],
        );

        // For a secret question the answer is the secret, whether it was typed or chosen.
        let reply = Reply {
            question: "password".into(),
            options: vec!["option-7".into()],
            text: Some("hunter2".into()),
        };
        let answer = |given| Answer {
            request: "r-1".into(),
            item: "question-1".into(),
            by: alice(),
            given,
        };
        // The agent writes a question's id, so it can say what was asked.
        shows(
            &format!("{:?}", answer(Given::Questions(vec![reply]))),
            &["r-1", "u-1"],
            &[
                "question-1",
                "password",
                "hunter2",
                "option-7",
                "Alice Example",
            ],
        );
        shows(
            &format!("{:?}", answer(Given::Choice("choice-allow".into()))),
            &["r-1"],
            &["question-1", "choice-allow"],
        );

        let set = Action::Set {
            session: "s-1".into(),
            setting: "model".into(),
            value: "a-private-model".into(),
        };
        let control = Control {
            request: "r-2".into(),
            by: alice(),
            action: set,
        };
        shows(
            &format!("{control:?}"),
            &["r-2", "model"],
            &["s-1", "a-private-model", "Alice Example"],
        );

        let attachment = Attachment {
            path: "/home/alice/plan.pdf".into(),
            name: "plan.pdf".into(),
            media_type: "application/pdf; name=plan.pdf".into(),
        };
        shows(&format!("{attachment:?}"), &[], &["plan", "application"]);

        let file = SendFile {
            id: "call_secret".into(),
            chat: "c-2".into(),
            path: "/home/alice/plan.pdf".into(),
        };
        shows(&format!("{file:?}"), &["c-2"], &["call_secret", "plan"]);

        let refusal = Refusal {
            reason: Reason::Failed,
            detail: Some("could not read /home/alice/secret.txt".into()),
            unanswered: false,
            ended: false,
        };
        shows(&format!("{refusal:?}"), &["Failed"], &["secret.txt"]);

        let header = Header {
            harness: "codex".into(),
            session: Some("s-1".into()),
            turn: Some("t-1".into()),
            subagent: None,
            item: "item-9".into(),
            seq: 1,
            state: State::Done,
            title: "Message".into(),
            text: "the launch code is 0000".into(),
        };
        let native = Native {
            kind: "item/completed".into(),
            payload: serde_json::value::RawValue::from_string(
                r#"{"text":"native launch code"}"#.into(),
            )
            .unwrap(),
        };
        let event =
            AgentEvent::new(header, Body::Message(Message::default()), Some(native)).unwrap();
        let emitted = Emitted {
            event,
            chat: Some("c-2".into()),
            prompts: vec!["m-31".into()],
            settles: vec!["r-2".into()],
        };
        shows(
            &format!("{emitted:?}"),
            &["c-2", "m-31", "r-2"],
            &["item-9", "s-1", "t-1", "launch code"],
        );
    }
}
