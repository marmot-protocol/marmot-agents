//! The core end to end through MDK: a person and the agent, two accounts on MDK's test relay, and
//! the core's loop between the agent's account and a scripted stand-in for a harness. What the
//! person sees is read back from the person's own storage.

mod common;

use common::driver::{Script, echo, plain, scripted, turn};
use common::mdk::{self, Mdk};
use common::rules::{self, Scene};
use common::state_file::state_in;
use common::{World, eventually, found_within};
use marmot_agent::carrier::{self, Asked};
use marmot_agent::groups::Listed;
use marmot_agent::marmot::{Fault, Marmot};
use marmot_agent::{EventKey, FullActivity, GroupKey, PubKey, Sending};
use marmot_agent_events::State;
use marmot_agent_events::body::Body;
use marmot_app::{AppError, MarmotAppEvent};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// #139. MDK's publisher replaces the about, picture, NIP-05 and lightning address of the agent's
// profile with those of the profile it is given, so the core publishes the agent's name only over
// a profile it has read: when the read fails, finds no profile, or the publish fails, the profile
// on the relay stays as it was, and the core tries again later, publishing the name with the rest
// kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_that_cannot_be_read_is_not_published_over() {
    the_name_waits_out(Fault::ProfileFails).await;
}

// MDK's read says `None` when the relays hold no fresh profile, so that a caller does not publish
// a partial one over what it could not confirm: the core waits for a read that finds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_that_finds_no_profile_publishes_nothing_over_it() {
    the_name_waits_out(Fault::ProfileMissing).await;
}

// The read works and the publish fails: it is tried again later, from a new read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_whose_publish_failed_is_published_on_a_later_try() {
    the_name_waits_out(Fault::NameFails).await;
}

/// Publishes a full profile for the agent under another name, starts the core with `fault`
/// waiting for its first try, and checks that the relay shows that profile unchanged once the
/// fault is met, and the agent's name with the rest kept after a later try.
async fn the_name_waits_out(fault: Fault) {
    let world = World::new("name = \"Echo\"\n[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let before = marmot_app::UserProfileMetadata {
        name: Some("Old name".into()),
        about: Some("kept".into()),
        picture: Some("https://example.invalid/agent.png".into()),
        nip05: Some("agent@example.invalid".into()),
        lud16: Some("agent@example.invalid".into()),
        ..marmot_app::UserProfileMetadata::default()
    };
    world
        .runtime
        .publish_user_profile_using_account_relays(&world.marmot.label, before.clone())
        .await
        .unwrap();
    // A second on, so the core's profile is newer than this one.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    world.marmot.faults.push(fault);
    let core = world.start(echo(Arc::default()));
    // The first try meets the fault, and the next is 10 s later.
    eventually(|| world.marmot.faults.is_empty().then_some(())).await;
    let kept = agent_profile(&world).await;
    let as_published = marmot_app::UserProfileMetadata {
        created_at: 0,
        source_relays: Vec::new(),
        ..kept.clone()
    };
    assert_eq!(as_published, before, "nothing published over it");
    let mut profile = kept;
    for _ in 0..60 {
        if profile.name.as_deref() == Some("Echo") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        profile = agent_profile(&world).await;
    }
    assert_eq!(
        profile.name.as_deref(),
        Some("Echo"),
        "named on a later try"
    );
    assert_eq!(profile.display_name.as_deref(), Some("Echo"));
    assert_eq!(
        (profile.about, profile.picture, profile.nip05, profile.lud16),
        (before.about, before.picture, before.nip05, before.lud16),
        "the rest of the profile kept"
    );
    core.stop().await;
    world.runtime.shutdown().await;
}

/// The agent's profile as the relay holds it.
async fn agent_profile(world: &World) -> marmot_app::UserProfileMetadata {
    let relays = vec![cgka_traits::TransportEndpoint(world.relay.clone())];
    (world.runtime)
        .fetch_current_user_profile_for_account_id(&world.agent, relays)
        .await
        .unwrap()
        .expect("a profile on the relay")
}

// A person who owns the agent invites it to a direct chat and writes to it. The core accepts the
// invitation, hands the message to the harness as a prompt, and the person receives the agent's
// words as a chat message and its turn as an item that names the message it answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_writes_to_the_agent_and_reads_its_answer() {
    let world = World::new("name = \"Echo\"\n[codex]\ncwd = \"/unused\"\n").await;
    let prompts = Arc::new(AtomicUsize::new(0));
    world.runtime.start().await.unwrap();
    let before = marmot_app::UserProfileMetadata {
        name: Some("Old name".into()),
        about: Some("kept".into()),
        ..marmot_app::UserProfileMetadata::default()
    };
    world
        .runtime
        .publish_user_profile_using_account_relays(&world.marmot.label, before)
        .await
        .unwrap();
    let core = world.start(echo(prompts.clone()));
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group_hex = world.joined(&group).await;
    world.say(&group, "hello").await;

    let words = world.words(&group_hex, "echo: hello").await;
    let relays = vec![cgka_traits::TransportEndpoint(world.relay.clone())];
    let profile = world
        .runtime
        .fetch_current_user_profile_for_account_id(&world.agent, relays)
        .await
        .unwrap()
        .expect("a profile on the relay");
    assert_eq!(
        profile.name.as_deref(),
        Some("Echo"),
        "the name from the settings"
    );
    assert_eq!(
        profile.about.as_deref(),
        Some("kept"),
        "the rest of the profile kept"
    );
    assert!(words.tags.iter().any(|t| t[0] == "turn"));
    let turn = eventually(|| {
        let items = world.items(&group_hex).into_iter().map(|(_, read)| read);
        items
            .filter(|read| matches!(read.item.event.body(), Body::Turn(_)))
            .find(|read| read.item.event.header().state == State::Done)
    })
    .await;
    assert_eq!(turn.item.version, 2);
    assert!(
        turn.item.first.is_some(),
        "the later version names the first"
    );
    assert!(turn.item.started_by.is_some(), "the turn names its message");

    core.stop().await;
    world.runtime.shutdown().await;
}

// Messages sent one after the other reach the agent in that order, also within one second and
// while it answers. A failure means that MDK changed the order in which it stores live messages,
// as in MDK issue 4912: that is to be fixed there, and this test is not to be loosened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_sent_one_after_the_other_reach_the_agent_in_that_order() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let core = world.start(echo(Arc::default()));
    let group = (world.runtime)
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let hex = world.joined(&group).await;
    // The agent has answered in the chat, and its MDK has caught up with it. Until then messages can
    // swap.
    world.say(&group, "hello").await;
    world.words(&hex, "echo: hello").await;
    world.caught_up(&hex).await;

    let mut sent = vec!["hello".to_string()];
    for n in 1..=10 {
        let text = format!("message {n}");
        // Not `World::say`, which waits until each message has arrived.
        (world.runtime)
            .send_message(&world.person, &group, text.clone().into_bytes())
            .await
            .unwrap();
        sent.push(text);
    }
    // The core reads a chat in the order `stored` gives.
    let chat = GroupKey(hex);
    let stored = common::within(60, || {
        let page = world.marmot.stored(&chat, 0, 100).unwrap();
        (page.messages.len() == sent.len()).then_some(page.messages)
    })
    .await;
    let stored: Vec<_> = stored.into_iter().map(|m| m.content).collect();
    assert_eq!(stored, sent);
    core.stop().await;
    world.runtime.shutdown().await;
}

// In a named group of two the agent answers only when addressed, as in any group (D-075); and a
// restart reads what MDK stored while the core was stopped, once (D-037, MDK #3551).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_group_of_two_is_a_group_and_a_restart_repeats_nothing() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let prompts = Arc::new(AtomicUsize::new(0));
    world.runtime.start().await.unwrap();
    let core = world.start(echo(prompts.clone()));
    let named = world
        .runtime
        .create_group(
            &world.person,
            "Team",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("the group is made");
    world.joined(&named).await;
    let direct = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let direct_hex = world.joined(&direct).await;

    world.say(&named, "lunch, anyone?").await;
    world.say(&direct, "first").await;
    world.words(&direct_hex, "echo: first").await;
    assert_eq!(
        prompts.load(Ordering::SeqCst),
        1,
        "the group message was not a prompt"
    );

    core.stop().await;
    let group = GroupKey::from(direct_hex.as_str());
    let mark = state_in(world.state.path())["read"][group.as_str()]
        .as_i64()
        .unwrap();
    let mut arrivals = world.runtime.subscribe();
    world.say(&direct, "while away").await;
    // MDK can store the row before it broadcasts the notification. Observe both while the
    // core is stopped so its next subscription can only recover the message from storage.
    let gap_id = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let MarmotAppEvent::MessageReceived(received) = arrivals.recv().await.unwrap()
                && received.account_id_hex == world.agent
                && received.message.plaintext == "while away"
            {
                break received.message.message_id_hex;
            }
        }
    })
    .await
    .expect("MDK broadcast the gap message to the recipient");
    drop(arrivals);
    assert!(
        world
            .marmot
            .stored(&group, mark, 1000)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.event.as_str() == gap_id),
        "the recipient stored the gap message after the saved mark"
    );

    let core = world.start(echo(prompts.clone()));
    world.words(&direct_hex, "echo: while away").await;
    core.stop().await;

    let core = world.start(echo(prompts.clone()));
    world.say(&direct, "second").await;
    world.words(&direct_hex, "echo: second").await;
    core.stop().await;
    assert_eq!(prompts.load(Ordering::SeqCst), 3, "each prompt heard once");
    world.runtime.shutdown().await;
}

// The test relay accepts more than nostr-relay-builder's default 60 events a minute on one
// connection (`common::relay`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_test_relay_takes_more_than_60_events_a_minute_on_one_connection() {
    use futures_util::{SinkExt, StreamExt};
    use nostr_relay_builder::prelude::{ClientMessage, EventBuilder, JsonUtil, Keys, RelayMessage};
    use tokio_tungstenite::tungstenite::Message;

    let relay = common::relay().await;
    let url = relay.url().await.to_string();
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let keys = Keys::generate();
    for n in 0..150 {
        let event = EventBuilder::text_note(format!("n{n}"))
            .sign_with_keys(&keys)
            .unwrap();
        let frame = Message::Text(ClientMessage::event(event.clone()).as_json().into());
        ws.send(frame).await.unwrap();
        let reply = loop {
            match ws.next().await.expect("relay replied").unwrap() {
                Message::Text(text) => match RelayMessage::from_json(text.as_bytes()).unwrap() {
                    ok @ RelayMessage::Ok { .. } => break ok,
                    _ => continue,
                },
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected frame: {other:?}"),
            }
        };
        assert!(
            matches!(
                &reply,
                RelayMessage::Ok { event_id, status: true, .. } if *event_id == event.id
            ),
            "relay rejected event {n}: {reply:?}"
        );
    }
}

/// The real Marmot side, with no core running: the person's app does what the checks ask for.
impl Scene for World {
    type Side = Marmot;

    fn side(&self) -> Marmot {
        self.marmot.clone()
    }

    fn person(&self) -> PubKey {
        PubKey(self.person.clone())
    }

