//! What the core takes for granted of its Marmot side, as one set of checks over any [`Side`]. The
//! real one, on MDK's test relay, and the stand-in run it in `tests/marmot.rs`, and the simulator's
//! runs it in its `tests/side.rs`: so none of them drifts from what MDK does.

use marmot_agent::carrier::{Asked, Item};
use marmot_agent::marmot::{Incoming, Message, Outcome, SendFailed, Side};
use marmot_agent::{EventKey, GroupKey, HeardReaction, PubKey, Sending, Token, Where};
use marmot_agent_events::body::{Body, StartedBy, Turn};
use marmot_agent_events::{AgentEvent, Header, State};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A side whose agent is in no chat yet, and what a person does around it.
pub trait Scene {
    type Side: Side;

    fn side(&self) -> Self::Side;

    /// The person.
    fn person(&self) -> PubKey;

    /// Invites the agent to two new chats with nobody else in them. Gives them once both
    /// invitations wait.
    async fn invite_twice(&self) -> [GroupKey; 2];

    /// Writes `text` to a chat the agent is in, and waits until the agent's side has stored it.
    async fn write(&self, group: &GroupKey, text: &str);

    /// Asks for a new session there, and waits for the same.
    async fn ask(&self, group: &GroupKey);

    /// Reacts there with `emoji` to what the agent sent as `target`, and waits for the same, unless
    /// nobody reacts on this side.
    async fn react(&self, group: &GroupKey, target: &EventKey, emoji: &str) -> bool;

    /// The event that `edit` names, which the agent sent there, once it is out.
    async fn edited(&self, group: &GroupKey, edit: &EventKey) -> EventKey;

    /// Has what the agent sent there as `event` disappear, unless nothing can on this side.
    async fn disappear(&self, group: &GroupKey, event: &EventKey) -> bool;
}

pub async fn keeps_the_rules(scene: &impl Scene) {
    let group = joins_what_it_accepts(scene).await;
    reads_in_order(scene, &group).await;
    sends_once(scene, &group).await;
    hears_reactions(scene, &group).await;
    knows_no_other_group(&scene.side()).await;
}

/// An invitation waits until it is decided. The agent is in the chat once it accepted, and not
/// when it declined. A decline can be given up: the side lets it be, or goes through with it if it
/// had begun.
async fn joins_what_it_accepts(scene: &impl Scene) -> GroupKey {
    let (side, person) = (scene.side(), scene.person());
    let [group, declined] = scene.invite_twice().await;
    for (group, accept) in [(&group, true), (&declined, false)] {
        let invited = (group.clone(), Some(person.clone()));
        let waits = || side.invitations().unwrap().contains(&invited);
        let joined = || side.groups().unwrap().contains(group);
        assert!(waits() && !joined());
        assert_eq!(side.has_sent(group), Ok(false));
        decide(&side, group, accept).await;
        assert!(!waits());
        assert_eq!(joined(), accept);
    }
    let sorted = |mut people: Vec<PubKey>| {
        people.sort();
        people
    };
    let both = Some(sorted(vec![side.agent().clone(), person]));
    assert_eq!(side.two_people(&group).unwrap().map(sorted), both);
    assert_eq!(side.members(&group).await.unwrap().map(sorted), both);
    group
}

/// What others sent is read page by page in the order it was stored, and each is told for what it
/// is.
async fn reads_in_order(scene: &impl Scene, group: &GroupKey) {
    let (side, person) = (scene.side(), scene.person());
    scene.write(group, "first").await;
    scene.ask(group).await;
    scene.write(group, "last").await;
    let page = side.stored(group, i64::MIN, 2).unwrap();
    let rest = side.stored(group, page.last.unwrap(), 2).unwrap();
    assert!(page.more && !rest.more);
    let after = side.stored(group, rest.last.unwrap(), 2).unwrap();
    assert!(after.last.is_none() && !after.more);
    let read = [page.messages, rest.messages].concat();
    let [first, asked, last] = <[Message; 3]>::try_from(read).expect("each once");
    assert!(None < first.order && first.order < asked.order && asked.order < last.order);
    assert_eq!((page.last, rest.last), (asked.order, last.order));
    assert_eq!((&*first.content, &*last.content), ("first", "last"));

    let here = Where {
        group: group.clone(),
        name: None,
        direct: true,
        members: 2,
    };
    let Ok(Some(Incoming::Heard(heard))) = side.incoming(first.clone()).await else {
        panic!("a message is heard");
    };
    assert!(heard.chat == here && heard.author == person && heard.event == first.event);
    assert_eq!(heard.text, "first");
    let Ok(Some(Incoming::Asked(request))) = side.incoming(asked).await else {
        panic!("a control is a request");
    };
    assert!(request.chat == here && request.author == person);
    assert!(request.target.is_none() && request.asked == Ok(Asked::NewSession));
    let nothing = [
        Message {
            sender: side.agent().clone(),
            ..first.clone()
        },
        Message {
            group: unknown(),
            ..first
        },
    ];
    for message in nothing {
        assert!(matches!(side.incoming(message).await, Ok(None)));
    }
}

