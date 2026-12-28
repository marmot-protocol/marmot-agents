//! The simulated world behaves as the harness and MDK it stands for, so the oracles judge what a
//! real run would show. Each test is a world driven by hand, as the core would drive it; each
//! names what the world did before review round 2 and the faulty run that let pass.

use marmot_agent::carrier::{self, Asked, Item};
use marmot_agent_driver::{
    Action, Chat, ChatId, Control, MessageId, Next, Person, PersonId, Prompt, RequestId,
};
use marmot_agent_events::body::{Approval, Body, Choice, Effect, Notice, NoticeKind};
use marmot_agent_events::{AgentEvent, Header, State};
use marmot_agent_sim::oracle;
use marmot_agent_sim::world::{Decision, Handed, Landing, Move, World};
use marmot_agent_sim::{Posted, What};
use std::time::Duration;

/// Runs `test` on a paused clock, as a run does.
fn paused(test: impl AsyncFnOnce()) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a runtime")
        .block_on(test());
}

/// A world with one chat the agent joined, `posted` posted and stored, and a harness running.
fn world(posted: &[What]) -> World {
    let posted: Vec<Posted> = (posted.iter())
        .map(|&what| Posted { chat: 0, what })
        .collect();
    let mut world = World::new(1, posted.clone(), true);
    world.invite(0);
    world.accepted(0);
    for msg in 0..posted.len() {
        world.store(msg);
    }
    let (_, events) = world.new_life();
    // Kept open for the run: the harness's events go nowhere.
    std::mem::forget(events);
    world
}

fn owner() -> Person {
    Person {
        id: PersonId("p-1".into()),
        name: "Owner".into(),
    }
}

fn chat() -> Chat {
    Chat {
        id: ChatId("c-1".into()),
        group: false,
        name: None,
        folder: None,
    }
}

/// The message `text`, `p` and its number, which names `session`.
fn prompt(text: &str, session: Option<&str>) -> Prompt {
    Prompt {
        message: MessageId("m-1".into()),
        text: text.into(),
        chat: chat(),
        sender: owner(),
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        session: session.map(Into::into),
        owners_chat: true,
    }
}

fn control(request: &str, action: Action) -> Control {
    Control {
        request: RequestId(request.into()),
        by: owner(),
        action,
    }
}

fn new_session(request: &str, session: Option<&str>) -> Control {
    let (chat, session) = (chat(), session.map(Into::into));
    control(request, Action::NewSession { chat, session })
}

/// The core reads request message `msg` and hands the harness what it became, as
/// `Core::handle` does: the harness meets `request`.
fn hand(world: &mut World, msg: usize, request: Handed<'_>) -> Decision {
    world.reading = Some(msg);
    world.handed(world.harness.life, request)
}

fn event(world: &World, msg: usize) -> marmot_agent::EventKey {
    world.msgs[msg].as_ref().expect("posted").event.clone()
}

fn header(item: &str, state: State) -> Header {
    Header {
        harness: "sim".into(),
        session: None,
        turn: None,
        subagent: None,
        item: item.into(),
        seq: 1,
        state,
        title: item.into(),
        text: String::new(),
    }
}

// The old harness noted a request as taken, and acted on it, when it was delivered, even under a
// `Slow` move: it could show the effect before the driver answered the core, and the oracle
// counted the `no_effect` window from the delivery. A core whose net fired 125 s after a setting
// was delivered, 95 s after the driver acknowledged it, while the harness showed its effect at
// 125 s, passed S1.
#[test]
fn the_net_window_starts_when_the_driver_acknowledges() {
    paused(async || {
        let mut w = world(&[What::Prompt { approval: false }, What::Set]);
        w.harness
            .sessions_started
            .push(("c-1".into(), "s1-1".into()));
        w.harness.moves.push_back(Move::Slow(30_000));
        // Message 1 is a setting whose effect the agent's words show (its number is 1 in 3).
        let set = control(
            "r-1",
            Action::Set {
                session: "s1-1".into(),
                setting: "mode".into(),
                value: "v1".into(),
            },
        );
        let Decision::Later(ms, take) = hand(&mut w, 1, Handed::Control(&set)) else {
            panic!("a slow move holds the request");
        };
        assert_eq!(ms, 30_000);
        // Not yet taken: the harness has nothing of it to show.
        w.emit(0, false);
        assert!(w.harness.emissions.is_empty());
        assert!(w.harness.requests.is_empty());
        tokio::time::advance(Duration::from_millis(ms)).await;
        assert!(w.take(w.harness.life, Handed::Control(&set), take).is_ok());
        tokio::time::advance(Duration::from_secs(95)).await;
        w.emit(0, false);
        assert_eq!(w.harness.emissions.len(), 1, "the setting's effect");
        // The core's net settles it now, before its time from the acknowledgement.
        let net = Item {
            event: AgentEvent::new(
                header("core-1", State::Done),
                Body::Notice(Notice {
                    kind: NoticeKind::Refused,
                    duration_ms: None,
                    reason: Some("no_effect".into()),
                    liveness: None,
                }),
                None,
            )
            .expect("no secret"),
            version: 1,
            first: None,
            started_by: None,
            settles: vec![event(&w, 1)],
            thread: None,
        };
        let out = carrier::item(&net).expect("fits");
        let row = w.store_sent(0, out.kind, out.content, out.tags, None);
        w.keep(row);
        let failure = oracle::safety(&w).map(|f| f.property);
        assert_eq!(failure, Some("S1".into()));
    });
}

