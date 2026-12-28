//! A harness does not end a turn that it was told to stop, and only a restart does. The chat is told
//! so after a while, and then a second Stop from the owner restarts the harness, which ends its turns
//! in every chat (D-247).
//!
//! MDK is a stand-in here, on a paused clock.

mod common;

use common::Running;
use common::driver::{Handed, Takes, plain, scripted, turn};
use common::mdk::{Mdk, config, group, owner, someone};
use common::state_file::store_in;
use marmot_agent::carrier::Asked;
use marmot_agent::marmot::Live;
use marmot_agent::run::Core;
use marmot_agent::{EventKey, GroupKey, PubKey, Sending};
use marmot_agent_codex::{Codex, Setup};
use marmot_agent_conformance::fake::codex::{self, IGNORES_STOP};
use marmot_agent_conformance::fake::{Fake, Heard};
use marmot_agent_driver::{Capabilities, Driver, Emitted};
use marmot_agent_events::State;
use marmot_agent_events::body::{Body, Message};
use std::collections::BTreeMap;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::sleep;

/// A chat with somebody else in it, who may prompt the agent too. It is not sent the agent's full
/// activity.
fn shared() -> GroupKey {
    group(1)
}

/// The owner's own chat with the agent.
fn owners() -> GroupKey {
    group(2)
}

/// An agent in both chats, and what outlives its core.
struct Agent {
    mdk: Mdk,
    state: TempDir,
}

impl Agent {
    fn new() -> Self {
        let mdk = Mdk::new();
        mdk.joins(&shared(), &[owner(), someone()]);
        mdk.joins(&owners(), &[owner()]);
        let state = tempfile::tempdir().unwrap();
        Self { mdk, state }
    }

    /// Starts the core with `driver`, as the service does.
    fn start(&self, driver: impl Driver + 'static) -> Running {
        let settings = format!(
            "answers = \"every_message\"\nprompt = {{ people = [\"{}\"] }}\n",
            someone().as_str()
        );
        let store = store_in(self.state.path());
        let core = Core::new(self.mdk.clone(), driver, &config(&settings), store).unwrap();
        Running::of(core, self.mdk.subscribe(1))
    }

    /// The owner writes in `chat`, and the core has a second for it.
    async fn writes(&self, chat: &GroupKey, text: &str) {
        let message = self.mdk.owner_writes(chat, text, 1000);
        self.mdk.announce(Live::Message(message));
        sleep(Duration::from_secs(1)).await;
    }

    /// `person` sends a Stop in the shared chat, which names no item. Gives its event.
    fn stops(&self, person: &PubKey) -> EventKey {
        let stop = (self.mdk).asks(person, &shared(), None, &Asked::Interrupt, 1000);
        let event = stop.event.clone();
        self.mdk.announce(Live::Message(stop));
        event
    }

    /// The notices in `chat`, but for the agent's status: the title of each, and what it settles, in
    /// the order that was sent.
    fn notices(&self, chat: &GroupKey) -> Vec<(String, Vec<EventKey>)> {
        let sent = self.mdk.sent().into_iter().filter(|s| s.group == *chat);
        let notices = sent.filter_map(|sent| match sent.what {
            Sending::Item { item, .. } => match item.event.body() {
                Body::Notice(notice) if notice.liveness.is_none() => {
                    let mut settles = item.settles.clone();
                    settles.sort();
                    Some((item.event.header().title.clone(), settles))
                }
                _ => None,
            },
            Sending::Words { .. } => None,
        });
        notices.collect()
    }

    /// The state of each turn that `chat` shows, oldest first.
    fn turns(&self, chat: &GroupKey) -> Vec<State> {
        let mut turns = BTreeMap::new();
        for sent in self.mdk.sent().into_iter().filter(|s| s.group == *chat) {
            if let Sending::Item { item, .. } = sent.what
                && matches!(item.event.body(), Body::Turn(_))
            {
                let first = item.first.unwrap_or(sent.event);
                turns.insert(first.as_str().to_string(), item.event.header().state);
            }
        }
        turns.into_values().collect()
    }
}

/// The conformance suite's fake Codex, whose turn ignores a Stop if its prompt says so, and the
/// threads that it keeps when it is started again.
struct FakeCodex {
    fake: Fake,
    threads: codex::Shared,
}

impl FakeCodex {
    fn new() -> Self {
        Self {
            fake: Fake::new(),
            threads: codex::Shared::default(),
        }
    }

