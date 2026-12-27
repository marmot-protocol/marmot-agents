//! What every built-in driver does alike with the events it makes: it numbers each in its session,
//! remembers which items are open, and closes those the harness will never report on again.

use marmot_agent_events::body::ToolKind;
use marmot_agent_events::{AgentEvent, Body, Header, Native, SessionId, State};
use std::collections::HashMap;

/// The events a translator has made: how many in each session, and the items still open.
///
/// A translator owns one and makes every event through it. The translator says which session, turn
/// and subagent an event belongs to; this gives it its number.
#[derive(Default)]
pub struct Items {
    /// Events made in each session, for each event's `seq`.
    seq: HashMap<Option<SessionId>, u64>,
    /// The last event of each item not yet finished, in the order the items started.
    open: Vec<AgentEvent>,
}

impl Items {
    /// How many events were made so far, in all sessions. A driver can name an item by it.
    pub fn made(&self) -> u64 {
        self.seq.values().sum()
    }

    /// The last event of an item that is still open.
    pub fn open_event(&self, item: &str) -> Option<AgentEvent> {
        (self.open.iter())
            .find(|event| event.header().item.as_str() == item)
            .cloned()
    }

    /// The open items that the end of a turn closes, in the order they started: all but tasks and
    /// sessions, which may outlive the turn, and the turn, which closes itself.
    pub fn unfinished(&self) -> impl Iterator<Item = &AgentEvent> {
        (self.open.iter()).filter(|event| {
            !matches!(
                event.body(),
                Body::Turn(_) | Body::Task(_) | Body::Session(_)
            )
        })
    }

    /// Makes an event and adds it to `out`. It is given the next number of its session (D-059),
    /// whatever `seq` the header has.
    pub fn emit(
        &mut self,
        out: &mut Vec<AgentEvent>,
        mut header: Header,
        body: Body,
        native: Option<Native>,
    ) {
        let seq = self.seq.entry(header.session.clone()).or_default();
        *seq += 1;
        header.seq = *seq;
        // A secret question that is no longer waiting cannot carry its native message (D-056).
        let event = AgentEvent::new(header.clone(), body.clone(), native)
            .or_else(|_| AgentEvent::new(header, body, None));
        let Ok(event) = event else {
            return;
        };
        let header = event.header();
        let open = matches!(header.state, State::Running | State::Waiting);
        match (self.open.iter()).position(|e| e.header().item == header.item) {
            Some(at) if open => self.open[at] = event.clone(),
            Some(at) => {
                self.open.remove(at);
            }
            None if open => self.open.push(event.clone()),
            None => {}
        }
        out.push(event);
    }

    /// The turn ended, or the harness did: what is [`unfinished`](Self::unfinished) will never
    /// report again, so the driver closes it. Each stays in the session and turn it was in.
    pub fn close_open_items(&mut self, out: &mut Vec<AgentEvent>) {
        let unfinished: Vec<AgentEvent> = self.unfinished().cloned().collect();
        for last in unfinished {
            let header = Header {
                state: State::Cancelled,
                ..last.header().clone()
            };
            self.emit(out, header, last.body().clone(), None);
        }
    }

    /// Ends a session's item, `session:<id>`, if it is open. No harness says that a session is
    /// over, so the driver does when another replaces it.
    pub fn end_session(&mut self, out: &mut Vec<AgentEvent>, session: &str) {
        let Some(last) = self.open_event(&format!("session:{session}")) else {
            return;
        };
        let header = Header {
            state: State::Done,
            title: "Session ended".into(),
            ..last.header().clone()
        };
        self.emit(out, header, last.body().clone(), None);
    }
}

/// A value as a part of an item's id or of its text, `None` when the harness left it out.
pub fn show(value: Option<&str>) -> String {
    value.unwrap_or("None").into()
}