// The old harness left an interrupt's and a new session's message unknown, so S10 skipped them:
// a core that handed the harness the same new session twice passed.
#[test]
fn a_control_handed_twice_fails_s10() {
    paused(async || {
        let mut w = world(&[What::NewSession]);
        let first = new_session("r-1", None);
        assert!(matches!(
            hand(&mut w, 0, Handed::Control(&first)),
            Decision::Now(Ok(()))
        ));
        assert_eq!(oracle::safety(&w), None);
        let again = new_session("r-2", None);
        let _ = hand(&mut w, 0, Handed::Control(&again));
        let failure = oracle::safety(&w).map(|f| f.property);
        assert_eq!(failure, Some("S10".into()));
    });
}

// The harness can take a while to get ready for a chat (#466). A core that hands a message or a
// control over all the same would hold up every chat with a real driver, so it fails S11. A Stop
// waits for nothing.
#[test]
fn what_is_handed_over_before_the_harness_is_ready_fails_s11() {
    paused(async || {
        let (prompt, new) = (prompt("p0", None), new_session("r-1", None));
        let stop = Action::Interrupt {
            turn: "t1-1".into(),
            subagent: None,
        };
        for (request, early) in [
            (Handed::Prompt(&prompt), true),
            (Handed::Control(&new), true),
            (Handed::Control(&control("r-2", stop)), false),
        ] {
            let mut w = world(&[What::Prompt { approval: false }]);
            w.harness.unready.push_back(1_000);
            assert_eq!(w.ready(Next::Prompt(&prompt)), Err(Some(1_000)));
            let _ = hand(&mut w, 0, request);
            let failure = oracle::safety(&w).map(|f| f.property);
            assert_eq!(failure, early.then(|| "S11".to_string()));
        }
    });
}

// The harness opens a session for a message that waits, and shows it. Like Codex, it has forgotten
// it in its next life when no turn began there. A core that names it then would leave the chat
// refused for good with a real one (#470), so it fails S12, also when the driver took the message:
// it can say so of one that no turn begins for, or that goes to another session without a word.
#[test]
fn naming_a_session_that_never_had_a_turn_fails_s12() {
    paused(async || {
        for (went, kept) in [
            ("waits", false),
            ("is cut off as the core stops", false),
            ("is taken", false),
            ("gets a turn in another session", false),
            ("gets a turn", true),
        ] {
            let message = What::Prompt { approval: false };
            let mut w = world(&[What::NewSession, message, message]);
            w.harness.unready.push_back(1_000);
            let first = prompt("p1", None);
            assert_eq!(w.ready(Next::Prompt(&first)), Err(Some(1_000)));
            let opened = w.harness.emissions[0].item.clone();
            if went != "waits" {
                w.harness.waiting.clear();
                if went == "gets a turn in another session" {
                    w.harness.moves.push_back(Move::Ignore);
                    let _ = hand(&mut w, 0, Handed::Control(&new_session("r-1", None)));
                }
                w.harness.moves.push_back(Move::Slow(200));
                let life = w.harness.life;
                let Decision::Later(_, take) = hand(&mut w, 1, Handed::Prompt(&first)) else {
                    panic!("a slow move holds the message");
                };
                if went != "is cut off as the core stops" {
                    assert_eq!(w.take(life, Handed::Prompt(&first), take), Ok(()));
                }
                if went.starts_with("gets a turn") {
                    while !w
                        .harness
                        .emissions
                        .iter()
                        .any(|e| e.item.starts_with("turn-"))
                    {
                        w.emit(0, false);
                    }
                }
            }
            let _events = w.new_life();
            let next = prompt("p2", opened.strip_prefix("sess-"));
            let _ = hand(&mut w, 2, Handed::Prompt(&next));
            let failure = oracle::safety(&w).map(|f| f.property);
            assert_eq!(
                failure,
                (!kept).then(|| "S12".to_string()),
                "one that {went}"
            );
        }
    });
}