    async fn invite_twice(&self) -> [GroupKey; 2] {
        let invite = async || {
            let made = (self.runtime)
                .create_group(&self.person, "", std::slice::from_ref(&self.agent), None)
                .await
                .unwrap();
            let id = made.operation.expect("the group is made");
            let group = GroupKey(hex::encode(id.as_slice()));
            invited(&self.marmot, &group).await;
            group
        };
        let both = [invite().await, invite().await];
        // MDK fixes when a message disappears as it stores it, and the checks write in the first.
        messages_last(self, &both[0], 1800).await;
        both
    }

    async fn write(&self, group: &GroupKey, text: &str) {
        self.say(&group_id(group), text).await;
    }

    async fn ask(&self, group: &GroupKey) {
        let chat = common::Chat {
            world: self,
            group: group_id(group),
            hex: group.0.clone(),
            turn: 30,
        };
        chat.ask(None, &Asked::NewSession, "New session").await;
    }

    async fn react(&self, group: &GroupKey, target: &EventKey, emoji: &str) -> bool {
        // Once the person has what they react to.
        eventually(|| {
            (self.runtime)
                .timeline_message(&self.person, group.as_str(), target.as_str())
                .unwrap()
        })
        .await;
        let chat = group_id(group);
        let sent = (self.runtime)
            .react_to_message(&self.person, &chat, target.as_str(), emoji)
            .await
            .unwrap();
        self.arrived(&chat, EventKey(sent.message_ids[0].clone()))
            .await;
        true
    }

    /// As the person has it.
    async fn edited(&self, group: &GroupKey, edit: &EventKey) -> EventKey {
        eventually(|| {
            let edits = self.sent_by_agent(group.as_str(), carrier::EDIT_KIND);
            let edit = (edits.iter()).find(|m| m.message_id_hex == edit.as_str())?;
            carrier::edit_target(&edit.tags).map(EventKey::from)
        })
        .await
    }

    async fn disappear(&self, group: &GroupKey, event: &EventKey) -> bool {
        disappears(self, group, event.as_str()).await;
        true
    }
}

/// The stand-in for it.
impl Scene for Mdk {
    type Side = Self;

    fn side(&self) -> Self {
        self.clone()
    }

    fn person(&self) -> PubKey {
        mdk::owner()
    }

    async fn invite_twice(&self) -> [GroupKey; 2] {
        [1, 2].map(|n| {
            self.invite(&mdk::group(n), &mdk::owner());
            mdk::group(n)
        })
    }

    async fn write(&self, group: &GroupKey, text: &str) {
        self.owner_writes(group, text, 1);
    }

    async fn ask(&self, group: &GroupKey) {
        self.owner_asks(group, None, &Asked::NewSession, 1);
    }

    async fn react(&self, group: &GroupKey, target: &EventKey, emoji: &str) -> bool {
        self.reacts(&mdk::owner(), group, target, emoji, 1);
        true
    }

    async fn edited(&self, _group: &GroupKey, edit: &EventKey) -> EventKey {
        let sent = self.sent().into_iter().find(|sent| sent.event == *edit);
        let edited = match sent.expect("it went out").what {
            Sending::Item { item, .. } => item.first,
            Sending::Words { edit, .. } => edit,
        };
        edited.expect("an edit")
    }

    async fn disappear(&self, _group: &GroupKey, event: &EventKey) -> bool {
        self.disappears(event);
        true
    }
}

// What the core takes for granted of its Marmot side: how an invitation is decided, that what was
// stored is read in order, that a send goes out once under its token, what an edit goes by, and
// what is refused (S1, S3). It holds of MDK itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_real_side_keeps_the_rules_the_core_goes_by() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    rules::keeps_the_rules(&world).await;
    world.runtime.shutdown().await;
}

// The same holds of the stand-in, so a test of the core on it shows what the core does on MDK. The
// simulator checks its own side in its `tests/side.rs`.
#[tokio::test(start_paused = true)]
async fn the_stand_in_keeps_the_rules_of_the_real_side() {
    rules::keeps_the_rules(&Mdk::new()).await;
}

// An item's later version reaches the person as MDK's edit of its first event (D-025): MDK's row
// for the item holds its latest version, and the version tried again under its token goes out
// once. A waiting approval alerts the person; its closing version, and the agent's remark during
// a turn, do not (D-024, D-078).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_items_later_version_is_mdks_edit_of_its_first_event() {
    use marmot_agent::carrier::{self, EDIT_KIND, ITEM_KIND, Item};
    use marmot_agent::{Sending, Token};
    use marmot_agent_events::body::{Approval, Choice, Effect};
    use marmot_agent_events::{AgentEvent, Header};
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    (world.marmot.app)
        .set_local_notifications_enabled(&world.person, true)
        .unwrap();
    let mut alerts = world.runtime.subscribe_notifications().unwrap();
    let approval = |state: State, version: u64, first: Option<marmot_agent::EventKey>| {
        let header = Header {
            harness: "codex".into(),
            session: Some("s1".into()),
            turn: Some("t1".into()),
            subagent: None,
            item: "call1".into(),
            seq: 3,
            state,
            title: "Allow this command?".into(),
            text: "Allow `ls`?".into(),
        };
        let body = Body::Approval(Approval {
            subject: None,
            choices: vec![Choice {
                id: "allow".into(),
                label: "Allow once".into(),
                effect: Effect::Allow,
            }],
            answer: None,
        });
        Sending::Item {
            key: "call1".into(),
            item: Box::new(Item {
                event: AgentEvent::new(header, body, None).unwrap(),
                version,
                first,
                started_by: None,
                settles: Vec::new(),
                thread: None,
            }),
        }
    };
    let token = |mdk: &str, edits: Option<&str>| Token {
        send: mdk.into(),
        mdk: mdk.into(),
        edits: edits.map(Into::into),
        tried_at: None,
    };
    let first = (world.send(
        &group,
        &approval(State::Waiting, 1, None),
        &token("v1", None),
    ))
    .await
    .unwrap();
    let alert = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let update = alerts.recv().await.expect("notifications");
            if update.account_id_hex == world.person {
                return update;
            }
        }
    })
    .await
    .expect("the waiting approval alerts the person");
    assert_eq!(alert.message_id_hex.as_deref(), Some(first.as_str()));

    let later = approval(State::Done, 2, Some(first.clone()));
    let edit = world.send(&group, &later, &token("v2", Some("v1"))).await;
    let edit = edit.unwrap();
    assert_ne!(edit, first, "an event of its own");
    let remark = Sending::Words {
        key: "w".into(),
        text: "Looking around".into(),
        turn: Some("t1".into()),
        remark: true,
        edit: None,
        settles: Vec::new(),
        thread: None,
    };
    world
        .send(&group, &remark, &token("w", None))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let again = world.send(&group, &later, &token("v2", Some("v1"))).await;
    assert_eq!(again, Ok(edit.clone()), "the same edit");

    let kinds = |kind: u64| sent_by_core(&world, &group, kind);
    // Beside the session item the core sent the chat when it joined (D-175).
    let approvals = (kinds(ITEM_KIND).into_iter())
        .filter(|m| m.plaintext != "No session has started yet.")
        .count();
    assert_eq!(approvals, 1);
    let edits = kinds(EDIT_KIND);
    assert_eq!(edits.len(), 1, "the later version went out once");
    let named: Vec<_> = (edits[0].tags.iter()).filter(|t| t[0] == "e").collect();
    assert_eq!(named, vec![&vec!["e".to_string(), first.0.clone()]]);
    let row = eventually(|| {
        let row = (world.runtime)
            .timeline_message(&world.person, group.as_str(), first.as_str())
            .unwrap()?;
        (row.agent_item.as_ref()?.version == 2).then_some(row)
    })
    .await;
    assert_eq!(row.kind, ITEM_KIND, "one row, at the first event");
    let read = carrier::read_item(row.kind, &row.plaintext, &row.tags).unwrap();
    assert_eq!(read.item.event.header().state, State::Done);
    let quiet = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let update = alerts.recv().await.expect("notifications");
            if update.account_id_hex == world.person {
                return update;
            }
        }
    });
    assert!(quiet.await.is_err(), "nothing more alerts");
    world.runtime.shutdown().await;
}

/// Waits until just after a whole second starts, so what follows at once falls in that second.
async fn at_a_new_second() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let into = now.unwrap().subsec_millis() as u64;
    tokio::time::sleep(std::time::Duration::from_millis(1000 - into + 20)).await;
}

/// What the agent sent to `group`, of kind `kind`, as MDK keeps it for the agent.
fn sent_by_core(world: &World, group: &GroupKey, kind: u64) -> Vec<marmot_app::AppMessageRecord> {
    let query = marmot_app::AppMessageQuery {
        group_id_hex: Some(group.as_str().to_string()),
        kinds: Some(vec![kind]),
        limit: None,
    };
    let sent = (world.marmot.runtime)
        .messages_with_query(&world.marmot.label, query)
        .unwrap();
    sent.into_iter().filter(|m| m.direction == "sent").collect()
}

/// A direct chat between the person and the agent, with the core stopped once the agent is in it
/// and has sent the chat its session item (D-175).
async fn a_quiet_chat(world: &World) -> GroupKey {
    world.runtime.start().await.unwrap();
    let core = world.start(echo(Arc::new(AtomicUsize::new(0))));
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group = GroupKey(world.joined(&group).await);
    let item = marmot_agent::carrier::ITEM_KIND;
    eventually(|| (!sent_by_core(world, &group, item).is_empty()).then_some(())).await;
    core.stop().await;
    group
}

/// The group's id, as MDK takes it.
fn group_id(group: &GroupKey) -> cgka_traits::GroupId {
    cgka_traits::GroupId::new(hex::decode(group.as_str()).unwrap())
}

/// Sets how long messages last in `group`, in seconds, as a person does in their app (0: for good),
/// and waits until the agent's MDK has it.
async fn messages_last(world: &World, group: &GroupKey, seconds: u64) {
    (world.runtime)
        .update_message_retention(&world.person, &group_id(group), seconds)
        .await
        .unwrap();
    let last = || {
        let record = world.marmot.app.group(&world.marmot.label, group.as_str());
        record
            .ok()
            .flatten()
            .map(|r| r.message_retention.disappearing_message_secs)
    };
    eventually(|| (last() == Some(seconds)).then_some(())).await;
}

