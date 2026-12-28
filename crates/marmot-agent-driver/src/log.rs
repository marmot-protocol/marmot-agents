//! What a driver has for the core's log (D-228): why its harness did not start, how it went, which
//! kinds of message it sends that the driver does not know, and what was dropped or not accepted.
//!
//! The core writes the log, and a driver prints nothing. Printed, each of these is part of a line
//! of it, in words of ours with codes and kinds of error, and never the harness's own words
//! (D-071). The one thing the harness says itself, the name of a kind, goes through [`Unknown`].

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::ExitStatus;
use std::time::Duration;

/// How long to wait before saying that a harness went by itself, or did not start. A stop of the
/// agent's service ends the harness too, which can be seen before the core has heard of the stop:
/// that is no failure.
pub const STOP_HEARD: Duration = Duration::from_millis(500);

/// Why a harness did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unstarted {
    /// Its program could not be run.
    Program(io::ErrorKind),
    /// The folder it was to run in is not there, or could not be used.
    Folder(io::ErrorKind),
    /// It ended before it had answered, with this exit code or by this signal, or, without one,
    /// closed its output.
    Ended(Option<ExitStatus>),
    /// It did not answer in time.
    Silent,
    /// It answered with an error, and this code if it gave one. Its words can hold a path.
    Refused(Option<i64>),
    /// It asked a question before it was ready, when it can take no answer.
    Asked,
    /// It did not come up in the session it was to resume.
    Session,
    /// Something else the driver needs, as a file of its own, failed.
    Io(io::ErrorKind),
}

impl Unstarted {
    /// Why a program could not be run in `folder`. The system gives the same errors for the program
    /// and for the folder, so the folder is looked at by itself: `.` in it is found only by one who
    /// may enter it.
    pub fn run_in(folder: &Path, error: &io::Error) -> Self {
        match std::fs::metadata(folder.join(".")) {
            Ok(_) => Self::Program(error.kind()),
            Err(error) => Self::Folder(error.kind()),
        }
    }
}

/// An error keeps its kind and loses its message, which can name a path.
impl From<io::Error> for Unstarted {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// Follows "could not be started: ".
impl fmt::Display for Unstarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Program(io::ErrorKind::NotFound) => f.write_str("its program was not found"),
            Self::Program(kind) => write!(f, "its program could not be run ({kind})"),
            Self::Folder(io::ErrorKind::NotFound) => {
                f.write_str("its working folder was not found")
            }
            Self::Folder(kind) => write!(f, "its working folder could not be used ({kind})"),
            Self::Ended(Some(status)) => write!(f, "it ended before it answered ({status})"),
            Self::Ended(None) => f.write_str("it closed its output before it answered"),
            Self::Silent => f.write_str("it did not answer in time"),
            Self::Refused(Some(code)) => write!(f, "it refused (code {code})"),
            Self::Refused(None) => f.write_str("it refused"),
            Self::Asked => f.write_str("it asked a question before it was ready"),
            Self::Session => f.write_str("it did not open the session it was asked for"),
            Self::Io(kind) => write!(f, "{kind}"),
        }
    }
}

impl std::error::Error for Unstarted {}

/// Why a harness did not start that was over before it had answered.
impl From<Exit> for Unstarted {
    fn from(exit: Exit) -> Self {
        match exit {
            Exit::Ended(status) => Self::Ended(status),
            Exit::GivenUp => Self::Silent,
        }
    }
}

/// How a harness went that the core did not stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It ended, with this exit code or by this signal, or, without one, closed its output.
    Ended(Option<ExitStatus>),
    /// It stopped reading or answering, so the driver ended it (D-066).
    GivenUp,
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended(Some(status)) => write!(f, "the harness ended ({status})"),
            Self::Ended(None) => f.write_str("the harness closed its output"),
            Self::GivenUp => f.write_str("the harness stopped answering"),
        }
    }
}

/// Something for the log that a driver learned while it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    /// The harness of one chat went, and the driver runs on: the chat's next message starts
    /// another.
    Went(Exit),
    /// The harness of one chat did not start.
    Unstarted(Unstarted),
    /// The harness sent a kind of message the driver does not know: its name, unless it is one
    /// that is not shown, as [`Unknown`] decides.
    Unknown(Option<String>),
    /// The core dropped something a connector sent, which it could not read: what that was, and the
    /// type of the item in it, if the core knows it. Both are words of ours, never what was sent.
    Dropped {
        what: &'static str,
        item: Option<&'static str>,
    },
    /// The core dropped this many more, with no note for each.
    DroppedMore(usize),
    /// A connection from the harness to the driver's own server, which has the tool for sending
    /// files, could not be accepted. The driver goes on trying.
    Unaccepted(io::ErrorKind),
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNKNOWN: &str = "the harness sent a kind of message this version does not know";
        match self {
            Self::Went(exit) => write!(f, "in one chat, {exit}; the next message starts it again"),
            Self::Unstarted(why) => {
                write!(f, "in one chat, the harness could not be started: {why}")
            }
            Self::Unknown(Some(kind)) => write!(f, "{UNKNOWN}: {kind}"),
            Self::Unknown(None) => write!(f, "{UNKNOWN}, which is not named here"),
            Self::Dropped { what, item } => {
                write!(f, "the connector sent {what}, so it was dropped")?;
                item.map_or(Ok(()), |item| write!(f, " (item type {item})"))
            }
            Self::DroppedMore(more) => write!(
                f,
                "more of what the connector sent was dropped, without a line for each: {more}"
            ),
            Self::Unaccepted(kind) => write!(
                f,
                "a connection to the tool for sending files could not be accepted ({kind}); trying again"
            ),
        }
    }
}