// The old harness chose the session a new session ends when it took the request: two taken before
// either showed its effect both ended the first session, and the second replaced the session the
// first started without ending it.
#[test]
fn a_second_new_session_ends_the_one_the_first_started() {
    paused(async || {
        let mut w = world(&[What::NewSession, What::NewSession]);
        let _ = hand(&mut w, 0, Handed::Control(&new_session("r-1", Some("s0"))));
        let _ = hand(&mut w, 1, Handed::Control(&new_session("r-2", Some("s0"))));
        w.emit(0, false);
        w.emit(0, false);
        let shown: Vec<(String, State)> = (w.harness.emissions.iter())
            .map(|e| (e.item.clone(), e.state))
            .collect();
        let started = shown[1].0.clone();
        assert_eq!(shown[0], ("sess-s0".to_string(), State::Done));
        assert_eq!(shown[1].1, State::Running);
        assert_eq!(shown[2], (started, State::Done), "{shown:?}");
        assert_eq!(shown[3].1, State::Running);
        assert_eq!(shown.len(), 4);
    });
}

// The old person answered with `allow-N`, a choice the approval does not offer (D-028), which the
// harness read its message from.
#[test]
fn an_answer_chooses_what_the_approval_offers() {
    paused(async || {
        let w = world(&[What::Answer]);
        let m = w.msgs[0].as_ref().expect("posted");
        let asked = carrier::read_request(&w.agent, &m.tags).map(|(_, asked)| asked);
        assert!(
            matches!(&asked, Some(Ok(Asked::Choice { choice })) if choice == "allow"),
            "{asked:?}"
        );
    });
}

// The old person read the chat without the sends due to land by then, when no core had looked
// since: an answer posted after an approval landed named no target.
#[test]
fn an_answer_sees_an_approval_that_landed_while_no_core_looked() {
    paused(async || {
        let mut w = world(&[What::Prompt { approval: true }]);
        w.posted.push(Posted {
            chat: 0,
            what: What::Answer,
        });
        w.msgs.push(None);
        let approval = Item {
            event: AgentEvent::new(
                header("appr-t1-2", State::Waiting),
                Body::Approval(Approval {
                    subject: None,
                    choices: vec![Choice {
                        id: "allow".into(),
                        label: "Allow".into(),
                        effect: Effect::Allow,
                    }],
                    answer: None,
                }),
                None,
            )
            .expect("no secret"),
            version: 1,
            first: None,
            started_by: None,
            settles: Vec::new(),
            thread: None,
        };
        let out = carrier::item(&approval).expect("fits");
        let row = w.store_sent(0, out.kind, out.content, out.tags, None);
        let landed = row.event.clone();
        let at = tokio::time::Instant::now() + Duration::from_secs(10);
        w.landings.push(Landing { at, row });
        tokio::time::advance(Duration::from_secs(20)).await;
        // The person posts the answer now.
        let tags = w.post(1).expect("posted").tags.clone();
        let target = carrier::read_request(&w.agent, &tags).and_then(|(t, _)| t);
        assert_eq!(target, Some(landed));
    });
}