/// Waits until the agent's MDK has removed `event`, whose time has come: MDK's sweep takes the
/// clock it is given, here an hour from now.
async fn disappears(world: &World, group: &GroupKey, event: &str) {
    let later = (unix_second() + 3600) * 1000;
    for _ in 0..100 {
        (world.marmot.runtime)
            .sweep_expired_retention(&world.marmot.label, later)
            .await
            .unwrap();
        let left = (world.marmot.runtime)
            .timeline_message(&world.marmot.label, group.as_str(), event)
            .unwrap();
        if left.is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("the message did not disappear");
}

/// The agent's own words in `group`, as the core sends them, with a key and a token named `name`.
fn words_named(name: &str) -> (marmot_agent::Sending, marmot_agent::Token) {
    let words = marmot_agent::Sending::Words {
        key: name.into(),
        text: "the same words".into(),
        turn: Some("t1".into()),
        remark: true,
        edit: None,
        settles: Vec::new(),
        thread: None,
    };
    let token = marmot_agent::Token {
        send: name.into(),
        mdk: format!("token {name}"),
        edits: None,
        tried_at: None,
    };
    (words, token)
}

// MDK makes an event's id from its kind, tags, content and second, and keeps the id of a send it
// took and dropped. The same words tried again in that second under a new token meet that id:
// MDK is busy for the rest of the second, which is no refusal (S1, S3). While the agent's own
// disband of a group is under way, MDK takes each send to it and then drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_send_tried_again_in_the_same_second_is_not_refused() {
    use marmot_agent::marmot::SendFailed;
    // The second try must start in the second MDK dated the first, which a busy machine can make
    // it miss: then it is another event, which MDK takes and drops too. The disband goes through
    // a moment later, and MDK refuses every send to the group after, so the case is tried again
    // with a new person and agent. So it is too when the disband went through before either send
    // was looked at: MDK refused it for good, as it should, and the case was not tried.
    for n in 0.. {
        assert!(n < 10, "two sends in one second, in ten tries");
        let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
        let group = a_quiet_chat(&world).await;
        let id = group_id(&group);
        let agent = &world.marmot.label;
        world
            .runtime
            .enable_group_disbanding(agent, &id)
            .await
            .unwrap();
        at_a_new_second().await;
        world.runtime.disband_group(agent, &id).await.unwrap();
        let (words, first) = words_named("a");
        let before = sent_by_core(&world, &group, 9);
        let tried = world.send(&group, &words, &first).await;
        if disbanded(&world, &group) {
            world.runtime.shutdown().await;
            continue;
        }
        let dated = dated_since(&world, &group, &before);
        let again = marmot_agent::Token {
            mdk: "token a, again".into(),
            ..first.clone()
        };
        let started = unix_second();
        let tried_again = world.send(&group, &words, &again).await;
        let met =
            !disbanded(&world, &group) && met_the_first(&world, &group, &again, dated, started);
        world.runtime.shutdown().await;
        if !met {
            continue;
        }
        assert_eq!(tried, Err(SendFailed::Rejected), "taken, and dropped");
        assert_eq!(
            tried_again,
            Err(SendFailed::Busy),
            "busy until the next second"
        );
        break;
    }
}

/// Whether MDK's disband of `group` has gone through: MDK refuses every send to it from then on,
/// whatever the token, and keeps no record of one. MDK marks the group so in the same change that
/// ends it.
fn disbanded(world: &World, group: &GroupKey) -> bool {
    let record = (world.marmot.app).group(&world.marmot.label, group.as_str());
    record
        .expect("MDK reads its group")
        .is_none_or(|g| g.disbanded)
}

/// This machine's clock, in whole seconds, as MDK dates an event.
fn unix_second() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.unwrap().as_secs()
}

/// The second MDK dated the one event the agent made in `group` since it kept `before`: what
/// MDK recorded, not this machine's clock around the send.
fn dated_since(world: &World, group: &GroupKey, before: &[marmot_app::AppMessageRecord]) -> u64 {
    let new: Vec<_> = (sent_by_core(world, group, 9).into_iter())
        .filter(|m| before.iter().all(|b| b.message_id_hex != m.message_id_hex))
        .collect();
    assert_eq!(new.len(), 1, "one event made of the send");
    new[0].recorded_at
}

/// Whether a send under `token`, started at `started`, met the event MDK dated `dated`: it
/// started in that second, and MDK took nothing under its token, which MDK says itself, apart
/// from what the core made of its answer. If MDK took it, it was another event, of a later
/// second; if it started later, it could not be the same event. Either way the case was not
/// tried, and says nothing.
fn met_the_first(
    world: &World,
    group: &GroupKey,
    token: &marmot_agent::Token,
    dated: u64,
    started: u64,
) -> bool {
    let status =
        (world.marmot.runtime).local_send_status(&world.marmot.label, &group_id(group), &token.mdk);
    let took = status.expect("MDK says what it has of a token").is_some();
    let of_that_second = sent_by_core(world, group, 9)
        .iter()
        .filter(|m| m.recorded_at == dated)
        .count();
    assert_eq!(
        of_that_second, 1,
        "MDK makes the same words one event in a second"
    );
    started == dated && !took
}

// Two sends of the same words, with the same tags, in one second would be one event to MDK: the
// second waits for the next second, and both go out (S1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_words_twice_in_one_second_both_go_out() {
    use marmot_agent::marmot::SendFailed;
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    // The second send must start in the second MDK dated the first, which a busy machine can
    // make it miss: then they are two events, and are tried again in a later second under tokens
    // of their own.
    for n in 0.. {
        assert!(n < 5, "two sends in one second, in five tries");
        let before = sent_by_core(&world, &group, 9);
        let (a, first) = words_named(&format!("a{n}"));
        let (b, second) = words_named(&format!("b{n}"));
        at_a_new_second().await;
        let went = world.send(&group, &a, &first).await.unwrap();
        let dated = dated_since(&world, &group, &before);
        let started = unix_second();
        let tried = world.send(&group, &b, &second).await;
        if !met_the_first(&world, &group, &second, dated, started) {
            continue;
        }
        assert_eq!(tried, Err(SendFailed::Busy), "busy until the next second");
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let also = world.send(&group, &b, &second).await.unwrap();
        assert_ne!(went, also, "two events");
        let sent = sent_by_core(&world, &group, 9).len();
        assert_eq!(sent, before.len() + 2, "both went out");
        break;
    }
    world.runtime.shutdown().await;
}

// A send to a group that is disbanded is refused for good, as one to a group that MDK does not
// have, so the core drops it with its notice and the chat's later sends are not held up behind it
// for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_to_a_disbanded_group_is_refused() {
    use marmot_agent::marmot::SendFailed;
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let (words, _) = words_named("a");
    let id = group_id(&group);
    world
        .runtime
        .enable_group_disbanding(&world.person, &id)
        .await
        .unwrap();
    world
        .runtime
        .disband_group(&world.person, &id)
        .await
        .unwrap();
    // MDK takes sends a while longer, until the disband has gone through; a send it took and
    // dropped is refused under its token after, so each try has one of its own.
    for n in 0.. {
        assert!(n < 300, "refused within 30 seconds");
        let token = marmot_agent::Token {
            send: "a".into(),
            mdk: format!("token {n}"),
            edits: None,
            tried_at: None,
        };
        let tried = world.send(&group, &words, &token).await;
        if tried == Err(SendFailed::Refused { gone: false }) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    world.runtime.shutdown().await;
}

// MDK lets go of a token with the message it made, once a group's messages disappear. A send
// first tried longer ago than they last, whose token MDK no longer knows, may have gone out: it
// is not sent again, and is given up as not known. One whose token MDK still keeps is answered
// from it; and in a group whose messages stay, a send goes however long ago it was first tried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_older_than_its_groups_messages_is_not_sent_again() {
    use marmot_agent::marmot::SendFailed;
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    let tried = |name: &str, ago: Option<u64>| {
        let (mut words, mut token) = words_named(name);
        if let marmot_agent::Sending::Words { text, .. } = &mut words {
            *text = format!("words {name}");
        }
        token.tried_at = ago.map(|ago| now - ago);
        (words, token)
    };
    let (words, token) = tried("long ago", Some(1_000_000));
    assert!(
        world.send(&group, &words, &token).await.is_ok(),
        "messages stay"
    );

    messages_last(&world, &group, 60).await;
    let (words, token) = tried("forgotten", Some(120));
    let sent = world.send(&group, &words, &token).await;
    assert_eq!(sent, Err(SendFailed::Forgotten), "not sent again");
    let (words, token) = tried("kept", None);
    let went = world.send(&group, &words, &token).await.unwrap();
    let token = marmot_agent::Token {
        tried_at: Some(now - 120),
        ..token
    };
    assert_eq!(
        world.send(&group, &words, &token).await,
        Ok(went),
        "answered from its token"
    );
    let texts: Vec<_> = (sent_by_core(&world, &group, 9).into_iter())
        .map(|m| m.plaintext)
        .collect();
    assert!(!texts.contains(&"words forgotten".to_string()));
    world.runtime.shutdown().await;
}

// A send of the agent's full activity that MDK was handed while the chat was the owner's goes on,
// after someone joins, only as MDK says when asked (`outcome`): MDK names the event the send
// becomes while it keeps it queued, and once its engine has it, which is the event MDK gave back
// when it took it (D-136, mdk#3712).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mdk_names_the_event_of_a_send_it_keeps_queued() {
    use marmot_agent::marmot::{Outcome, Side};
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    // MDK keeps one queued for a while, then its engine has it: MDK names its event throughout.
    world.marmot.faults.push(Fault::Owned {
        queued: std::time::Duration::from_secs(5),
        owned: std::time::Duration::from_secs(3600),
    });
    let (words, held) = words_named("held");
    let pending = world.marmot.send(&group, &words, &held).await;
    let Err(marmot_agent::marmot::SendFailed::Pending(event)) = pending else {
        panic!("MDK keeps it queued: {pending:?}");
    };
    assert_eq!(
        world.marmot.outcome(&group, &held),
        Ok(Outcome::Queued(event.clone()))
    );
    eventually(|| {
        (world.marmot.outcome(&group, &held) == Ok(Outcome::Went(event.clone()))).then_some(())
    })
    .await;
    world.runtime.shutdown().await;
}

/// Version `n` of the words named `name`, as the core sends it: MDK's edit of `first`, the message
/// they went out as.
fn version_of(
    name: &str,
    first: &marmot_agent::EventKey,
    n: u32,
) -> (marmot_agent::Sending, marmot_agent::Token) {
    let (mut words, went) = words_named(name);
    if let marmot_agent::Sending::Words { text, edit, .. } = &mut words {
        *text = format!("version {n}");
        *edit = Some(first.clone());
    }
    let token = marmot_agent::Token {
        send: format!("{name}@{n}"),
        mdk: format!("token {name}@{n}"),
        edits: Some(went.mdk),
        tried_at: None,
    };
    (words, token)
}

// A message of the agent's that reached no one, since the relay refused it for good, and that was
// then deleted is in MDK's timeline no more, but MDK still knows its token. MDK refuses an edit of
// it in other words than one of an event that disappeared, and to the core it is the same: the
// first event is gone, and the words go out as a new message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_of_a_message_that_failed_and_was_deleted_is_told_apart_too() {
    use marmot_agent::marmot::SendFailed;
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let (agent, id) = (&world.marmot.label, group_id(&group));
    let (words, token) = words_named("w");
    world.refusing.store(true, Ordering::SeqCst);
    let first = world.send(&group, &words, &token).await.unwrap();
    let row = || {
        (world.runtime)
            .timeline_message(agent, group.as_str(), first.as_str())
            .unwrap()
    };
    let failed = |r: &marmot_app::TimelineMessageRecord| {
        r.invalidation_status.as_deref() == Some("local_publish_failed")
    };
    eventually(|| row().filter(failed)).await;
    world.refusing.store(false, Ordering::SeqCst);
    (world.runtime)
        .delete_message(agent, &id, first.as_str())
        .await
        .unwrap();
    eventually(|| row().is_none().then_some(())).await;
    let status = world.runtime.local_send_status(agent, &id, &token.mdk);
    assert!(status.unwrap().is_some(), "MDK still knows its token");
    let (edit, token) = version_of("w", &first, 2);
    let sent = world.send(&group, &edit, &token).await;
    assert_eq!(sent, Err(SendFailed::FirstGone));
    world.runtime.shutdown().await;
}