/// What a tool item is called in its state, for a harness that has no words of its own for it.
pub fn tool_title(kind: ToolKind, state: State) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use marmot_agent_events::body::{
        AnswerVia, Asked, Question, Session, StartedBy, Task, Tool, Turn,
    };

    fn header(session: &str, item: &str, state: State) -> Header {
        Header {
            session: Some(session.into()),
            turn: Some("t".into()),
            ..Header::new("a-harness", item, state, "Title", "text")
        }
    }

    fn tool() -> Body {
        Body::Tool(Tool::new(ToolKind::Command, "shell"))
    }

    /// Each event as its number, its item and its state.
    fn told(events: &[AgentEvent]) -> Vec<(u64, &str, State)> {
        (events.iter().map(AgentEvent::header))
            .map(|h| (h.seq, h.item.as_str(), h.state))
            .collect()
    }

    // An app orders a session's events by their numbers (D-059): each session counts from 1, and
    // closing an item takes the next number of the session the item is in, not of the last one.
    #[test]
    fn each_session_numbers_its_events_from_one() {
        let (mut items, mut out) = (Items::default(), Vec::new());
        for (session, item, state) in [
            ("s1", "a", State::Running),
            ("s2", "b", State::Done),
            ("s2", "c", State::Done),
        ] {
            items.emit(&mut out, header(session, item, state), tool(), None);
        }
        items.close_open_items(&mut out);
        assert_eq!(
            told(&out),
            [
                (1, "a", State::Running),
                (1, "b", State::Done),
                (2, "c", State::Done),
                (2, "a", State::Cancelled),
            ]
        );
        assert_eq!(items.made(), 4);
    }

    // The end of a turn closes what will never report again, once each, in the order it started
    // and as it last stood. A turn closes itself, and a task and a session may outlive it.
    #[test]
    fn a_turns_end_closes_what_is_open_as_it_last_stood() {
        let (mut items, mut out) = (Items::default(), Vec::new());
        let turn = Body::Turn(Turn {
            started_by: StartedBy::User,
            duration_ms: None,
            usage: None,
        });
        let task = Body::Task(Task {
            kind: "subagent".into(),
            description: None,
            subject: None,
        });
        for (item, body) in [
            ("session:s", Body::Session(Session::default())),
            ("turn", turn),
            ("task", task),
            ("first", tool()),
            ("finished", tool()),
            ("second", tool()),
        ] {
            let native = Native::new("started", "{}");
            items.emit(&mut out, header("s", item, State::Running), body, native);
        }
        items.emit(&mut out, header("s", "finished", State::Done), tool(), None);
        let mut edited = header("s", "first", State::Running);
        edited.text = "as it last stood".into();
        items.emit(&mut out, edited.clone(), tool(), None);

        out.clear();
        items.close_open_items(&mut out);
        assert_eq!(
            told(&out),
            [
                (9, "first", State::Cancelled),
                (10, "second", State::Cancelled)
            ]
        );
        let closed = Header {
            seq: 9,
            state: State::Cancelled,
            ..edited
        };
        assert!(*out[0].header() == closed, "it changed more than its state");
        assert!(out[1].native().is_none(), "the harness sent nothing");

        out.clear();
        items.close_open_items(&mut out);
        items.end_session(&mut out, "another");
        assert!(out.is_empty(), "something was closed twice");
        items.end_session(&mut out, "s");
        assert_eq!(told(&out), [(11, "session:s", State::Done)]);
        assert_eq!(out[0].header().title, "Session ended");
    }

    // The harness's message can repeat the answer to a secret question (D-056). The event that
    // ends one is still made, without it, however the driver came by the message.
    #[test]
    fn a_secret_question_that_ends_keeps_no_native_message() {
        let asked = Asked {
            id: "q0".into(),
            header: None,
            text: "The passphrase?".into(),
            options: Vec::new(),
            multiple: false,
            allow_text: true,
            secret: true,
        };
        let question = Question::new(AnswerVia::Request, None, vec![asked]).expect("a question");
        let (mut items, mut out) = (Items::default(), Vec::new());
        for state in [State::Waiting, State::Cancelled] {
            let (body, native) = (Body::Question(question.clone()), Native::new("asked", "{}"));
            items.emit(&mut out, header("s", "q", state), body, native);
        }
        assert_eq!(
            told(&out),
            [(1, "q", State::Waiting), (2, "q", State::Cancelled)]
        );
        assert!(out[0].native().is_some());
        assert!(out[1].native().is_none());
    }
}