// The simulated MDK takes only an item MDK reads, as MDK checks one it is sent: a version with no
// place in its session (`seq` 0, which the core's own notices once carried) is refused, and S3
// fails on it, where the simulator used to store whatever the core sent.
#[test]
fn an_item_mdk_cannot_read_is_refused_and_fails_s3() {
    use marmot_agent::marmot::{SendFailed, Side};
    use marmot_agent::{Sending, Token};
    use marmot_agent_sim::side::SimSide;
    paused(async || {
        let w = world(&[What::Prompt { approval: false }]);
        let group = w.chats[0].group.clone();
        let agent = w.agent.clone();
        let side = SimSide {
            world: std::sync::Arc::new(std::sync::Mutex::new(w)),
            notify: Default::default(),
            agent,
        };
        let notice = |seq| {
            let header = Header {
                seq,
                ..header("core-1", State::Done)
            };
            let body = Body::Notice(Notice {
                kind: NoticeKind::Refused,
                duration_ms: None,
                reason: Some("not_allowed".into()),
                liveness: None,
            });
            Sending::Item {
                key: "notice/core-1".into(),
                item: Box::new(Item {
                    event: AgentEvent::new(header, body, None).expect("no secret"),
                    version: 1,
                    first: None,
                    started_by: None,
                    settles: Vec::new(),
                    thread: None,
                }),
            }
        };
        let token = |mdk: &str| Token {
            send: mdk.into(),
            mdk: mdk.into(),
            edits: None,
            tried_at: None,
        };
        assert!(side.send(&group, &notice(1), &token("a")).await.is_ok());
        assert!(oracle::safety(&side.world.lock().expect("not poisoned")).is_none());
        let refused = side.send(&group, &notice(0), &token("b")).await;
        assert_eq!(refused, Err(SendFailed::Refused { gone: false }));
        let world = side.world.lock().expect("not poisoned");
        let failure = oracle::safety(&world).expect("a failure");
        assert_eq!(failure.property, "S3");
    });
}

/// An approval, as the agent sends it: version `version` of item `item`, in `state`.
fn approval(
    item: &str,
    state: State,
    version: u64,
    first: Option<&marmot_agent::EventKey>,
) -> Item {
    Item {
        event: AgentEvent::new(
            header(item, state),
            Body::Approval(Approval {
                subject: None,
                choices: vec![Choice {
                    id: "allow".into(),
                    label: "Allow".into(),
                    effect: Effect::Allow,
                }],
                answer: None,
            }),
            None,
        )
        .expect("no secret"),
        version,
        first: first.cloned(),
        started_by: None,
        settles: Vec::new(),
        thread: None,
    }
}

// The old person answered the latest approval whose latest version they saw, waiting or not:
// once later versions were read as items, an approval that stopped waiting after another began
// to was answered, which the harness refused as no longer waiting.
#[test]
fn an_answer_is_for_the_latest_approval_still_waiting() {
    paused(async || {
        let mut w = world(&[]);
        let sent = |w: &mut World, item: &Item| {
            let out = carrier::item(item).expect("fits");
            let edits = out.edits().map(marmot_agent::EventKey::from);
            let row = w.store_sent(0, out.kind, out.content, out.tags, edits);
            w.keep(row)
        };
        let a = sent(&mut w, &approval("appr-a", State::Waiting, 1, None));
        let b = sent(&mut w, &approval("appr-b", State::Waiting, 1, None));
        sent(&mut w, &approval("appr-a", State::Cancelled, 2, Some(&a)));
        w.posted.push(Posted {
            chat: 0,
            what: What::Answer,
        });
        w.msgs.push(None);
        let tags = w.post(0).expect("posted").tags.clone();
        let target = carrier::read_request(&w.agent, &tags).and_then(|(t, _)| t);
        assert_eq!(target, Some(b));
    });
}

// The old MDK edited the event an edit's `e` tag named. MDK edits the event the edit's original
// token went under, and places the `e` tag itself: a core that named the token of another item's
// first event edited that item in MDK, while the simulator stored a right edit and S3 passed.
#[test]
fn an_edit_edits_what_its_original_token_went_under() {
    use marmot_agent::marmot::Side;
    use marmot_agent::{Sending, Token};
    use marmot_agent_sim::side::SimSide;
    paused(async || {
        let w = world(&[]);
        let group = w.chats[0].group.clone();
        let agent = w.agent.clone();
        let side = SimSide {
            world: std::sync::Arc::new(std::sync::Mutex::new(w)),
            notify: Default::default(),
            agent,
        };
        let token = |mdk: &str, edits: Option<&str>| Token {
            send: mdk.into(),
            mdk: mdk.into(),
            edits: edits.map(Into::into),
            tried_at: None,
        };
        let send = async |item: Item, token: Token| {
            let key = format!("{}/{}", item.event.header().item.as_str(), item.version);
            let what = Sending::Item {
                key,
                item: Box::new(item),
            };
            side.send(&group, &what, &token).await.expect("sent")
        };
        let a = send(
            approval("appr-a", State::Waiting, 1, None),
            token("a", None),
        )
        .await;
        send(
            approval("appr-b", State::Waiting, 1, None),
            token("b", None),
        )
        .await;
        let edit = approval("appr-a", State::Waiting, 2, Some(&a));
        send(edit, token("a2", Some("a"))).await;
        assert!(oracle::safety(&side.world.lock().expect("not poisoned")).is_none());
        // Version 3 of A, under B's token.
        let edit = approval("appr-a", State::Cancelled, 3, Some(&a));
        send(edit, token("a3", Some("b"))).await;
        let world = side.world.lock().expect("not poisoned");
        let failure = oracle::safety(&world).expect("a failure");
        assert_eq!(failure.property, "S3", "{failure:?}");
    });
}