// MDK dates each edit of a chat message at least a second after the one before, and takes none that
// this puts more than half a minute ahead of its clock, as the agent's words edited over and over
// come to. That is no refusal: MDK takes the same edit, under the same token, once the clock has
// caught up, and it is what the person sees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_too_far_ahead_of_the_clock_is_taken_a_moment_later() {
    use marmot_agent::marmot::SendFailed;
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let (words, token) = words_named("w");
    let first = world.send(&group, &words, &token).await.unwrap();
    let shown = |who: &str| {
        (world.runtime)
            .timeline_message(who, group.as_str(), first.as_str())
            .unwrap()
    };
    // The date MDK gave the last edit it took, in seconds.
    let last_edit = || {
        let edit = shown(&world.marmot.label).and_then(|m| m.edit);
        edit.map_or(0, |e| e.edited_at)
    };
    let a_moment = std::time::Duration::from_millis(100);
    let (mut n, mut tries) = (2, 0);
    let (edit, token) = loop {
        tries += 1;
        assert!(tries < 300, "MDK takes edits however far ahead they are");
        let (edit, token) = version_of("w", &first, n);
        let now = unix_second();
        match world.marmot.send(&group, &edit, &token).await {
            Ok(_) | Err(SendFailed::Pending(_)) => n += 1,
            // Busy with something else: the edits are not that far ahead yet.
            Err(SendFailed::Busy) if last_edit() < now + 30 => tokio::time::sleep(a_moment).await,
            refused => {
                assert_eq!(refused, Err(SendFailed::Busy), "not refused");
                break (edit, token);
            }
        }
    };
    let mut again = Err(SendFailed::Busy);
    for _ in 0..100 {
        tokio::time::sleep(a_moment).await;
        again = world.send(&group, &edit, &token).await;
        if again != Err(SendFailed::Busy) {
            break;
        }
    }
    assert!(again.is_ok(), "taken within ten seconds");
    let last = format!("version {n}");
    eventually(|| shown(&world.person).filter(|m| m.plaintext == last)).await;
    world.runtime.shutdown().await;
}

// The agent's words carry as many `settles` as MDK takes in a chat message, with their turn and
// phase, and no more: the numbers the core keeps for MDK's limits, which MDK does not export, are
// MDK's. A long turn leaves room for fewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agents_words_settle_as_many_as_mdk_takes() {
    use marmot_agent::marmot::SendFailed;
    use marmot_agent::{EventKey, Sending, Token, carrier};
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let requests: Vec<EventKey> = (0..300)
        .map(|n| EventKey::from(format!("{n:064x}").as_str()))
        .collect();
    for (name, turn) in [("short", "t1".to_string()), ("long", "t".repeat(12 * 1024))] {
        let turn = Some(marmot_agent_events::TurnId(turn));
        let fit = carrier::words_settles_fit(turn.as_ref(), true, &requests);
        assert!(fit > 0 && fit < carrier::WORDS_TAGS_MAX, "{name}: {fit}");
        for (count, takes) in [(fit, true), (fit + 1, false)] {
            let words = Sending::Words {
                key: format!("{name}{count}"),
                text: format!("words {name} {count}"),
                turn: turn.clone(),
                remark: true,
                edit: None,
                settles: requests[..count].to_vec(),
                thread: None,
            };
            let token = Token {
                send: format!("{name}{count}"),
                mdk: format!("token {name} {count}"),
                edits: None,
                tried_at: None,
            };
            let sent = world.send(&group, &words, &token).await;
            if takes {
                assert!(sent.is_ok(), "{name}: {count} taken: {sent:?}");
            } else {
                assert_eq!(
                    sent,
                    Err(SendFailed::Refused { gone: false }),
                    "{name}: {count}"
                );
            }
        }
    }
    let sent = sent_by_core(&world, &group, 9);
    let short = (sent.iter())
        .find(|m| m.plaintext.starts_with("words short"))
        .expect("sent");
    let tag = |name: &str| {
        (short.tags.iter())
            .find(|t| t[0] == name)
            .map(|t| t[1].as_str())
    };
    assert_eq!(tag("turn"), Some("t1"));
    assert_eq!(tag("phase"), Some("commentary"));
    assert_eq!(tag("settles"), Some(requests[0].as_str()));
    world.runtime.shutdown().await;
}

// In a group, a reply to the agent's message is for the agent (D-075): the core reads the message
// it quotes from MDK's storage, and hands the harness the quote's text and author as the core's
// own ids, never an event id or a key (D-036). A message in the group that addresses nobody is not
// a prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_to_the_agent_in_a_group_quotes_what_it_replies_to() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let (driver, harness) = scripted("listener", plain());
    let core = world.start(driver);
    let named = world
        .runtime
        .create_group(
            &world.person,
            "Team",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("the group is made");
    let group = GroupKey(world.joined(&named).await);
    let (mut words, token) = words_named("a");
    if let marmot_agent::Sending::Words { text, .. } = &mut words {
        *text = "the agent's earlier words".into();
    }
    let agents = world.send(&group, &words, &token).await.unwrap();
    eventually(|| {
        (world.runtime)
            .timeline_message(&world.person, group.as_str(), agents.as_str())
            .unwrap()
    })
    .await;

    world.say(&named, "lunch, anyone?").await;
    world
        .runtime
        .reply_to_message(&world.person, &named, agents.as_str(), "about that")
        .await
        .unwrap();
    let prompt = eventually(|| harness.prompts().first().cloned()).await;
    assert_eq!(prompt.text, "about that");
    let quoted = prompt.reply_to.expect("the quote");
    assert_eq!(quoted.text, "the agent's earlier words");
    assert_ne!(quoted.author.id, prompt.sender.id, "the agent wrote it");
    assert_ne!(quoted.message.0, agents.0, "the core's own id");
    assert!(!quoted.author.id.0.contains(&world.agent), "not a key");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(harness.prompts().len(), 1, "only the reply");
    core.stop().await;
    world.runtime.shutdown().await;
}

// #266. A reply's quote is what the chat shows now, not what was first sent: once its author has
// deleted the message, the harness is told who wrote it and that it is gone, never its text, and
// an edited message is quoted as edited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_of_a_deleted_message_has_no_text_and_an_edited_one_its_new_text() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let (driver, harness) = scripted("listener", plain());
    let core = world.start(driver);
    let chat = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group = world.joined(&chat).await;
    let heard = |n: usize| {
        let harness = harness.clone();
        eventually(move || harness.prompts().get(n).cloned())
    };
    let said = async |text: &str| world.say(&chat, text).await.0;
    let shown = |id: String| {
        (world.runtime)
            .message_target(&world.marmot.label, &group, &id)
            .unwrap()
    };

    let regretted = said("words to take back").await;
    heard(0).await;
    (world.runtime)
        .delete_message(&world.person, &chat, &regretted)
        .await
        .unwrap();
    eventually(|| shown(regretted.clone()).filter(|m| m.deleted)).await;
    (world.runtime)
        .reply_to_message(&world.person, &chat, &regretted, "about that")
        .await
        .unwrap();
    let quoted = heard(1).await.reply_to.expect("the quote");
    assert_eq!(quoted.text, "[this message was deleted]");
    assert_eq!(quoted.author.id, heard(0).await.sender.id, "who wrote it");

    let reworded = said("first wording").await;
    heard(2).await;
    (world.runtime)
        .edit_message(&world.person, &chat, &reworded, "second wording")
        .await
        .unwrap();
    eventually(|| shown(reworded.clone()).filter(|m| m.plaintext == "second wording")).await;
    (world.runtime)
        .reply_to_message(&world.person, &chat, &reworded, "and that")
        .await
        .unwrap();
    let quoted = heard(3).await.reply_to.expect("the quote");
    assert_eq!(quoted.text, "second wording");
    core.stop().await;
    world.runtime.shutdown().await;
}

// #267. A quote says what files the quoted message had, by name and type, so a reply to a message
// that was only a file still says what it is about. Nothing of a file is fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quote_names_the_files_of_the_message_it_quotes() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let (driver, harness) = scripted("listener", plain());
    let core = world.start(driver);
    let chat = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    world.joined(&chat).await;
    let heard = |n: usize| {
        let harness = harness.clone();
        eventually(move || harness.prompts().get(n).cloned())
    };
    let sent = sends_a_file(&world, &world.person, &chat).await;
    heard(0).await;
    (world.runtime)
        .reply_to_message(&world.person, &chat, sent.as_str(), "change this one")
        .await
        .unwrap();
    let quoted = heard(1).await.reply_to.expect("the quote");
    assert_eq!(quoted.text, "[file: plan.txt (text/plain)]");
    core.stop().await;
    world.runtime.shutdown().await;
}

/// `who` sends a file to `chat` and says nothing with it. Gives the message.
async fn sends_a_file(world: &World, who: &str, chat: &cgka_traits::GroupId) -> EventKey {
    let file = marmot_app::MediaUploadRequest {
        attachments: vec![marmot_app::MediaUploadAttachmentRequest {
            file_name: "plan.txt".into(),
            media_type: "text/plain".into(),
            plaintext: b"step one".to_vec(),
            dim: None,
            thumbhash: None,
        }],
        caption: None,
        send: true,
        blossom_server: None,
        message_tags: Vec::new(),
    };
    let done = (world.runtime).upload_media(who, chat, file).await.unwrap();
    let sent = done.sent.expect("the file was sent");
    EventKey(sent.message_ids[0].clone())
}

// D-237, through MDK and a relay. A person's reactions start no prompt, and the next message brings
// them, each with the agent's message it is to, as the chat shows both by then. So one that was
// taken back does not come, nor one to a message that was deleted, and an edited message comes with
// its new text. One to the person's own message never does. Neither the text nor what somebody's
// app sends as the emoji can be long, and a message that is a file alone has no text.
// Catches a reaction told as it was when it came, and one passed on that is for nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reactions_come_with_the_next_message_as_the_chat_shows_them_then() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let (driver, harness) = scripted("reader", plain());
    let core = world.start(driver);
    let chat = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group = GroupKey(world.joined(&chat).await);
    let own = world.say(&chat, "hello").await;
    let says = async |text: &str| {
        let (words, token) = (rules::words(text, None), rules::token(text, None));
        world.send(&group, &words, &token).await.unwrap()
    };
    let kept = says("All tests pass.").await;
    let edited = says("Shall I go on?").await;
    let deleted = says("Never mind.").await;
    let agent = &world.marmot.label;
    let file = sends_a_file(&world, agent, &chat).await;
    let long = "a".repeat(300);
    for (target, emoji) in [
        (&kept, "👍"),
        (&kept, "👎"),
        (&edited, "🎉"),
        (&deleted, "👀"),
        (&own, "😀"),
        // As long as MDK lets an app send it.
        (&file, &long[..64]),
    ] {
        world.react(&group, target, emoji).await;
    }

    (world.runtime)
        .unreact_from_message_matching(&world.person, &chat, kept.as_str(), Some("👎"))
        .await
        .unwrap();
    eventually(|| {
        let left = (world.runtime)
            .message_reactions(agent, group.as_str(), kept.as_str())
            .unwrap();
        (left.len() == 1).then_some(())
    })
    .await;
    (world.runtime)
        .edit_message(agent, &chat, edited.as_str(), &long)
        .await
        .unwrap();
    (world.runtime)
        .delete_message(agent, &chat, deleted.as_str())
        .await
        .unwrap();

    world.say(&chat, "go on").await;
    let prompts = eventually(|| Some(harness.prompts()).filter(|p| p.len() > 1)).await;
    let texts: Vec<&str> = prompts.iter().map(|p| p.text.as_str()).collect();
    assert_eq!(texts, ["hello", "go on"]);
    let reactions = &prompts[1].reactions;
    let brought: Vec<(&str, &str)> = (reactions.iter())
        .map(|r| (r.emoji.as_str(), r.text.as_str()))
        .collect();
    let cut = |chars| format!("{}…", "a".repeat(chars));
    assert_eq!(
        brought,
        [("👍", "All tests pass."), ("🎉", &cut(200)), (&cut(32), "")]
    );
    assert!(reactions.iter().all(|r| r.by == prompts[1].sender));
    core.stop().await;
    world.runtime.shutdown().await;
}