/// A send becomes one event, however often it is tried under its token, and an edit goes by the
/// token of what it edits, whatever event it names.
async fn sends_once(scene: &impl Scene, group: &GroupKey) {
    let side = scene.side();
    assert_eq!(side.has_sent(group), Ok(false), "only others have");
    let end = || side.stored(group, i64::MIN, 100).unwrap().last;
    let mut sent: Vec<(Sending, Token, EventKey)> = Vec::new();
    let mut goes = async |what: Sending, token: Token| {
        assert_eq!(side.outcome(group, &token), Ok(Outcome::NotTaken));
        let before = end().unwrap();
        let event = send(&side, group, &what, &token).await.unwrap();
        assert!(sent.iter().all(|(_, _, other)| *other != event));
        let went = Outcome::Went(event.clone());
        assert_eq!(side.outcome(group, &token), Ok(went));
        let page = side.stored(group, before, 100).unwrap();
        assert!(page.last.is_some(), "it has a place among what is stored");
        assert!(page.messages.is_empty(), "and is no message to the agent");
        sent.push((what, token, event.clone()));
        event
    };
    let said = goes(words("words", None), token("said", None)).await;
    assert_eq!(side.has_sent(group), Ok(true));
    let shown = goes(item(1, None), token("shown", None)).await;
    // Each edit names the other's event.
    let edit = goes(words("others", Some(&shown)), token("said 2", Some("said"))).await;
    assert_eq!(scene.edited(group, &edit).await, said);
    let edit = goes(item(2, Some(&said)), token("shown 2", Some("shown"))).await;
    assert_eq!(scene.edited(group, &edit).await, shown);

    // MDK dates an event in whole seconds, and the same event made anew in this one would not show.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let refused = Err(SendFailed::Refused { gone: false });
    let before = end();
    for (what, token, event) in &sent {
        let again = send(&side, group, what, token).await;
        assert_eq!(again, Ok(event.clone()), "the same event");
        let other = send(&side, group, &words("something else", None), token).await;
        assert_eq!(other, refused, "a token is for one send");
    }
    let (edit, once, _) = &sent[2];
    for original in ["shown", "never used"] {
        let elsewhere = Token {
            edits: Some(original.into()),
            ..once.clone()
        };
        let other = send(&side, group, edit, &elsewhere).await;
        assert_eq!(other, refused, "and an edit's is for one event");
    }
    assert_eq!(end(), before, "nothing went out again");
    let unreadable = send(&side, group, &item(0, None), &token("unreadable", None)).await;
    assert_eq!(unreadable, refused);
    let has_no_first = async |token: Token| {
        let lost = send(&side, group, &item(3, Some(&said)), &token).await;
        assert_eq!(lost, Err(SendFailed::FirstGone));
        assert_eq!(side.outcome(group, &token), Ok(Outcome::NotTaken));
    };
    has_no_first(token("no first", Some("never used"))).await;

    if scene.disappear(group, &shown).await {
        has_no_first(token("shown 3", Some("shown"))).await;
        // Its token went with it, so whether it had gone out cannot be told any more.
        let (what, token, _) = &sent[1];
        let long_ago = Token {
            tried_at: Some(1),
            ..token.clone()
        };
        let again = send(&side, group, what, &long_ago).await;
        assert_eq!(again, Err(SendFailed::Forgotten));
        assert_eq!(side.outcome(group, &long_ago), Ok(Outcome::Forgotten));
    }
}