// A send that MDK still has queued is in the chat at once, so a person can answer it before the core
// learns that it went out (#534). Until its time is over, its event is the answer to each try and to
// the core's question. It goes out once.
#[test]
fn a_send_still_queued_is_shown_and_named_by_its_event() {
    use marmot_agent::marmot::{Outcome as Became, SendFailed, Side};
    use marmot_agent::{Sending, Token};
    use marmot_agent_sim::Outcome;
    use marmot_agent_sim::side::SimSide;
    paused(async || {
        let mut w = world(&[]);
        w.posted.push(Posted {
            chat: 0,
            what: What::Answer,
        });
        w.msgs.push(None);
        w.outcomes.push_back(Outcome::Pending { ms: 2_000 });
        let group = w.chats[0].group.clone();
        let agent = w.agent.clone();
        let side = SimSide {
            world: std::sync::Arc::new(std::sync::Mutex::new(w)),
            notify: Default::default(),
            agent,
        };
        let what = Sending::Item {
            key: "appr-a".into(),
            item: Box::new(approval("appr-a", State::Waiting, 1, None)),
        };
        let token = Token {
            send: "a".into(),
            mdk: "a".into(),
            edits: None,
            tried_at: None,
        };
        let first = side.send(&group, &what, &token).await;
        let answer = (side.world.lock().expect("not poisoned"))
            .post(0)
            .expect("posted")
            .tags
            .clone();
        let named = carrier::read_request(&side.agent, &answer).and_then(|(item, _)| item);
        let event = named.expect("the chat shows the approval");
        let queued = Err(SendFailed::Pending(event.clone()));
        let became = || side.outcome(&group, &token);
        assert_eq!(first, queued);
        tokio::time::advance(Duration::from_millis(1_999)).await;
        assert_eq!(side.send(&group, &what, &token).await, queued);
        assert_eq!(became(), Ok(Became::Queued(event.clone())));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(became(), Ok(Became::Went(event.clone())));
        assert_eq!(side.send(&group, &what, &token).await, Ok(event));
        let world = side.world.lock().expect("not poisoned");
        assert_eq!(world.rows.iter().filter(|r| r.from_agent).count(), 1);
    });
}

// A Stop that names an item names the latest that runs, as the chat last saw it: one that ended
// would be refused with nothing to do, whatever the core knows of it.
#[test]
fn a_stop_names_the_latest_item_that_runs() {
    paused(async || {
        let mut w = world(&[]);
        let mut sent = |state, version, id: &str, first: Option<&marmot_agent::EventKey>| {
            let turn = Body::Turn(marmot_agent_events::body::Turn {
                started_by: marmot_agent_events::body::StartedBy::User,
                duration_ms: None,
                usage: None,
            });
            let item = Item {
                event: AgentEvent::new(header(id, state), turn, None).expect("no secret"),
                ..approval(id, state, version, first)
            };
            let out = carrier::item(&item).expect("fits");
            let edits = out.edits().map(marmot_agent::EventKey::from);
            let row = w.store_sent(0, out.kind, out.content, out.tags, edits);
            w.keep(row)
        };
        let a = sent(State::Running, 1, "turn-a", None);
        let b = sent(State::Running, 1, "turn-b", None);
        sent(State::Done, 2, "turn-b", Some(&b));
        w.posted.push(Posted {
            chat: 0,
            what: What::Interrupt { item: true },
        });
        w.msgs.push(None);
        let tags = w.post(0).expect("posted").tags.clone();
        let target = carrier::read_request(&w.agent, &tags).and_then(|(t, _)| t);
        assert_eq!(target, Some(a));
    });
}