// When MDK cannot say for a moment what a reaction is to, the message after it does not wait: it goes
// without the reaction, and the one after that brings it. A reaction to something else is not brought
// either way.
// Catches a chat held up by a reaction that cannot be read, and one lost or passed on unread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reaction_that_cannot_be_read_for_a_moment_holds_up_no_message() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let (driver, harness) = scripted("reader", plain());
    let core = world.start(driver);
    let chat = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group = GroupKey(world.joined(&chat).await);
    let own = world.say(&chat, "hello").await;
    eventually(|| harness.prompts().first().cloned()).await;
    let (words, token) = (rules::words("Done.", None), rules::token("said", None));
    let said = world.send(&group, &words, &token).await.unwrap();
    core.stop().await;

    // Stored before the core starts again, so it reads them in this order.
    world.react(&group, &said, "👍").await;
    world.react(&group, &own, "😀").await;
    world.say(&chat, "go on").await;
    // As each reaction comes, and once more as the message goes.
    for _ in 0..3 {
        world.marmot.faults.push(Fault::WordsFail);
    }
    let (driver, harness) = scripted("reader", plain());
    let core = world.start(driver);
    eventually(|| harness.prompts().first().cloned()).await;
    assert!(world.marmot.faults.is_empty());
    world.say(&chat, "and then?").await;
    let prompts = eventually(|| Some(harness.prompts()).filter(|p| p.len() > 1)).await;
    let brought = prompts.iter().map(|prompt| {
        let emoji: Vec<&str> = prompt.reactions.iter().map(|r| &*r.emoji).collect();
        (&*prompt.text, emoji)
    });
    let brought: Vec<_> = brought.collect();
    assert_eq!(brought, [("go on", vec![]), ("and then?", vec!["👍"])]);
    core.stop().await;
    world.runtime.shutdown().await;
}

// An edit whose token names no edits, as the core gives one for words an older core sent without
// a token, goes out as MDK's plain edit of the message: the person sees the new text in the
// message's place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_without_an_edits_token_is_mdks_plain_edit() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let (words, token) = words_named("a");
    let first = world.send(&group, &words, &token).await.unwrap();
    let edit = marmot_agent::Sending::Words {
        key: "a".into(),
        text: "the words, changed".into(),
        turn: Some("t1".into()),
        remark: true,
        edit: Some(first.clone()),
        settles: Vec::new(),
        thread: None,
    };
    let older = marmot_agent::Token {
        send: "a/2".into(),
        mdk: "token a/2".into(),
        edits: None,
        tried_at: None,
    };
    let edited = world.send(&group, &edit, &older).await.unwrap();
    assert_ne!(edited, first, "an event of its own");
    eventually(|| {
        let row = (world.runtime)
            .timeline_message(&world.person, group.as_str(), first.as_str())
            .unwrap()?;
        (row.plaintext == "the words, changed").then_some(row)
    })
    .await;
    world.runtime.shutdown().await;
}

/// Waits until the account of `marmot` is invited to `group`.
async fn invited(marmot: &Marmot, group: &GroupKey) {
    eventually(|| {
        let waiting = marmot.invitations().unwrap();
        waiting.iter().any(|(g, _)| g == group).then_some(())
    })
    .await;
}

/// The account of `marmot` accepts its invitation to `group`, asking MDK again while it is busy, as
/// the core does.
async fn accept(marmot: &Marmot, group: &GroupKey) {
    invited(marmot, group).await;
    for _ in 0..300 {
        match marmot.decide(group, true).await {
            Err(AppError::AccountWorkerBusy) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await
            }
            decided => return decided.unwrap(),
        }
    }
    panic!("MDK was busy for 30 seconds");
}

// The core's loop waits while MDK decides on an invitation. So when MDK is too busy for one, as
// while the account catches up, the core hears so at once, and goes on with the other chats. It
// asks again later, and the agent joins once MDK is free (#515).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invitation_mdk_is_busy_for_is_put_off_and_accepted_later() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let invite = GroupKey(hex::encode(group.as_slice()));
    invited(&world.marmot, &invite).await;
    let faults = &world.marmot.faults;
    faults.push(Fault::InviteBusy);
    faults.push(Fault::InviteBusy);
    let decided = world.marmot.decide(&invite, true).await;
    assert!(
        matches!(decided, Err(AppError::AccountWorkerBusy)),
        "{decided:?}"
    );
    assert!(!faults.is_empty(), "MDK is asked once");
    let core = world.start(echo(Arc::default()));
    world.joined(&group).await;
    assert!(faults.is_empty(), "MDK was busy for the core too");
    core.stop().await;
    world.runtime.shutdown().await;
}

// The old connector of an agent that is moved over answers in a chat before MDK has its yes to the
// invitation. The core that takes over says yes, and asks nothing again that came by its start
// (D-111).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chat_answered_in_before_the_yes_is_not_new_to_the_core() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let invite = GroupKey(hex::encode(group.as_slice()));
    invited(&world.marmot, &invite).await;
    world.say(&group, "before").await;
    (world.runtime)
        .send_message(&world.agent, &group, b"answered".to_vec())
        .await
        .unwrap();
    invited(&world.marmot, &invite).await;
    let prompts = Arc::new(AtomicUsize::new(0));
    let core = world.start(echo(prompts.clone()));
    let hex = world.joined(&group).await;
    at_a_new_second().await;
    world.say(&group, "after").await;
    world.words(&hex, "echo: after").await;
    assert_eq!(prompts.load(Ordering::SeqCst), 1);
    core.stop().await;
    world.runtime.shutdown().await;
}

// An invitation from someone who may not add the agent is declined: the agent never joins the
// group, and the invitation waits no more (D-010).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invitation_from_someone_not_allowed_is_declined() {
    let mut world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.config.owner = marmot_agent::PubKey("ab".repeat(32));
    world.runtime.start().await.unwrap();
    let group = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let group = GroupKey(hex::encode(group.as_slice()));
    eventually(|| {
        let waiting = world.marmot.invitations().unwrap();
        waiting.iter().any(|(g, _)| *g == group).then_some(())
    })
    .await;
    let core = world.start(echo(Arc::new(AtomicUsize::new(0))));
    eventually(|| (world.marmot.invitations() == Ok(vec![])).then_some(())).await;
    assert!(
        !world.marmot.groups().unwrap().contains(&group),
        "not joined"
    );
    core.stop().await;
    world.runtime.shutdown().await;
}

// `marmot-agent groups` lists each group the agent is in: its id, its name, whether it is the
// owner's two-person chat, which is sent the agent's full activity as it is, and whether
// `full_activity` lists it (D-136).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_groups_the_agent_is_in_are_listed() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let core = world.start(echo(Arc::new(AtomicUsize::new(0))));
    let named = world
        .runtime
        .create_group(
            &world.person,
            "Team",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("the group is made");
    let named = GroupKey(world.joined(&named).await);
    let direct = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let direct = GroupKey(world.joined(&direct).await);
    core.stop().await;

    let owner = &world.config.owner;
    let listed = |owner: &PubKey, activity: &FullActivity| {
        let mut listed = world.marmot.listed(owner, activity).unwrap();
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        listed
    };
    let row = |group: &GroupKey, name: &str, owners_chat, full_activity| Listed {
        group: group.clone(),
        name: name.into(),
        owners_chat,
        full_activity,
    };
    assert_eq!(
        listed(owner, &FullActivity::Groups(vec![named.clone()])),
        vec![
            row(&direct, "", true, false),
            row(&named, "Team", false, true),
        ]
    );
    assert_eq!(
        listed(owner, &FullActivity::All),
        vec![
            row(&direct, "", true, true),
            row(&named, "Team", false, true)
        ]
    );
    // A named group of two is not the owner's two-person chat, and neither is a direct chat
    // with someone who is not the owner.
    assert_eq!(
        listed(&PubKey("ab".repeat(32)), &FullActivity::default()),
        vec![
            row(&direct, "", false, false),
            row(&named, "Team", false, false),
        ]
    );
    world.runtime.shutdown().await;
}

// The command itself, on a home `marmot-agent init` made: it opens the home without the core and
// prints, to the terminal, that the agent is in no groups yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_groups_command_reads_the_agents_home() {
    let relay = common::relay().await;
    let url = relay.url().await.to_string();
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.toml");
    std::fs::write(
        &settings,
        format!(
            "home = {home:?}\nrelays = [{url:?}]\nowner = \"{owner}\"\nwhite_noise = false\n\
             allow_loopback_relays = true\n\n[connector]\n",
            home = dir.path().join("agent").display().to_string(),
            owner = "ab".repeat(32),
        ),
    )
    .unwrap();
    let agent = |command: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
            .arg(command)
            .arg(&settings)
            .output()
            .unwrap()
    };
    assert!(
        agent("init").status.success(),
        "the agent's identity is made"
    );
    let listed = agent("groups");
    assert!(listed.status.success(), "{listed:?}");
    assert_eq!(
        String::from_utf8(listed.stdout).unwrap(),
        "The agent is in no groups.\n"
    );
}

// `marmot-agent init` on a home that holds an identity, as MDK's account records say, refuses before
// it opens the home's store, which a newer core would move forward where an older one cannot open
// it (D-159, D-173). A home whose first `init` was stopped before it made an identity is not refused
// (#215): the installer leaves that rule to the core.
#[test]
fn init_refuses_a_home_with_an_identity_before_it_opens_its_store() {
    let dir = tempfile::tempdir().unwrap();
    let (home, settings) = a_home_with_an_identity(dir.path());
    let init = std::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("init")
        .arg(&settings)
        .output()
        .unwrap();
    assert!(!init.status.success());
    assert!(
        String::from_utf8_lossy(&init.stderr).contains("the home already has an identity"),
        "{init:?}"
    );
    let found: Vec<_> = walk(&home)
        .into_iter()
        .map(|p| p.strip_prefix(&home).unwrap().display().to_string())
        .collect();
    assert_eq!(
        found,
        ["accounts", "accounts/agent", "accounts/agent/account.json"],
        "nothing else in the home was made or opened"
    );
}