/// A reaction to the agent's words is told for what it is, and shown with them as they are then. One
/// to an item of the agent's is nothing to it (D-237).
async fn hears_reactions(scene: &impl Scene, group: &GroupKey) {
    let (side, person) = (scene.side(), scene.person());
    let sent = async |what: Sending, token: Token| {
        let sent = send(&side, group, &what, &token).await;
        sent.expect("it goes out")
    };
    let shown = sent(item(1, None), token("reacted 1", None)).await;
    let said = sent(words("before", None), token("reacted 2", None)).await;
    let before = side.stored(group, i64::MIN, 100).unwrap().last.unwrap();
    for target in [&shown, &said] {
        if !scene.react(group, target, "👍").await {
            return;
        }
    }
    let read = side.stored(group, before, 100).unwrap().messages;
    let [to_item, to_words] = <[Message; 2]>::try_from(read).expect("each once");
    let event = to_words.event.clone();
    assert!(matches!(side.incoming(to_item).await, Ok(None)));
    let Ok(Some(Incoming::Reacted(author, held))) = side.incoming(to_words).await else {
        panic!("a reaction to the agent's words is one");
    };
    assert!(author == person && held.event == event && held.target == said);

    let edit = words("after", Some(&said));
    sent(edit, token("reacted 3", Some("reacted 2"))).await;
    let shown = side.reactions(group, &[held]).unwrap();
    let [reaction] = <[HeardReaction; 1]>::try_from(shown).ok().expect("one");
    assert!(reaction.author == person);
    assert_eq!((&*reaction.emoji, &*reaction.text), ("👍", "after"));
}

/// A group the side does not have takes nothing and holds nothing, whatever went to another group
/// under the same token.
async fn knows_no_other_group(side: &impl Side) {
    // What the chat of the checks above was sent first.
    let (said, token) = (words("words", None), token("said", None));
    let group = unknown();
    let lost = send(side, &group, &said, &token).await;
    assert_eq!(lost, Err(SendFailed::Refused { gone: false }));
    assert_eq!(side.outcome(&group, &token), Ok(Outcome::NotTaken));
    let page = side.stored(&group, i64::MIN, 2).unwrap();
    assert!(page.messages.is_empty() && page.last.is_none() && !page.more);
    assert_eq!(side.has_sent(&group), Ok(false));
    assert_eq!(side.two_people(&group), Ok(None));
    assert_eq!(side.members(&group).await, Ok(None));
}

/// Decides on an invitation as the core does, which asks again while the side is busy, for up to
/// 30 seconds. A decline that takes long it gives up, here the first one at once, and it asks again
/// if the invitation still waits.
async fn decide(side: &impl Side, group: &GroupKey, accept: bool) {
    if !accept {
        let _ = tokio::time::timeout(Duration::ZERO, side.decide(group, false)).await;
    }
    for _ in 0..300 {
        let waits = (side.invitations().unwrap().iter()).any(|(g, _)| g == group);
        if !waits || side.decide(group, accept).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("MDK was busy for 30 seconds");
}

/// Sends as the core does, which tries again while the side keeps the send queued, for up to 30
/// seconds.
pub async fn send(
    side: &impl Side,
    group: &GroupKey,
    what: &Sending,
    token: &Token,
) -> Result<EventKey, SendFailed> {
    for _ in 0..3000 {
        match side.send(group, what, token).await {
            Err(SendFailed::Pending(_)) => tokio::time::sleep(Duration::from_millis(10)).await,
            done => return done,
        }
    }
    panic!("MDK kept the send queued for 30 seconds");
}

fn unknown() -> GroupKey {
    GroupKey("ab".repeat(16))
}

/// A token first tried now.
pub fn token(name: &str, edits: Option<&str>) -> Token {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    Token {
        send: name.into(),
        mdk: name.into(),
        edits: edits.map(Into::into),
        tried_at: Some(now.as_secs()),
    }
}

/// What the agent says, or what the words it sent as `edit` say from now on.
pub fn words(text: &str, edit: Option<&EventKey>) -> Sending {
    Sending::Words {
        key: "words".into(),
        text: text.into(),
        turn: None,
        remark: false,
        edit: edit.cloned(),
        settles: Vec::new(),
        thread: None,
    }
}

/// Version `n` of an item, whose first is numbered 1: MDK reads none numbered 0.
fn item(n: u64, first: Option<&EventKey>) -> Sending {
    let header = Header {
        harness: "rules".into(),
        session: Some("s1".into()),
        turn: Some("t1".into()),
        subagent: None,
        item: "t1".into(),
        seq: n,
        state: State::Running,
        title: "Turn".into(),
        text: format!("version {n}"),
    };
    let body = Body::Turn(Turn {
        started_by: StartedBy::User,
        duration_ms: None,
        usage: None,
    });
    Sending::Item {
        key: "t1".into(),
        item: Box::new(Item {
            event: AgentEvent::new(header, body, None).unwrap(),
            version: n,
            first: first.cloned(),
            started_by: None,
            settles: Vec::new(),
            thread: None,
        }),
    }
}