    /// Starts it, and gives the real driver that is connected to it.
    async fn start(&self) -> impl Driver + 'static {
        let (ours, its) = tokio::io::duplex(4096);
        let (reads, writes) = tokio::io::split(its);
        let process = codex::Codex::new(self.threads.clone());
        self.fake.serve(reads, writes, process, None);
        let (reads, writes) = tokio::io::split(ours);
        let driver = Codex::connect(reads, writes, Setup::new("/work/demo"));
        driver.await.unwrap()
    }

    /// What it has heard so far, in a few words each: the sessions by the order they were opened in.
    fn heard(&self) -> Vec<String> {
        let mut sessions: Vec<String> = Vec::new();
        let mut number = |session: &str| {
            let at = sessions.iter().position(|s| s == session);
            at.unwrap_or_else(|| {
                sessions.push(session.into());
                sessions.len() - 1
            })
        };
        let heard = self.fake.heard().into_iter().map(|heard| match heard {
            Heard::Opened {
                session, resumed, ..
            } => {
                let how = if resumed { "resumed" } else { "opened" };
                format!("{how} {}", number(&session))
            }
            Heard::Prompt { session, text, .. } => {
                let text = text.strip_prefix("Owner: ").unwrap_or(&text);
                format!("{text} in {}", number(&session))
            }
            Heard::Control { session, what } => {
                format!("{what} in {}", number(&session.unwrap_or_default()))
            }
            _ => "something else".into(),
        });
        heard.collect()
    }
}

// The whole of it, with the real Codex driver. Catches a warning that never comes, comes at once or
// comes twice for a double tap; a restart for a double tap, or for a Stop from anybody but the owner;
// a second Stop from the owner that does nothing, or waits for the core's next look at the clock; a
// chat that is not told why its turn ended; and a next message that does not find its session, or
// that an old one is sent with again.
#[tokio::test(start_paused = true)]
async fn the_owners_second_stop_restarts_a_codex_that_ignored_the_first() {
    let agent = Agent::new();
    let codex = FakeCodex::new();
    let core = agent.start(codex.start().await);
    let one = format!("one #sleep {IGNORES_STOP}");
    agent.writes(&shared(), &one).await;
    agent.writes(&owners(), "two #sleep").await;

    // A double tap, by somebody else. Nothing is said for a while.
    let taps = vec![agent.stops(&someone()), agent.stops(&someone())];
    sleep(Duration::from_secs(14)).await;
    assert_eq!(agent.notices(&shared()), []);
    sleep(Duration::from_secs(12)).await;
    let warned = |stops| ("Not stopped yet".to_string(), stops);
    assert_eq!(agent.notices(&shared()), [warned(taps.clone())]);

    // Theirs after that is one more first Stop.
    let third = vec![agent.stops(&someone())];
    sleep(Duration::from_secs(26)).await;
    let warnings = [warned(taps), warned(third)];
    assert_eq!(agent.notices(&shared()), warnings);
    assert_eq!(agent.notices(&owners()), []);
    assert_eq!(agent.turns(&shared()), [State::Running]);
    assert_eq!(agent.turns(&owners()), [State::Running]);

    let second = agent.stops(&owner());
    assert!(core.stops_within(2).await, "at once");
    assert!(core.ended().await.is_err(), "the service starts it again");
    let restarted = |stops| ("Restarted".to_string(), stops);
    assert_eq!(agent.notices(&shared())[2..], [restarted(vec![second])]);
    assert_eq!(agent.notices(&owners()), [restarted(vec![])]);
    assert_eq!(agent.turns(&shared()), [State::Cancelled]);
    assert_eq!(agent.turns(&owners()), [State::Cancelled]);

    let core = agent.start(codex.start().await);
    agent.writes(&shared(), "three").await;
    agent.writes(&owners(), "four").await;
    let heard = [
        "opened 0",
        &format!("{one} in 0"),
        "opened 1",
        "two #sleep in 1",
        "interrupt in 0",
        "resumed 0",
        "three in 0",
        "resumed 1",
        "four in 1",
    ];
    assert_eq!(codex.heard(), heard);
    core.stop().await;
}