// It looks once more when it has the home for itself: until then a restore may have put the identity back
// (D-245), and `init` would make another one beside it. Here the accounts come back once the first look is over, which
// MDK's lock file tells, and `init` waits meanwhile for a database that MDK opens next and the test holds.
#[test]
fn init_refuses_an_identity_that_came_back_after_its_first_look() {
    let dir = tempfile::tempdir().unwrap();
    let (home, settings) = a_home_with_an_identity(dir.path());
    let aside = dir.path().join("accounts");
    std::fs::rename(home.join("accounts"), &aside).unwrap();
    marmot_agent::marmot::start_sqlite();
    let held = rusqlite::Connection::open(home.join("shared.sqlite3")).unwrap();
    held.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut init = std::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("init")
        .arg(&settings)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let lock = home.join(marmot_app::MARMOT_ROOT_RUNTIME_LOCK_FILE);
    while !lock.exists() && init.try_wait().unwrap().is_none() {}
    std::fs::rename(&aside, home.join("accounts")).unwrap();
    assert!(init.try_wait().unwrap().is_none(), "it waits");
    drop(held);
    let ended = init.wait_with_output().unwrap();
    let identities = std::fs::read_dir(home.join("accounts")).unwrap().count();
    assert_eq!(identities, 1, "{ended:?}");
    assert!(!ended.status.success());
    assert!(
        String::from_utf8_lossy(&ended.stderr).contains("the home already has an identity"),
        "{ended:?}"
    );
}

/// An account home that holds one identity, as far as MDK's account records say, and the settings of an agent
/// on it.
fn a_home_with_an_identity(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let home = dir.join("agent");
    let record = home.join("accounts/agent/account.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(
        &record,
        format!(
            "{{\"label\":\"agent\",\"account_id_hex\":\"{}\",\"local_signing\":true}}",
            "ab".repeat(32)
        ),
    )
    .unwrap();
    std::fs::set_permissions(&record, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let settings = dir.join("settings.toml");
    std::fs::write(
        &settings,
        format!(
            "home = {home:?}\nrelays = [\"wss://relay.invalid\"]\nowner = \"{owner}\"\n\n[connector]\n",
            home = home.display().to_string(),
            owner = "cd".repeat(32),
        ),
    )
    .unwrap();
    (home, settings)
}

/// Every path under a folder, sorted.
fn walk(folder: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        }
        found.push(path);
    }
    found.sort();
    found
}

/// A group, "Team", of the person and the agent, whose harness has subagents (D-121): the agent was
/// prompted there once, and [`Team::emit`] says what the harness says in that prompt's turn, `t1`
/// of session `s1`.
struct Team {
    world: World,
    core: common::Running,
    harness: Script,
    prompt: marmot_agent_driver::Prompt,
    group: cgka_traits::GroupId,
    hex: String,
    seq: u64,
}

impl Team {
    async fn new() -> Self {
        let mut world = World::new("[codex]\ncwd = \"/unused\"\n").await;
        world.config.full_activity = FullActivity::All;
        world.runtime.start().await.unwrap();
        let subagents = marmot_agent_driver::Capabilities {
            subagents: true,
            ..plain()
        };
        let (driver, harness) = scripted("scripted", subagents);
        let core = world.start(driver);
        let group = (world.runtime)
            .create_group(
                &world.person,
                "Team",
                std::slice::from_ref(&world.agent),
                None,
            )
            .await
            .unwrap()
            .operation
            .expect("the group is made");
        let hex = world.joined(&group).await;
        // A message to a newly made group sometimes does not arrive, which is MDK's matter: it is
        // sent again until the agent has it.
        let mut prompt = None;
        for _ in 0..5 {
            let mention = vec![vec!["p".to_string(), world.agent.clone()]];
            (world.runtime)
                .send_tagged_text(&world.person, &group, "split it up".into(), mention)
                .await
                .unwrap();
            prompt = found_within(10, || harness.prompts().pop()).await;
            if prompt.is_some() {
                break;
            }
        }
        let prompt = prompt.expect("the agent was prompted in the group");
        Self {
            world,
            core,
            harness,
            prompt,
            group,
            hex,
            seq: 0,
        }
    }

    /// The harness says `item` is in `state`, as the work of the subagent whose `task` item is `of`.
    fn emit(&mut self, item: &str, of: Option<&str>, state: State, body: Body, text: &str) {
        use marmot_agent_events::{AgentEvent, Header};
        self.seq += 1;
        let header = Header {
            harness: "scripted".into(),
            session: Some("s1".into()),
            turn: Some("t1".into()),
            subagent: of.map(Into::into),
            item: item.into(),
            seq: self.seq,
            state,
            title: item.into(),
            text: text.into(),
        };
        let prompts = match body {
            Body::Turn(_) => vec![self.prompt.message.clone()],
            _ => Vec::new(),
        };
        let event = AgentEvent::new(header, body, None).unwrap();
        self.harness.emit(marmot_agent_driver::Emitted {
            event,
            chat: Some(self.prompt.chat.id.clone()),
            prompts,
            settles: Vec::new(),
        });
    }

    /// What `account`'s app has of the group now.
    fn timeline(&self, account: &str) -> Vec<marmot_app::TimelineMessageRecord> {
        let query = marmot_app::TimelineMessageQuery {
            group_id_hex: Some(self.hex.clone()),
            ..Default::default()
        };
        (self.world.runtime)
            .timeline_messages_with_query(account, query)
            .map(|page| page.messages)
            .unwrap_or_default()
    }

    /// `account`'s row of the item `item`.
    fn row_of(&self, account: &str, item: &str) -> Option<marmot_app::TimelineMessageRecord> {
        (self.timeline(account).into_iter()).find(|m| {
            m.kind == marmot_agent::carrier::ITEM_KIND
                && m.agent_item.as_ref().is_some_and(|i| i.item_id == item)
        })
    }

    /// The agent's words in `account`'s app: its chat messages and thread comments.
    fn words(&self, account: &str) -> Vec<marmot_app::TimelineMessageRecord> {
        (self.timeline(account).into_iter())
            .filter(|m| m.sender == self.world.agent && matches!(m.kind, 9 | 1111))
            .collect()
    }

    async fn stop(self) {
        self.core.stop().await;
        self.world.runtime.shutdown().await;
    }
}

/// Where a row is in a thread: its root and its parent.
fn place(row: &marmot_app::TimelineMessageRecord) -> Option<(String, String)> {
    let t = row.thread.as_ref()?;
    Some((
        t.root_message_id_hex.clone(),
        t.parent_message_id_hex.clone(),
    ))
}

fn task_body() -> Body {
    Body::Task(marmot_agent_events::body::Task {
        kind: "subagent".into(),
        description: Some("look around".into()),
        subject: None,
    })
}

fn command_body() -> Body {
    use marmot_agent_events::body::{Tool, ToolKind};
    Body::Tool(Tool {
        kind: ToolKind::Command,
        name: "shell".into(),
        command: Some("ls".into()),
        cwd: None,
        exit_code: None,
        duration_ms: None,
        output: None,
        changes: Vec::new(),
        query: None,
        path: None,
        input: None,
        error: None,
    })
}

fn words_body() -> Body {
    Body::Message(marmot_agent_events::body::Message::default())
}

// A subagent's work reaches a person in its thread, through MDK (D-121, D-122): the subagent's
// `task` item is a row in the main chat, everything it does is in a thread under it, a nested
// subagent's work in the same tree under its own `task` item, and its words are a thread message
// that does not alert. Someone added to the chat while the subagents work sees each item from its
// next edit, in its thread, as having started earlier (D-124, D-133).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subagents_work_reaches_a_person_in_its_thread() {
    let mut team = Team::new().await;
    let world = &team.world;
    let setup = marmot_app::AccountSetupRequest {
        default_relays: vec![cgka_traits::TransportEndpoint(world.relay.clone())],
        bootstrap_relays: vec![cgka_traits::TransportEndpoint(world.relay.clone())],
        publish_initial_key_package: true,
        ..marmot_app::AccountSetupRequest::default()
    };
    let late = (world.runtime.create_identity(setup).await.unwrap())
        .account
        .account_id_hex;
    (world.marmot.app)
        .set_local_notifications_enabled(&world.person, true)
        .unwrap();
    let mut alerts = world.runtime.subscribe_notifications().unwrap();
    let person = world.person.clone();
    team.emit("turn", None, State::Running, turn(), "Working");
    team.emit("task:a", None, State::Running, task_body(), "look around");
    team.emit(
        "cmd:a",
        Some("task:a"),
        State::Running,
        command_body(),
        "ls",
    );
    team.emit(
        "w:a",
        Some("task:a"),
        State::Done,
        words_body(),
        "found two files",
    );
    team.emit(
        "task:b",
        Some("task:a"),
        State::Running,
        task_body(),
        "look deeper",
    );
    team.emit(
        "cmd:b",
        Some("task:b"),
        State::Running,
        command_body(),
        "ls -R",
    );

    // The person's app has each item as the agent sent it, in its place.
    let rows: Vec<marmot_app::TimelineMessageRecord> = eventually(|| {
        let rows: Vec<_> = ["task:a", "cmd:a", "task:b", "cmd:b"]
            .iter()
            .map(|item| team.row_of(&person, item))
            .collect::<Option<_>>()?;
        Some(rows)
    })
    .await;
    let [task_a, cmd_a, task_b, cmd_b] = <[_; 4]>::try_from(rows).ok().unwrap();
    let a = task_a.message_id_hex.clone();
    let b = task_b.message_id_hex.clone();
    assert_eq!(
        place(&task_a),
        None,
        "the top-level task item is in the main chat"
    );
    assert_eq!(place(&cmd_a), Some((a.clone(), a.clone())));
    assert_eq!(
        place(&task_b),
        Some((a.clone(), a.clone())),
        "in the outer thread"
    );
    assert_eq!(
        place(&cmd_b),
        Some((a.clone(), b.clone())),
        "under the nested task item"
    );
    // The subagent's words are a thread message under its task item.
    let said = eventually(|| {
        (team.timeline(&person).into_iter()).find(|m| m.plaintext == "found two files")
    })
    .await;
    assert_eq!(said.kind, 1111);
    assert_eq!(place(&said), Some((a.clone(), a.clone())));
    // The agent's words in its own thread alert nobody (D-122).
    let alerted = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let update = alerts.recv().await.expect("notifications");
            if update.message_id_hex.as_deref() == Some(said.message_id_hex.as_str()) {
                return update;
            }
        }
    });
    assert!(alerted.await.is_err(), "the subagent's words alerted");

    // Someone joins while the subagents work, and gets what comes after.
    let world = &team.world;
    (world.runtime)
        .invite_members(&world.person, &team.group, std::slice::from_ref(&late))
        .await
        .unwrap();
    let mut accepted = false;
    for _ in 0..300 {
        if world
            .runtime
            .accept_group_invite(&late, &team.group)
            .await
            .is_ok()
        {
            accepted = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(accepted, "the late joiner accepted the invitation");
    // Its copy of the group must have the agent's next edits: wait for a message of the person's.
    world.say(&team.group, "welcome").await;
    eventually(|| {
        (team.timeline(&late).iter())
            .any(|m| m.plaintext == "welcome")
            .then_some(())
    })
    .await;
    team.emit(
        "cmd:b",
        Some("task:b"),
        State::Done,
        command_body(),
        "ls -R",
    );
    team.emit(
        "task:b",
        Some("task:a"),
        State::Done,
        task_body(),
        "look deeper",
    );
    team.emit("cmd:a", Some("task:a"), State::Done, command_body(), "ls");
    team.emit("task:a", None, State::Done, task_body(), "look around");
    team.emit("turn", None, State::Done, turn(), "Done");
    let seen: Vec<marmot_app::TimelineMessageRecord> = eventually(|| {
        let rows: Vec<_> = ["task:a", "cmd:a", "task:b", "cmd:b"]
            .iter()
            .map(|item| team.row_of(&late, item))
            .collect::<Option<_>>()?;
        rows.iter()
            .all(|r| r.agent_item.as_ref().is_some_and(|i| i.version == 2))
            .then_some(rows)
    })
    .await;
    for row in &seen {
        assert!(row.agent_item_first_event_missing, "shown from its edit");
        assert_eq!(row.message_id_hex.len(), 64);
    }
    let [task_a, cmd_a, task_b, cmd_b] = <[_; 4]>::try_from(seen).ok().unwrap();
    assert_eq!(
        task_a.message_id_hex, a,
        "the row is the item's, at its first event's id"
    );
    assert_eq!(place(&task_a), None);
    // An edit names its root alone: the late joiner has each item in the outer thread.
    for row in [&cmd_a, &task_b, &cmd_b] {
        assert_eq!(place(row).map(|p| p.0), Some(a.clone()), "in the thread");
    }
    team.stop().await;
}

// A later version of a subagent's words, which are a thread message, reaches the person as MDK's
// edit of that message: MDK keeps no edit of a thread message under a token, and takes its plain
// edit (D-142). The words went out once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_later_version_of_a_subagents_words_is_mdks_edit_of_its_thread_message() {
    let mut team = Team::new().await;
    let person = team.world.person.clone();
    team.emit("turn", None, State::Running, turn(), "Working");
    team.emit("task:a", None, State::Running, task_body(), "look around");
    team.emit(
        "w:a",
        Some("task:a"),
        State::Done,
        words_body(),
        "found two files",
    );
    let first =
        eventually(|| (team.words(&person).into_iter()).find(|m| m.plaintext == "found two files"))
            .await;
    assert_eq!(first.kind, 1111);
    team.emit(
        "w:a",
        Some("task:a"),
        State::Done,
        words_body(),
        "found three files",
    );
    eventually(|| {
        let words = team.words(&person);
        (words.len() == 1 && words[0].plaintext == "found three files").then_some(())
    })
    .await;
    let words = team.words(&person);
    assert_eq!(
        words[0].message_id_hex, first.message_id_hex,
        "edited in place"
    );
    assert_eq!(place(&words[0]), place(&first), "in its thread");
    team.stop().await;
}