/// The kinds of message a driver does not know, each noted once, for as long as the program runs.
/// It names at most [`Unknown::NAMED`] of them, so a harness that makes up kinds fills neither the
/// log nor the memory.
#[derive(Debug, Default)]
pub struct Unknown {
    named: BTreeSet<String>,
    /// One that is not named was noted.
    others: bool,
    notes: Vec<Note>,
}

impl Unknown {
    /// How many kinds are named, at most.
    pub const NAMED: usize = 20;

    /// The harness sent a message of `kind`, as the driver writes it.
    pub fn saw(&mut self, kind: &str) {
        if self.named.contains(kind) {
            return;
        }
        if self.named.len() < Self::NAMED && names_a_kind(kind) {
            self.named.insert(kind.to_string());
            self.notes.push(Note::Unknown(Some(kind.to_string())));
        } else if !self.others {
            self.others = true;
            self.notes.push(Note::Unknown(None));
        }
    }

    /// The notes since the last call.
    pub fn take(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }
}

/// Whether `kind` can be the name of a kind of message, as `item/started [plan]` is. The harness
/// chose it, so it could be anything. One that is shown has the form of every kind in the
/// recordings of Codex, Pi and the ACP agents: words of letters and `_`, with a slash between them.
/// A few digits may be in it. A person's words, a path, an address and an id look different, and
/// are not shown (D-071).
fn names_a_kind(kind: &str) -> bool {
    // ACP puts `$/` before a name of its own, and a driver puts a second name in brackets.
    let words = kind.strip_prefix("$/").unwrap_or(kind);
    let words = words.replace([']', ')'], "");
    let words = words.replace(" [", "/").replace(" (", "/");
    (1..=100).contains(&kind.len())
        && !words.starts_with('/')
        && !words.contains("//")
        && (words.bytes()).all(|b| b.is_ascii_alphanumeric() || b"_/".contains(&b))
        && words.bytes().filter(u8::is_ascii_digit).count() <= 4
}

#[cfg(test)]
mod tests {
    use super::*;

    // The system gives the same error for a program and for the folder it is to run in. The log says
    // which of the two it is, and what is wrong with it.
    #[test]
    fn a_working_folder_is_told_from_the_program() {
        let error = io::Error::from(io::ErrorKind::PermissionDenied);
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (folder, said) in [
            ("", "its program could not be run (permission denied)"),
            ("missing", "its working folder was not found"),
            (
                "Cargo.toml",
                "its working folder could not be used (not a directory)",
            ),
        ] {
            let why = Unstarted::run_in(&here.join(folder), &error);
            assert_eq!(why.to_string(), said);
        }
    }

    fn told(unknown: &mut Unknown) -> Vec<String> {
        unknown.take().iter().map(Note::to_string).collect()
    }

    // A kind is said once however often it comes, and one whose name could be a person's words, a
    // path, an address or an id is said without it (D-071).
    #[test]
    fn a_kind_is_said_once_and_by_name_only_if_it_names_a_kind() {
        let mut unknown = Unknown::default();
        for kind in ["thread/new", "item/started [plan]", "thread/new"] {
            unknown.saw(kind);
        }
        assert_eq!(
            told(&mut unknown),
            [
                "the harness sent a kind of message this version does not know: thread/new",
                "the harness sent a kind of message this version does not know: \
                 item/started [plan]",
            ]
        );
        for kind in [
            "$/cancel_request (request)",
            "session/update [agent_message_chunk] (image)",
            "message_end []",
            "thread/v2/new",
        ] {
            assert!(names_a_kind(kind), "{kind}");
        }
        for kind in [
            "meet me at noon",
            "session/update [see you at noon]",
            "/home/alice/private",
            "$//home/alice/private",
            "session/update [/home/alice/private]",
            "~/private",
            "C:\\private",
            "wss://relay.example",
            "relay.example",
            "session/0199f3a2-7c1e-7aa0-9d6b-2f1c5e8b4a77",
            "a\nb",
            "é",
            "",
            &"a".repeat(101),
        ] {
            assert!(!names_a_kind(kind), "{kind}");
            unknown.saw(kind);
        }
        assert_eq!(
            told(&mut unknown),
            [
                "the harness sent a kind of message this version does not know, which is not named here"
            ]
        );
        unknown.saw("thread/new");
        assert!(told(&mut unknown).is_empty(), "each is said once");
    }

    // A harness that makes up kinds without end is noted a bounded number of times, and what is
    // kept of it is bounded too.
    #[test]
    fn endless_kinds_fill_neither_the_log_nor_the_memory() {
        let mut unknown = Unknown::default();
        let letters = |n: u32| -> String {
            (0..6)
                .map(|i| char::from(b'a' + (n >> (4 * i) & 15) as u8))
                .collect()
        };
        for n in 0..10_000 {
            unknown.saw(&letters(n));
        }
        assert_eq!(unknown.named.len(), Unknown::NAMED);
        assert_eq!(told(&mut unknown).len(), Unknown::NAMED + 1);
    }
}