// The owner asks for a new session right behind the second Stop. A driver that was given up can do
// nothing with that, so it waits for the next one. Catches a core that reads on, and tells the chat
// that it failed.
#[tokio::test(start_paused = true)]
async fn what_is_asked_behind_the_second_stop_waits_for_the_next_driver() {
    let agent = Agent::new();
    let codex = FakeCodex::new();
    let core = agent.start(codex.start().await);
    let one = format!("one #sleep {IGNORES_STOP}");
    agent.writes(&shared(), &one).await;
    agent.stops(&owner());
    sleep(Duration::from_secs(26)).await;

    agent.stops(&owner());
    let new = (agent.mdk).owner_asks(&shared(), None, &Asked::NewSession, 1000);
    agent.mdk.announce(Live::Message(new));
    assert!(core.ended().await.is_err(), "the service starts it again");
    assert_eq!(agent.notices(&shared()).len(), 2, "the warning and why");

    let core = agent.start(codex.start().await);
    agent.writes(&shared(), "two").await;
    let heard = [
        "opened 0",
        &format!("{one} in 0"),
        "interrupt in 0",
        "opened 1",
        "two in 1",
    ];
    assert_eq!(codex.heard(), heard);
    core.stop().await;
}

// A subagent works on after its turn and ignores the Stop, and then the owner starts a new session. The
// chat still shows the subagent at work, so the second Stop is for it. Catches one that finds nothing
// to stop, as the chat has left the subagent's session.
#[tokio::test(start_paused = true)]
async fn the_second_stop_reaches_a_subagent_of_a_session_that_the_chat_has_left() {
    let agent = Agent::new();
    let codex = FakeCodex::new();
    let core = agent.start(codex.start().await);
    let one = format!("one #outlive #sleep {IGNORES_STOP}");
    agent.writes(&shared(), &one).await;
    let first = agent.stops(&owner());
    sleep(Duration::from_secs(1)).await;
    let new = (agent.mdk).owner_asks(&shared(), None, &Asked::NewSession, 1000);
    agent.mdk.announce(Live::Message(new));
    sleep(Duration::from_secs(26)).await;
    let warned = ("Not stopped yet".to_string(), vec![first]);
    assert_eq!(agent.notices(&shared()), [warned]);

    let second = agent.stops(&owner());
    assert!(core.stops_within(2).await, "at once");
    assert!(core.ended().await.is_err(), "the service starts it again");
    let restarted = ("Restarted".to_string(), vec![second]);
    assert_eq!(agent.notices(&shared())[1..], [restarted]);
}

// The turn ends by itself just before the owner's second Stop, and the driver has its last words and
// its end by the time that the core hands it that Stop. Catches a core that restarts the harness
// before it has read all of that, and so ends the turn of another chat for nothing (D-156).
#[tokio::test(start_paused = true)]
async fn a_turn_that_has_ended_by_the_second_stop_costs_no_other_chat_its_own() {
    let agent = Agent::new();
    let stops = Capabilities {
        interrupt: true,
        ..plain()
    };
    let (driver, harness) = scripted("slow", stops);
    let (mut prompts, mut requests) = (Vec::new(), Vec::new());
    let driver = driver.restarts().takes(move |handed| {
        match handed {
            Handed::Prompt(prompt) => {
                prompts.push(prompt.clone());
                harness.say(prompt, prompts.len(), "turn", State::Running, turn(), "");
            }
            Handed::Control(control) => {
                requests.push(control.request.clone());
                if let ([prompt, _], [_, _]) = (prompts.as_slice(), requests.as_slice()) {
                    let words = Body::Message(Message::default());
                    harness.say(prompt, 1, "words", State::Done, words, "last words");
                    harness.emit(Emitted {
                        settles: requests.clone(),
                        ..harness.item(prompt, 1, "turn", State::Done, turn(), "")
                    });
                }
            }
            _ => {}
        }
        Takes::Now
    });
    let core = agent.start(driver);
    agent.writes(&shared(), "one").await;
    agent.writes(&owners(), "two").await;
    agent.stops(&owner());
    sleep(Duration::from_secs(26)).await;
    assert_eq!(agent.notices(&shared()).len(), 1, "the chat was told");

    agent.stops(&owner());
    sleep(Duration::from_secs(60)).await;
    assert_eq!(agent.turns(&shared()), [State::Done]);
    assert_eq!(agent.turns(&owners()), [State::Running]);
    let told = [
        agent.notices(&shared()).len(),
        agent.notices(&owners()).len(),
    ];
    assert_eq!(told, [1, 0], "nothing more is said");
    core.stop().await;
}