// In a chat whose messages disappear, a subagent's `task` item can be gone when the subagent
// speaks: MDK has nothing to place the thread message by, and does not take it. The words go in
// the main chat as the agent's words, and stay there: a later version is MDK's edit of that chat
// message. Nothing is lost, and the chat is told of no failure (D-142).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subagents_words_after_its_task_item_disappeared_go_in_the_main_chat() {
    use marmot_agent::carrier::read_item;
    let mut team = Team::new().await;
    let person = team.world.person.clone();
    let group = GroupKey(team.hex.clone());
    messages_last(&team.world, &group, 60).await;
    team.emit("turn", None, State::Running, turn(), "Working");
    team.emit("task:a", None, State::Running, task_body(), "look around");
    let task = eventually(|| team.row_of(&person, "task:a")).await;
    // Only once MDK is done with it: a send MDK still has queued could go out again after the
    // sweep deletes its token (#96).
    team.world.nothing_queued().await;
    disappears(&team.world, &group, &task.message_id_hex).await;

    team.emit(
        "w:a",
        Some("task:a"),
        State::Done,
        words_body(),
        "late words",
    );
    let said =
        eventually(|| (team.words(&person).into_iter()).find(|m| m.plaintext == "late words"))
            .await;
    assert_eq!((said.kind, place(&said)), (9, None), "in the main chat");
    team.emit(
        "w:a",
        Some("task:a"),
        State::Done,
        words_body(),
        "late words, again",
    );
    eventually(|| {
        let words = team.words(&person);
        (words.len() == 1 && words[0].plaintext == "late words, again").then_some(())
    })
    .await;
    let failed = (team.timeline(&person).into_iter())
        .filter(|m| m.sender == team.world.agent)
        .filter_map(|m| read_item(m.kind, &m.plaintext, &m.tags))
        .filter(|r| matches!(r.item.event.body(), Body::Notice(_)))
        .count();
    assert_eq!(failed, 0, "nothing failed");
    team.stop().await;
}

// A nested subagent's words stay in the thread when the thread's root, the outer `task` item, has
// disappeared and the nested one has not, as when disappearing messages were turned off in between.
// MDK takes the root's kind and author from the nested item's own tags and places the words by
// them, so the core never meets the text it has for a root it cannot make out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_nested_subagents_words_stay_in_a_thread_whose_root_disappeared() {
    let mut team = Team::new().await;
    let person = team.world.person.clone();
    let group = GroupKey(team.hex.clone());
    messages_last(&team.world, &group, 60).await;
    team.emit("turn", None, State::Running, turn(), "Working");
    team.emit("task:a", None, State::Running, task_body(), "look around");
    let outer = eventually(|| team.row_of(&person, "task:a")).await;
    team.world.nothing_queued().await;
    messages_last(&team.world, &group, 0).await;
    team.emit(
        "task:b",
        Some("task:a"),
        State::Running,
        task_body(),
        "look deeper",
    );
    let nested = eventually(|| team.row_of(&person, "task:b")).await;
    team.world.nothing_queued().await;
    disappears(&team.world, &group, &outer.message_id_hex).await;

    team.emit("w:b", Some("task:b"), State::Done, words_body(), "found it");
    let said =
        eventually(|| (team.words(&person).into_iter()).find(|m| m.plaintext == "found it")).await;
    assert_eq!(said.kind, 1111);
    assert_eq!(
        place(&said),
        Some((outer.message_id_hex, nested.message_id_hex)),
        "under the nested task item"
    );
    team.stop().await;
}

// D-175 and D-176 through MDK: a group the agent joins is sent its session item before anyone
// prompts, naming no session, with who may approve read from MDK's member list; a restart sends it
// nothing again. A member whose own session item MDK delivers is an agent: its mention is no
// prompt, though everyone may prompt, while the person's is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_group_is_sent_its_rights_and_another_agent_is_not_prompted_by() {
    use marmot_agent::carrier::Item;
    use marmot_agent::{Sending, Token};
    use marmot_agent_events::body::{Holders, Session};
    use marmot_agent_events::{AgentEvent, Header};
    let world = World::new("prompt = \"everyone\"\n[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let other = world.someone_else().await;
    let (driver, harness) = scripted("listener", plain());
    let core = world.start(driver);
    let named = (world.runtime)
        .create_group(
            &world.person,
            "Team",
            &[world.agent.clone(), other.clone()],
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("the group is made");
    let hex = world.joined(&named).await;
    let session = |items: Vec<(marmot_agent::EventKey, marmot_agent::carrier::Read)>| {
        (items.into_iter()).find_map(|(_, read)| match read.item.event.body() {
            Body::Session(s) if read.item.event.header().session.is_none() => Some(s.clone()),
            _ => None,
        })
    };
    let shown = eventually(|| session(world.items(&hex))).await;
    let rights = shown.rights.expect("rights shown");
    assert!(matches!(rights.prompt, Holders::Everyone(_)));
    assert!(matches!(&rights.approve, Holders::Members(keys) if *keys == [world.person.clone()]));
    assert_eq!((shown.label, shown.owner), (None, None));

    // The other member's own session item, as its core would send it.
    let theirs = marmot_agent::marmot::Marmot {
        label: other.clone(),
        agent: PubKey(other.clone()),
        ..world.marmot.clone()
    };
    let header = Header {
        harness: "codex".into(),
        session: None,
        turn: None,
        subagent: None,
        item: "core-1".into(),
        seq: 1,
        state: State::Done,
        title: "Session".into(),
        text: "No session has started yet.".into(),
    };
    let body = Body::Session(Session {
        harness_version: "1".into(),
        ..Session::default()
    });
    let item = Sending::Item {
        key: "theirs".into(),
        item: Box::new(Item {
            event: AgentEvent::new(header, body, None).unwrap(),
            version: 1,
            first: None,
            started_by: None,
            settles: Vec::new(),
            thread: None,
        }),
    };
    let token = Token {
        send: "theirs".into(),
        mdk: "theirs".into(),
        edits: None,
        tried_at: None,
    };
    let group = GroupKey(hex.clone());
    accept(&theirs, &group).await;
    let sent = (rules::send(&theirs, &group, &item, &token).await).expect("it went out");
    world.arrived(&named, sent).await;
    world.mention(&other, &named, "you, do this").await;
    world.mention(&world.person, &named, "and you, this").await;
    let prompt = eventually(|| harness.prompts().first().cloned()).await;
    assert_eq!(prompt.text, "and you, this");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(
        harness.prompts().len(),
        1,
        "the other agent's mention is no prompt"
    );
    core.stop().await;

    let (driver, _) = scripted("listener", plain());
    let core = world.start(driver);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    core.stop().await;
    assert_eq!(
        world
            .sent_by_agent(&hex, marmot_agent::carrier::ITEM_KIND)
            .len(),
        1,
        "one session item, sent once and never edited"
    );
    world.runtime.shutdown().await;
}

// #288. Looking up the receiving group in `Marmot::incoming` preserves direct/group classification
// and current MLS member count for accepted groups while ignoring pending, archived, unknown, and
// invalid group IDs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incoming_places_accepted_groups_and_skips_pending_archived_and_unknown() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();

    let direct_id = world
        .runtime
        .start_direct_conversation(&world.person, &world.agent)
        .await
        .unwrap();
    let direct = GroupKey(hex::encode(direct_id.as_slice()));
    accept(&world.marmot, &direct).await;

    let named_id = world
        .runtime
        .create_group(
            &world.person,
            "Team",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("named group is created");
    let named = GroupKey(hex::encode(named_id.as_slice()));
    accept(&world.marmot, &named).await;

    let pending_id = world
        .runtime
        .create_group(
            &world.person,
            "Waiting",
            std::slice::from_ref(&world.agent),
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("pending group is created");
    let pending = GroupKey(hex::encode(pending_id.as_slice()));
    invited(&world.marmot, &pending).await;
    assert!(
        world
            .marmot
            .app
            .group(&world.marmot.label, pending.as_str())
            .unwrap()
            .expect("pending group record exists")
            .pending_confirmation
    );

    let chat_message = |group: &GroupKey, id: &str| marmot_agent::marmot::Message {
        group: group.clone(),
        event: marmot_agent::EventKey(id.into()),
        sender: PubKey(world.person.clone()),
        sender_name: Some("Person".into()),
        kind: 9,
        content: "hello".into(),
        tags: Vec::new(),
        recorded_at: 1,
        received_at: 1,
        order: Some(1),
        source_epoch: None,
    };

    let direct_in = world
        .marmot
        .incoming(chat_message(&direct, "e-direct"))
        .await
        .unwrap();
    let Some(marmot_agent::marmot::Incoming::Heard(direct_heard)) = direct_in else {
        panic!("accepted direct chat should produce Incoming::Heard");
    };
    assert_eq!(direct_heard.chat.group, direct);
    assert!(direct_heard.chat.direct);
    assert_eq!(direct_heard.chat.members, 2);

    let named_in = world
        .marmot
        .incoming(chat_message(&named, "e-named"))
        .await
        .unwrap();
    let Some(marmot_agent::marmot::Incoming::Heard(named_heard)) = named_in else {
        panic!("accepted named group should produce Incoming::Heard");
    };
    assert_eq!(named_heard.chat.group, named);
    assert!(!named_heard.chat.direct);
    assert_eq!(named_heard.chat.members, 2);

    assert!(
        world
            .marmot
            .incoming(chat_message(&pending, "e-pending"))
            .await
            .unwrap()
            .is_none(),
        "pending group must be ignored"
    );

    world
        .runtime
        .set_group_archived(&world.marmot.label, named.as_str(), true)
        .await
        .unwrap();
    assert!(
        world
            .marmot
            .app
            .group(&world.marmot.label, named.as_str())
            .unwrap()
            .expect("archived group record exists")
            .archived
    );
    assert!(
        world
            .marmot
            .incoming(chat_message(&named, "e-archived"))
            .await
            .unwrap()
            .is_none(),
        "archived group must be ignored"
    );

    let unknown = GroupKey("ab".repeat(32));
    assert!(
        world
            .marmot
            .incoming(chat_message(&unknown, "e-unknown"))
            .await
            .unwrap()
            .is_none(),
        "unknown group must be ignored"
    );

    let invalid = GroupKey("not-hex".into());
    assert!(
        world
            .marmot
            .incoming(chat_message(&invalid, "e-invalid"))
            .await
            .unwrap()
            .is_none(),
        "invalid group hex must be ignored"
    );

    world.runtime.shutdown().await;
}

// A Stop that comes late is at least as old as it has been here, though the clock of its sender is
// ahead. Catches one that is taken for new, so that a Stop from before the chat was told that the first
// had no effect counts as one after it (D-247).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_stop_from_a_clock_that_is_ahead_is_not_taken_for_new() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    let group = a_quiet_chat(&world).await;
    let agent = PubKey(world.agent.clone());
    let stop = marmot_agent::carrier::request(&agent, None, &Asked::Interrupt, "Stop");
    let now = unix_second();
    let late = marmot_agent::marmot::Message {
        group,
        event: EventKey("e-stop".into()),
        sender: PubKey(world.person.clone()),
        sender_name: None,
        kind: stop.kind,
        content: stop.content,
        tags: stop.tags,
        recorded_at: now + 3_600,
        received_at: now - 60,
        order: None,
        source_epoch: None,
    };
    let heard = world.marmot.incoming(late).await.unwrap();
    let Some(marmot_agent::marmot::Incoming::Asked(stop)) = heard else {
        panic!("a Stop for the agent");
    };
    assert!(stop.age_secs >= 60, "{} seconds old", stop.age_secs);
    world.runtime.shutdown().await;
}

// Issue #290 / D-175 through MDK: when the core opens an existing chat with no saved read mark
// and `prompt = "everyone"`, a peer agent whose session item is already in local storage is
// recognized during history scan, so its first new mention stays out of the harness while the
// owner's reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_existing_chat_recognizes_a_peer_agent_from_stored_history() {
    use marmot_agent::carrier::Item;
    use marmot_agent::{Sending, Token};
    use marmot_agent_events::body::Session;
    use marmot_agent_events::{AgentEvent, Header};

    let world = World::new("prompt = \"everyone\"\n[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let other = world.someone_else().await;

    let named = (world.runtime)
        .create_group(
            &world.person,
            "Team",
            &[world.agent.clone(), other.clone()],
            None,
        )
        .await
        .unwrap()
        .operation
        .expect("the group is made");
    let hex = hex::encode(named.as_slice());
    let group = GroupKey(hex.clone());

    // Both accounts accept the group before the receiving core has ever started (empty state dir).
    accept(&world.marmot, &group).await;

    let theirs = marmot_agent::marmot::Marmot {
        label: other.clone(),
        agent: PubKey(other.clone()),
        ..world.marmot.clone()
    };
    accept(&theirs, &group).await;

    let header = Header {
        harness: "codex".into(),
        session: None,
        turn: None,
        subagent: None,
        item: "core-1".into(),
        seq: 1,
        state: State::Done,
        title: "Session".into(),
        text: "No session has started yet.".into(),
    };
    let body = Body::Session(Session {
        harness_version: "1".into(),
        ..Session::default()
    });
    let item = Sending::Item {
        key: "theirs".into(),
        item: Box::new(Item {
            event: AgentEvent::new(header, body, None).unwrap(),
            version: 1,
            first: None,
            started_by: None,
            settles: Vec::new(),
            thread: None,
        }),
    };
    let token = Token {
        send: "theirs".into(),
        mdk: "theirs".into(),
        edits: None,
        tried_at: None,
    };
    let sent = (rules::send(&theirs, &group, &item, &token).await).expect("it went out");
    // Wait until the receiving account's storage holds the peer's session item before starting
    // the core, so it is part of local history when the core opens the group for the first time.
    world.arrived(&named, sent).await;

    let (driver, harness) = scripted("listener", plain());
    let core = world.start(driver);
    // Wait for the core to send its own session item to the existing chat, then advance past its
    // subscription second so the new mentions arrive after `since`.
    eventually(|| {
        world
            .sent_by_agent(&hex, marmot_agent::carrier::ITEM_KIND)
            .first()
            .cloned()
    })
    .await;
    at_a_new_second().await;

    // The peer's mention arrives before the owner sends theirs, so the core reads the peer's
    // before the owner's prompt reaches the harness.
    world.mention(&other, &named, "you, do this").await;
    world.mention(&world.person, &named, "and you, this").await;

    let prompt = eventually(|| harness.prompts().first().cloned()).await;
    assert_eq!(prompt.text, "and you, this");
    assert_eq!(
        harness.prompts().len(),
        1,
        "the peer agent's mention stays out of the harness"
    );
    core.stop().await;
    world.runtime.shutdown().await;
}

const PQ_CIPHERSUITE: u16 = 0x0020;
const CLASSICAL_CIPHERSUITE: u16 = 0x0001;

// A brand-new chat created with a freshly initialized agent negotiates the post-quantum
// ciphersuite (0x0020) and delivers prompts and replies end to end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_chat_with_an_agent_is_post_quantum() {
    let world = World::new("[codex]\ncwd = \"/unused\"\n").await;
    world.runtime.start().await.unwrap();
    let core = world.start(echo(Arc::default()));

    let group = world
        .runtime
        .create_group(&world.person, "", std::slice::from_ref(&world.agent), None)
        .await
        .unwrap()
        .operation
        .unwrap();
    let hex = world.joined(&group).await;

    let person_state = world
        .runtime
        .group_mls_state(&world.person, &group)
        .await
        .unwrap();
    let agent_state = world
        .runtime
        .group_mls_state(&world.marmot.label, &group)
        .await
        .unwrap();
    assert_eq!(
        person_state.ciphersuite, PQ_CIPHERSUITE,
        "new chat with agent must use post-quantum ciphersuite 0x0020"
    );
    assert_eq!(
        agent_state.ciphersuite, PQ_CIPHERSUITE,
        "agent must join the post-quantum group on 0x0020"
    );

    world.say(&group, "hello pq").await;
    let reply = eventually(|| {
        world
            .sent_by_agent(&hex, 9)
            .into_iter()
            .find(|m| m.plaintext.contains("echo: hello pq"))
    })
    .await;
    assert!(reply.plaintext.contains("echo: hello pq"));

    core.stop().await;
    world.runtime.shutdown().await;
}

// An agent originally initialized on classical-only MDK (0x0001) automatically publishes its
// post-quantum KeyPackage (0x0020) when reopened with the default config, so new chats with it
// negotiate 0x0020.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_classical_agent_publishes_pq_key_package_on_upgrade() {
    storage_sqlite::relax_storage_for_test_process();
    marmot_agent::marmot::start_sqlite();
    let relay = common::relay().await;
    let url = relay.url().await.to_string();
    let endpoint = cgka_traits::TransportEndpoint(url.clone());

    let person_home = tempfile::tempdir().unwrap();
    let person_app = marmot_app::MarmotApp::with_relay_and_config(
        person_home.path(),
        url.clone(),
        marmot_app::MarmotAppConfig::default().with_allow_loopback_relay_endpoints(true),
    );
    let person_runtime = marmot_app::MarmotAppRuntime::new(person_app);
    let person_setup = marmot_app::AccountSetupRequest {
        default_relays: vec![endpoint.clone()],
        bootstrap_relays: vec![endpoint.clone()],
        publish_initial_key_package: true,
        ..marmot_app::AccountSetupRequest::default()
    };
    let person = person_runtime.create_identity(person_setup).await.unwrap();
    person_runtime.start().await.unwrap();

    // 1. Initialize the agent on classical-only (0x0001), simulating an earlier release.
    let agent_home = tempfile::tempdir().unwrap();
    let agent_id = {
        let account_home = marmot_account::AccountHome::open(agent_home.path());
        let classical_cfg = marmot_app::MarmotAppConfig::default()
            .with_allow_loopback_relay_endpoints(true)
            .with_supported_ciphersuites([CLASSICAL_CIPHERSUITE]);
        let app = marmot_app::MarmotApp::try_with_relays_and_account_home_and_config(
            agent_home.path(),
            vec![url.clone()],
            account_home,
            classical_cfg,
        )
        .unwrap();
        let runtime = marmot_app::MarmotAppRuntime::new(app);
        let setup = marmot_app::AccountSetupRequest {
            default_relays: vec![endpoint.clone()],
            bootstrap_relays: vec![endpoint],
            publish_initial_key_package: true,
            ..marmot_app::AccountSetupRequest::default()
        };
        let made = runtime.create_identity(setup).await.unwrap();
        runtime.shutdown().await;
        made.account.account_id_hex
    };

    // Before upgrade, a new chat with the agent is classical (0x0001).
    let before = person_runtime
        .create_group(
            &person.account.label,
            "",
            std::slice::from_ref(&agent_id),
            None,
        )
        .await
        .unwrap()
        .operation
        .unwrap();
    assert_eq!(
        person_runtime
            .group_mls_state(&person.account.label, &before)
            .await
            .unwrap()
            .ciphersuite,
        CLASSICAL_CIPHERSUITE
    );

    // 2. Reopen the agent's home through `marmot_agent::marmot::open` (default config) and start it.
    let settings = format!(
        "home = {:?}\nrelays = [{url:?}]\nowner = {:?}\nwhite_noise = false\n\
         allow_loopback_relays = true\n[connector]\n",
        agent_home.path(),
        person.account.account_id_hex,
    );
    let config = marmot_agent::config::Config::parse(&settings).unwrap();
    let (_home, _app, agent_runtime) = marmot_agent::marmot::open(&config).unwrap();
    agent_runtime.start().await.unwrap();

    // Once the upgraded agent's open-time maintenance publishes its 0x0020 KeyPackage, a new chat
    // with it negotiates 0x0020.
    let mut upgraded_suite = 0;
    for _ in 0..30 {
        if let Ok(created) = person_runtime
            .create_group(
                &person.account.label,
                "pq-check",
                std::slice::from_ref(&agent_id),
                None,
            )
            .await
            && let Some(group) = created.operation
            && let Ok(state) = person_runtime
                .group_mls_state(&person.account.label, &group)
                .await
            && state.ciphersuite == PQ_CIPHERSUITE
        {
            upgraded_suite = state.ciphersuite;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert_eq!(upgraded_suite, PQ_CIPHERSUITE);

    agent_runtime.shutdown().await;
    person_runtime.shutdown().await;
}
