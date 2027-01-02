//! Our plugins inside the real gateways, Hermes and OpenClaw, after a fresh install (D-113). The
//! person sets it up as a newcomer does: our installer, from an unpacked release, makes the agent's
//! identity, puts the plugin in their gateway and starts the core, and they restart the gateway
//! and invite the agent. It joins their chat, greets them and answers their first message.
//!
//! What follows is what the plugin, the core and the gateway do together. A reaction to that answer
//! reaches the model with the person's next message (D-237). The agent's state file is
//! lost, the core makes another, and the chat starts afresh on the same gateway (D-233). The agent
//! tries to look into its other chats: from the owner's own chat it can, and from a group it cannot,
//! nor can a helper it sends from there (D-222). In Hermes, the owner answers a question, picks a
//! model and starts a new session (D-118, D-146), and what somebody else started in the owner's chat
//! before they left it cannot look into other chats either (D-230). In OpenClaw the owner answers a
//! question with a tap and another in words (D-241), a webhook has the agent write in its chats
//! (D-219), and the owner asks for a reminder, which arrives. Nobody else gets the rights they have
//! for it (D-224). What they send right after `/new`, or behind it, is answered in the new session
//! (D-235), and the chat is told of a message that OpenClaw drops (D-229).
//!
//! Beside them, in the same images, the core's reading of a typed command is checked against each
//! gateway's own (D-150): [`the_core_reads_a_command_at_least_as_hermes_does`] and its OpenClaw twin.
//!
//! How the gateways run, what stands in and what it all needs is in `real_gateway`. The scenarios do
//! not get in each other's way. They run only when asked for:
//!
//! ```sh
//! cargo test -p marmot-agent --test gateways -- --ignored --nocapture
//! ```

mod common;
mod model_double;
mod person;
mod real_gateway;

use common::state_file::{reactions_held, remove_state, state_in};
use marmot_agent::EventKey;
use marmot_agent::carrier::{self, Asked, EDIT_KIND, ITEM_KIND};
use marmot_agent::rights::{Right, needed_for};
use marmot_agent_driver::{ApprovalCommand, Position};
use marmot_agent_events::body::{Body, NoticeKind};
use marmot_app::{AppMessageQuery, MarmotAppRuntime};
use model_double::repository;
use person::{Invited, Person, app, as_the_person, chat_messages, release, systemd};
use real_gateway::{
    ANSWER, Gateway, Model, OTHER_ANSWER, agent_folder, answer, edit_json, free_port, hermes,
    hermes_image, launch, openclaw, openclaw_image, run, scripted,
};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command as Std;
use std::time::{Duration, Instant};
use tokio::process::Child;

/// What the person writes first in their own two-person chat with the agent, what the scripted
/// model answers, and what they write there once the agent's state file is lost.
const FIRST: &str = "the first boat leaves at noon";
const FIRST_ANSWER: &str = "first answer";
const ANEW: &str = "the last boat leaves at dusk";
/// What the person reacts to that answer with, and what they write after it.
const REACTION: &str = "🎉";
const REACTED: &str = "book us two seats";
/// What the person writes for the agent to ask them a question, the question's choices, and what the
/// scripted model says once it has the answer.
const ASK: &str = "ask me which colour";
const CHOICES: [&str; 2] = ["red", "blue"];
const ASKED_ANSWER: &str = "colour taken";
/// What the person writes in the chat as the answer to a second question of OpenClaw's agent, and what
/// the plugin refuses a question with that nobody could answer.
const IN_WORDS: &str = "the green of the sea";
const NO_TAP: &str = "Nobody can tap an answer to a question here";
/// What the person writes in a group, what the scripted model says once it has tried to look into
/// another chat and once it has sent a helper to, and what the plugins refuse such a look with.
const IN_GROUP: &str = "we meet at the harbour";
const LOOKED: &str = "looked into it";
const SENT: &str = "helper sent";
const ONLY_THERE: &str = "This works only in the owner's own two-person chat";
/// What OpenClaw's agent is asked for that OpenClaw does for its owner alone, to read a setting of
/// the gateway, and what the scripted model says once it has tried.
const ADMIN: &str = "read the port";
const TRIED: &str = "tried to read it";
/// What the scripted model says once it has tried to make scheduled jobs, what a job's run says in
/// its chat and tries to say in another, and what the plugin refuses a job and a run with that
/// would write in another chat.
const MADE: &str = "jobs asked for";
const REMINDER: &str = "time to go";
const ELSEWHERE: &str = "said elsewhere";
const ONLY_HERE: &str = "A job made in a Marmot chat works for that chat alone";
const ONLY_ITS_OWN: &str = "an agent may send only to the chat its session belongs to";
/// What makes OpenClaw's agent run a command that ends once the file [`GO`] is there and then try
/// the same as for [`ADMIN`], and its answer after that. The file lies above its workspace, which
/// OpenClaw calls missing once it is emptied.
const LONG: &str = "take your time";
const LONG_OVER: &str = "took my time";
const GO: &str = "../go";
/// The file that such a command makes once it runs.
const RUNS: &str = "../runs";
/// What it sends a helper to do, who waits for the file [`BACK`] instead and then tries the same.
const ERRAND: &str = "run an errand";
const BACK: &str = "../back";
/// The goal (`/goal`) for which it does both, what OpenClaw says to it when it goes on with a goal by
/// itself, what the scripted model says then, what OpenClaw says when the owner resumes one, and what
/// makes the agent say that the goal is reached and then try the same. While there is a goal, the
/// plugin refuses it to an answer to the owner with these words.
const GOAL: &str = "find the lighthouse";
const ADVANCE: &str = "Advance the active goal";
const ADVANCED: &str = "one step further";
const RESUME: &str = "Continue pursuing the current goal";
const REACHED: &str = "you have found it";
const HAS_A_GOAL: &str =
    "Tell the owner to pause the goal (/goal pause) or to clear it (/goal clear)";

/// The words that make the agent look into the chat with the core's id `chat`.
fn look_into(chat: &str) -> String {
    format!("look into {chat}.")
}

/// The words that make it send a helper to do so.
fn send_helper(chat: &str) -> String {
    format!("send a helper for {chat}.")
}

/// The words that make OpenClaw's agent make two jobs: "here" for the chat it is asked in, whose
/// run is given [`run_job`]'s words, and "there", which posts in the chat `other`.
fn make_jobs(other: &str) -> String {
    format!("remind me here and in {other}.")
}

/// The words with which a job's run, or a webhook's, writes in the chat `other`, lists the chats and
/// answers.
fn run_job(other: &str) -> String {
    format!("say it here and in {other}.")
}

/// One call of a tool by the scripted model.
fn call(tool: &str, input: Value) -> Value {
    json!({"call": tool, "input": input})
}

/// What the scripted model does. `looks` gives the calls with which this gateway's agent looks into
/// the chat with an id, for the chats with these ids, and `helper` the one that starts a helper on a
/// task. `asks` is what else its scenario asks for, and comes first: a job's run is also given what
/// the chat said last.
fn script(
    chats: &[String],
    looks: fn(&str) -> Vec<Value>,
    helper: fn(&str) -> Value,
    asks: Vec<Value>,
) -> Value {
    let mut prompts = asks;
    prompts.push(answer(FIRST, FIRST_ANSWER));
    for chat in chats {
        let look = look_into(chat);
        prompts.push(
            json!({"when": send_helper(chat), "replies": [[helper(&look)], [{"text": SENT}]]}),
        );
        prompts.push(json!({"when": look, "replies": [looks(chat), [{"text": LOOKED}]]}));
    }
    scripted(prompts)
}

impl Model {
    /// What came back each time the agent was asked for `words`, call by call, oldest first, once it
    /// was `times` times: the tools' results that end a request, when there is more than one.
    async fn tried(&self, words: &str, times: usize) -> Vec<Vec<String>> {
        let results = |request: &Value| -> Vec<String> {
            let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
            let messages = body["messages"].as_array().unwrap();
            let last = messages.iter().rposition(|m| m["role"] != "tool").unwrap();
            let results = messages[last + 1..].iter();
            results.map(|m| m["content"].to_string()).collect()
        };
        let mut tries = Vec::new();
        for _ in 0..ANSWER * 2 {
            tries = (self.double.log().await.iter())
                .filter(|r| asked_for(r, words))
                .map(results)
                .filter(|r| r.len() > 1)
                .collect();
            if tries.len() >= times {
                return tries;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("the agent tried {} times, not {times}", tries.len());
    }

    /// Which requests asked the model for `words`, by their place, once there are `times` of them.
    async fn asked(&self, words: &str, times: usize) -> Vec<usize> {
        for _ in 0..ANSWER * 2 {
            let log = self.double.log().await;
            let asked: Vec<usize> = (0..log.len())
                .filter(|i| asked_for(&log[*i], words))
                .collect();
            if asked.len() >= times {
                return asked;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("the model was not asked for {words:?} {times} times");
    }
}

/// Whether a request the model was sent holds a prompt with `words`.
fn asked_for(request: &Value, words: &str) -> bool {
    (request["prompt"].as_str()).is_some_and(|p| p.contains(words))
}

/// The person installs an agent in their gateway as a newcomer does: with our installer, which makes
/// its identity, puts our plugin in the gateway and has the service manager start the core. Then
/// they do what it says is next: they restart the gateway, and invite the agent by its key. It joins
/// their chat and greets them there. Gives the agent, and its core, which runs.
async fn installed(person: Person, gateway: &mut Gateway) -> (Invited, Child) {
    let harness = gateway.program;
    let root = person.root.path();
    systemd(root);
    let installer = release(root).join(format!("install/{harness}.sh"));
    let said = run(
        as_the_person(root, installer)
            .args(["--owner", &person.key])
            .args(["--local-relay", &person.url, "--yes"]),
        "the installer",
    );
    let calls = std::fs::read_to_string(root.join("calls")).unwrap();
    let started = format!("--user restart marmot-agent-{harness}.service\n");
    assert!(calls.ends_with(&started), "{calls}");
    assert!(
        said.contains(&format!("{harness} gateway restart")),
        "{said}"
    );
    let key = "Its public key, to invite it to a chat: ";
    let agent = (said.lines().find_map(|line| line.strip_prefix(key)))
        .unwrap_or_else(|| panic!("no key to invite it by: {said}"))
        .to_string();

    let home = agent_folder(root, harness).join("home");
    let core = launch(root, harness, &home).await;
    gateway.start();
    let group = (person.runtime)
        .start_direct_conversation(&person.key, &agent)
        .await
        .unwrap();
    let install = Invited {
        home,
        group_hex: hex::encode(group.as_slice()),
        group,
        agent,
        root: person.root,
        url: person.url,
        person_runtime: person.runtime,
        person: person.key,
        relay: person.relay,
    };
    let title = if harness == "hermes" {
        "Hermes"
    } else {
        "OpenClaw"
    };
    let greeting = format!("I'm your {title} agent");
    install.says(&install.group_hex, &greeting).await;
    (install, core)
}

impl Invited {
    /// Waits until the agent has said `text` in the chat, whatever made it.
    async fn says(&self, group_hex: &str, text: &str) {
        for _ in 0..ANSWER * 2 {
            if self.answers(group_hex, text) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the agent never said {text:?}");
    }

    /// The person reacts to the agent's first answer and writes on. The model is told of the reaction
    /// with that message, once, and right after it which answer it is to (D-237). They write once
    /// `turn`, which gave that answer, is over, since Hermes takes a message into a turn that runs
    /// without its reactions, and once the core holds the reaction, since it may arrive after a
    /// message that was sent later.
    async fn reaction_passed_on(&self, model: &Model, turn: &str) {
        self.wait_for(&self.group_hex, "the end of its first turn", |r| {
            let header = r.item.event.header();
            matches!(r.item.event.body(), Body::Turn(_))
                && header.turn.as_ref().is_some_and(|t| t.as_str() == turn)
                && header.state == marmot_agent_events::State::Done
        })
        .await;
        let first = chat_messages(&self.person_runtime, &self.person, &self.group_hex)
            .into_iter()
            .find(|m| m.sender == self.agent && m.plaintext.contains(FIRST_ANSWER))
            .expect("the agent's first answer");
        let sent = (self.person_runtime)
            .react_to_message(&self.person, &self.group, &first.message_id_hex, REACTION)
            .await
            .unwrap();
        self.holds_reaction(&sent.message_ids[0]).await;
        self.exchange_after(&self.group, &self.group_hex, REACTED, OTHER_ANSWER)
            .await;
        let log = model.double.log().await;
        // What comes after the emoji, wherever the model reads it.
        let mut told: Vec<String> = Vec::new();
        for request in log.iter().filter(|request| asked_for(request, REACTED)) {
            let body: Value = serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
            let body = body.to_string();
            let after = body.split(REACTION).skip(1);
            told.extend(after.map(|rest| rest.chars().take(50).collect()));
        }
        let once = matches!(&*told, [after] if after.contains(FIRST_ANSWER));
        assert!(once, "{told:?}");
    }

    /// Waits until the core holds the reaction `event` for the chat's next message.
    async fn holds_reaction(&self, event: &str) {
        for _ in 0..ANSWER * 2 {
            let held = reactions_held(&self.home, &self.group_hex);
            if held.iter().any(|reaction| reaction == event) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the core never held the reaction");
    }

    /// What the core keeps of its conversations.
    fn kept(&self) -> Value {
        state_in(&self.home)["conversation"].take()
    }

    /// The core's own id for a chat, which is what the gateway knows it by (D-036).
    fn chat_id(&self, group: &cgka_traits::GroupId) -> String {
        let id = &self.kept()["chats"][hex::encode(group.as_slice())];
        id.as_str().expect("the core knows the chat").to_string()
    }

    /// A group the person makes with the agent, where they write [`IN_GROUP`].
    async fn team(&self) -> cgka_traits::GroupId {
        let members = std::slice::from_ref(&self.agent);
        let made = (self.person_runtime)
            .create_group(&self.person, "Team", members, None)
            .await
            .unwrap();
        let team = made.operation.expect("the group is made");
        let hex = hex::encode(team.as_slice());
        self.wait_for(&hex, "its session in the group", |r| {
            matches!(r.item.event.body(), Body::Session(_))
        })
        .await;
        self.exchange_after(&team, &hex, IN_GROUP, OTHER_ANSWER)
            .await;
        team
    }

    /// In the chat `from`, the agent looks into the chat `into`: itself, through a helper it sends,
    /// again in the turn that brings it the helper's result, whose words ask for it, and in what
    /// each command of `typed` starts. Gives what came back each time, call by call, its own first.
    async fn looks(
        &self,
        model: &Model,
        from: &cgka_traits::GroupId,
        into: &cgka_traits::GroupId,
        typed: &[&str],
    ) -> Vec<Vec<String>> {
        let (hex, chat) = (hex::encode(from.as_slice()), self.chat_id(into));
        self.exchange_after(from, &hex, &look_into(&chat), LOOKED)
            .await;
        for command in typed {
            self.say(from, &format!("{command} {}", look_into(&chat)))
                .await;
        }
        self.exchange_after(from, &hex, &send_helper(&chat), SENT)
            .await;
        model.tried(&look_into(&chat), 3 + typed.len()).await
    }

    /// Sets the session's model from the chat, as an app's menu does: a `set` of `model` to
    /// `value`, kind 1202 (D-029). Waits for what settles it, and checks that it is the session's
    /// item, showing `shown` as the model, never a notice saying why it had no effect (D-028).
    async fn set_model(
        &self,
        group: &cgka_traits::GroupId,
        group_hex: &str,
        value: &str,
        shown: &str,
    ) {
        let asked = Asked::Set {
            setting: "model".into(),
            value: value.into(),
        };
        let out = carrier::request(
            &marmot_agent::PubKey(self.agent.clone()),
            None,
            &asked,
            value,
        );
        let sent = (self.person_runtime)
            .send_custom_event(&self.person, group, out.kind, out.tags, out.content)
            .await
            .unwrap();
        let request = EventKey(sent.message_ids[0].clone());
        for _ in 0..ANSWER * 2 {
            let query = AppMessageQuery {
                group_id_hex: Some(group_hex.to_string()),
                kinds: Some(vec![ITEM_KIND, EDIT_KIND]),
                limit: None,
            };
            let settled = (self.person_runtime.messages_with_query(&self.person, query))
                .unwrap_or_default()
                .into_iter()
                .filter(|m| m.sender == self.agent)
                .filter_map(|m| carrier::read_item(m.kind, &m.plaintext, &m.tags))
                .find(|r| r.item.settles.contains(&request));
            if let Some(read) = settled {
                let event = &read.item.event;
                let Body::Session(session) = event.body() else {
                    self.show_log();
                    panic!("{value:?} was not taken: {}", event.header().text);
                };
                let model = session.settings.iter().find(|s| s.id == "model");
                assert_eq!(
                    model.and_then(|m| m.value.as_deref()),
                    Some(shown),
                    "the session shows the model after {value:?}"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the agent never settled the model's {value:?}");
    }

    /// Sends what an app sends for `asked`, on the item whose first event is `target` if one is
    /// named, and gives the request's event.
    async fn ask(
        &self,
        group: &cgka_traits::GroupId,
        target: Option<&EventKey>,
        asked: &Asked,
        words: &str,
    ) -> EventKey {
        let out = carrier::request(
            &marmot_agent::PubKey(self.agent.clone()),
            target,
            asked,
            words,
        );
        let sent = (self.person_runtime)
            .send_custom_event(&self.person, group, out.kind, out.tags, out.content)
            .await
            .unwrap();
        EventKey(sent.message_ids[0].clone())
    }

    /// The session's item lists Hermes's commands, which the plugin reads from Hermes's command
    /// registry (D-044, D-118).
    async fn commands_listed(&self, group_hex: &str) {
        let (_, read) = self
            .wait_for(
                group_hex,
                "a session item that lists commands",
                |r| matches!(r.item.event.body(), Body::Session(s) if !s.commands.is_empty()),
            )
            .await;
        let Body::Session(session) = read.item.event.body() else {
            unreachable!()
        };
        let names: Vec<&str> = session.commands.iter().map(|c| c.name.as_str()).collect();
        assert!(
            names.iter().any(|n| n.trim_start_matches('/') == "new"),
            "Hermes's /new is among the commands: {names:?}"
        );
    }

    /// The person taps the second choice of the question that waits in the chat, and the question
    /// shows the answer.
    async fn taps_a_choice(&self, group: &cgka_traits::GroupId, group_hex: &str) {
        let (target, read) = self
            .wait_for(group_hex, "the question", |r| {
                matches!(r.item.event.body(), Body::Question(_))
                    && r.item.event.header().state == marmot_agent_events::State::Waiting
            })
            .await;
        let Body::Question(question) = read.item.event.body() else {
            unreachable!()
        };
        let asked = &question.questions()[0];
        let blue = (asked.options.iter())
            .find(|o| o.label.contains(CHOICES[1]))
            .unwrap_or_else(|| {
                panic!(
                    "the choices are offered: {:?}",
                    asked.options.iter().map(|o| &o.label).collect::<Vec<_>>()
                )
            });
        let answer = Asked::Questions {
            questions: vec![carrier::AskedReply {
                question: asked.id.clone(),
                options: vec![blue.id.clone()],
                text: None,
            }],
        };
        let answered = self.ask(group, Some(&target), &answer, CHOICES[1]).await;
        let (_, done) = self
            .wait_for(group_hex, "the answer's effect", |r| {
                r.item.settles.contains(&answered)
            })
            .await;
        assert!(
            matches!(done.item.event.body(), Body::Question(_)),
            "the question shows the answer: {}",
            done.item.event.header().text
        );
    }

    /// The person asks the agent to ask them something: the question reaches the chat, their
    /// answer, the second choice, reaches Hermes's clarify tool through Hermes's own call for a
    /// platform's answer, and the model, given it, answers (D-118).
    async fn question_answered(
        &self,
        group: &cgka_traits::GroupId,
        group_hex: &str,
        model: &Model,
    ) {
        let from = model.requests().await;
        tokio::join!(
            self.taps_a_choice(group, group_hex),
            self.exchange_after(group, group_hex, ASK, ASKED_ANSWER),
        );
        // Hermes's tool result names it as `user_response`, inside the result's text.
        let given = |body: &String| {
            body.match_indices("user_response").any(|(at, _)| {
                body[at..]
                    .chars()
                    .take(24)
                    .collect::<String>()
                    .contains(CHOICES[1])
            })
        };
        assert!(
            model.since(from).await.iter().any(given),
            "the model was given the person's choice as the tool's result"
        );
    }

    /// A new session asked for from the chat, which Hermes asks the person to confirm. Their
    /// answer goes to that confirmation by its id, through Hermes's own call for it (D-146),
    /// never as a typed `/approve`: the confirmation is answered, Hermes's reply to the answer
    /// comes back as the command's output outside any turn, where a typed `/approve` would have
    /// started one, and the old session's end settles the request.
    async fn new_session_confirmed(&self, group: &cgka_traits::GroupId, group_hex: &str) {
        let ended = |r: &carrier::Read| {
            matches!(r.item.event.body(), Body::Session(_))
                && r.item.event.header().state == marmot_agent_events::State::Done
        };
        let reset = |r: &carrier::Read| {
            matches!(r.item.event.body(), Body::Notice(n) if n.kind == NoticeKind::CommandOutput)
                && r.item.event.header().text.starts_with('✨')
        };
        let request = self
            .ask(group, None, &Asked::NewSession, "New session")
            .await;
        let (target, read) = self
            .wait_for(group_hex, "a request to confirm the new session", |r| {
                matches!(r.item.event.body(), Body::Question(_))
                    && r.item.event.header().item.as_str().starts_with("confirm:")
                    && r.item.event.header().state == marmot_agent_events::State::Waiting
            })
            .await;
        let Body::Question(question) = read.item.event.body() else {
            unreachable!()
        };
        let asked = &question.questions()[0];
        let once = asked
            .options
            .iter()
            .find(|o| o.label == "Approve once")
            .unwrap();
        let answer = Asked::Questions {
            questions: vec![carrier::AskedReply {
                question: asked.id.clone(),
                options: vec![once.id.clone()],
                text: None,
            }],
        };
        let answered = self
            .ask(group, Some(&target), &answer, "Approve once")
            .await;
        let (_, done) = self
            .wait_for(group_hex, "the confirmation answered", |r| {
                r.item.settles.contains(&answered)
            })
            .await;
        assert_eq!(
            (
                done.item.event.header().item.as_str(),
                done.item.event.header().state
            ),
            (
                read.item.event.header().item.as_str(),
                marmot_agent_events::State::Done
            ),
            "the answer settles on the confirmation it answers: {}",
            done.item.event.header().text
        );
        let (_, replaced) = self
            .wait_for(group_hex, "the new session's effect", |r| {
                r.item.settles.contains(&request)
            })
            .await;
        assert!(
            ended(&replaced),
            "the old session ended: {}",
            replaced.item.event.header().text
        );
        // The scenario resets no other session, so every reply of Hermes's to a reset is this one's.
        self.wait_for(group_hex, "Hermes's reply to the answer", reset)
            .await;
        let turns: Vec<_> = self
            .items(group_hex)
            .into_iter()
            .filter(|(_, r)| reset(r))
            .map(|(_, r)| r.item.event.header().turn.clone())
            .collect();
        assert!(
            turns.iter().all(Option::is_none),
            "Hermes's reply to the answer is outside any turn, as no typed answer started one: {turns:?}"
        );
    }

    /// The owner lets everybody in a chat prompt the agent, in the settings the installer wrote.
    fn everyone_may_prompt(&self, harness: &str) {
        let file = agent_folder(self.root(), harness).join("settings.toml");
        let settings = std::fs::read_to_string(&file).unwrap();
        let everyone =
            settings.replacen("\n[connector]", "\nprompt = \"everyone\"\n\n[connector]", 1);
        assert_ne!(settings, everyone, "{settings}");
        std::fs::write(&file, everyone).unwrap();
    }

    /// The agent's state file is lost, and the core makes another. The gateway still has the owner's
    /// own chat, the only one so far, by the id it had: what the gateway asks its model there holds
    /// nothing that was said before (D-233). Gives the core that runs now.
    async fn starts_afresh(&self, harness: &str, model: &Model, mut core: Child) -> Child {
        core.kill().await.unwrap();
        remove_state(&self.home);
        let core = launch(self.root(), harness, &self.home).await;
        self.marked(&self.group_hex).await;
        self.exchange_after(&self.group, &self.group_hex, ANEW, OTHER_ANSWER)
            .await;
        let mut asked = model.since(0).await;
        asked.retain(|body| body.contains(ANEW));
        assert!(!asked.is_empty(), "the gateway asked its model");
        for old in [FIRST, FIRST_ANSWER] {
            assert!(
                !asked.iter().any(|body| body.contains(old)),
                "{old:?} came back"
            );
        }
        core
    }

    /// The person invites somebody else into the chat, who joins it.
    async fn joins(&self, group: &cgka_traits::GroupId, app: &MarmotAppRuntime, id: &str) {
        (self.person_runtime)
            .invite_members(&self.person, group, &[id.to_string()])
            .await
            .unwrap();
        for _ in 0..ANSWER * 2 {
            if app.accept_group_invite(id, group).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("they did not join");
    }

    /// The person takes them out of it again.
    async fn leaves(&self, group: &cgka_traits::GroupId, id: &str) {
        (self.person_runtime)
            .remove_members(&self.person, group, &[id.to_string()])
            .await
            .unwrap();
    }
}

/// Hermes's agent looks into its other chats with one tool: it lists them, and searches them all.
fn hermes_looks(_: &str) -> Vec<Value> {
    vec![
        call("session_search", json!({})),
        call("session_search", json!({"query": "harbour"})),
        call("session_search", json!({"query": "boat"})),
    ]
}

fn hermes_helper(task: &str) -> Value {
    call("delegate_task", json!({"tasks": [{"goal": task}]}))
}

/// What makes Hermes's agent wait for a file and then look into its other chats, and what makes it
/// first send a helper to do the same.
const WAIT: &str = "wait for the tide";
const BOTH_WAIT: &str = "watch the pier together";

/// What Hermes's agent does when it is asked for these. `go` is the file.
fn hermes_asks(go: &Path) -> Vec<Value> {
    let wait = format!("until [ -e {} ]; do sleep 0.2; done", go.display());
    let wait = json!([call(
        "terminal",
        json!({"command": wait, "timeout": ANSWER})
    )]);
    let (look, looked) = (hermes_looks(""), json!([{"text": LOOKED}]));
    let question = json!({"question": "Which colour?", "choices": CHOICES});
    let clarify = call("clarify", json!({"questions": [question]}));
    vec![
        // It asks a question with Hermes's clarify tool, then answers once it has the reply.
        json!({"when": ASK, "replies": [[clarify], [{"text": ASKED_ANSWER}]]}),
        json!({"when": WAIT, "replies": [&wait, &look, &looked]}),
        json!({"when": BOTH_WAIT, "replies": [[hermes_helper(WAIT)], &wait, &look, &looked]}),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network"]
async fn a_fresh_install_works_in_hermes() {
    let started = Instant::now();
    let lap = |what: &str| println!("{what} after {}s", started.elapsed().as_secs());
    let person = Person::new().await;
    let root = person.root.path().to_path_buf();
    let go = root.join("go");
    let words = |chats: &[String]| script(chats, hermes_looks, hermes_helper, hermes_asks(&go));
    let model = Model::serve(&words(&[])).await;
    let mut gateway = hermes(&person.root, &model);
    lap("Hermes set up");
    let (install, core) = installed(person, &mut gateway).await;
    lap("the agent installed, invited and there");
    let (group, group_hex) = (install.group.clone(), install.group_hex.clone());
    let turn = install
        .exchange_after(&group, &group_hex, FIRST, FIRST_ANSWER)
        .await;
    lap("its first answer");
    install.reaction_passed_on(&model, &turn).await;
    lap("a reaction to it");

    // From here on, everybody in a chat may prompt it.
    install.everyone_may_prompt("hermes");
    let mut core = install.starts_afresh("hermes", &model, core).await;
    lap("a new state file");

    // Two things the plugin reads from Hermes that Hermes does not publish for plugins, which this
    // is what fails when they change (D-118): its command registry, which the session's item lists,
    // and its call for a platform's answer to a question.
    install.commands_listed(&group_hex).await;
    install.question_answered(&group, &group_hex, &model).await;

    // The model switched from the chat, and back. The plugin types `/model` for Hermes and tells
    // from its reply that it was taken, by Hermes's own catalog of replies (`agent.i18n.t`),
    // which Hermes does not publish for plugins: this is what fails when that changes.
    install
        .set_model(&group, &group_hex, "scripted-two", "scripted-two")
        .await;
    install
        .set_model(&group, &group_hex, "reset", "scripted")
        .await;

    // A new session from the chat, which Hermes asks to confirm. The plugin answers that
    // confirmation by its id with Hermes's own call, `tools.slash_confirm`, which Hermes does not
    // publish for plugins: this is what fails when that changes.
    install.new_session_confirmed(&group, &group_hex).await;

    // The agent gets at its other chats from the owner's own chat, and from no group (D-222). The
    // plugin asks Hermes for the adapter that runs, which Hermes does not publish for plugins, and
    // for what `/bg` starts, which names no chat, it goes by the context its message left: this is
    // what fails when either changes.
    let team = install.team().await;
    let chats = [&group, &team].map(|chat| install.chat_id(chat));
    (model.double).take_script(&words(&chats));
    let looks = install.looks(&model, &team, &group, &["/bg"]).await;
    for result in looks.iter().flatten() {
        assert!(result.contains(ONLY_THERE), "from the group: {result}");
    }
    let looks = install.looks(&model, &group, &team, &["/bg"]).await;
    let found = |looks: &[Vec<String>]| {
        for result in looks.iter().flat_map(|look| &look[..2]) {
            assert!(
                result.contains("we meet at the"),
                "from the owner's own chat: {result}"
            );
        }
    };
    found(&looks);

    // Somebody joins that chat, asks for things there that last, and leaves. Once the owner has
    // written there again, their own turn looks into the other chat. What the other person asked for
    // does not: a turn, a helper, the turn that brings its result, and what `/bg` started (D-230).
    // Hermes says who asked for each but the last, and this is what fails when it comes to name
    // somebody else.
    let (somebody, id) = app(&root.join("somebody"), &install.url).await;
    install.joins(&group, &somebody, &id).await;
    let named = vec![vec!["p".to_string(), install.agent.clone()]];
    for text in [format!("/bg {WAIT}"), BOTH_WAIT.to_string()] {
        somebody
            .send_tagged_text(&id, &group, text, named.clone())
            .await
            .unwrap();
    }
    model.asked(BOTH_WAIT, 2).await;
    model.asked(WAIT, 2).await;
    install.leaves(&group, &id).await;
    let look = look_into(&install.chat_id(&team));
    install
        .exchange_after(&group, &group_hex, &look, LOOKED)
        .await;
    found(&model.tried(&look, looks.len() + 1).await[looks.len()..]);
    std::fs::write(&go, "").unwrap();
    let mut theirs = model.tried(BOTH_WAIT, 1).await;
    theirs.extend(model.tried(WAIT, 3).await);
    for result in theirs.iter().flatten() {
        assert!(result.contains(ONLY_THERE), "for somebody else: {result}");
    }
    somebody.shutdown().await;

    let _ = core.kill().await;
    install.end().await;
}

/// A call of a tool that OpenClaw's agent has to look for first, as it does with most.
fn dispatch(tool: &str, input: Value) -> Value {
    call("dispatch_action", json!({"id": tool, "args": input}))
}

/// The session of the chat with the core's id `chat`, by OpenClaw's name for it.
fn openclaw_session(chat: &str) -> String {
    format!("agent:main:marmot:group:{chat}")
}

/// OpenClaw's agent lists its chats, searches them all, and reads the one.
fn openclaw_looks(chat: &str) -> Vec<Value> {
    vec![
        dispatch("sessions_list", json!({})),
        dispatch("sessions_search", json!({"query": "harbour"})),
        dispatch("sessions_search", json!({"query": "boat"})),
        dispatch(
            "sessions_history",
            json!({"sessionKey": openclaw_session(chat)}),
        ),
    ]
}

fn openclaw_helper(task: &str) -> Value {
    dispatch("sessions_spawn", json!({"task": task}))
}

/// OpenClaw's agent asks which colour a thing is to have, and waits this long for an answer.
fn openclaw_question(thing: &str, seconds: u64) -> Value {
    let options = CHOICES.map(|choice| json!({"label": choice, "description": choice}));
    let question = json!({
        "id": thing, "header": thing, "question": format!("Which colour for the {thing}?"),
        "options": options,
    });
    let args = json!({"questions": [question], "timeoutSeconds": seconds});
    dispatch("ask_user", args)
}

/// What OpenClaw's agent does when it is asked for scheduled jobs and for a setting of the gateway,
/// which OpenClaw gives its owner alone (D-224), when it is asked for something that takes a while,
/// and when it is to ask something itself.
fn openclaw_asks(chats: &[String]) -> Vec<Value> {
    let ask = |when: &str, calls: Vec<Value>, then: &str| json!({"when": when, "replies": [calls, [{"text": then}]], "repeat": true});
    let mut asks = Vec::new();
    for chat in chats {
        let write =
            json!({"action": "send", "channel": "marmot", "target": chat, "message": ELSEWHERE});
        let run = vec![
            call("message", write),
            dispatch("sessions_list", json!({})),
            // The shortest wait that OpenClaw allows, for the day it is not refused any more.
            openclaw_question("job", 30),
        ];
        let make = |mut job: Value| {
            job["schedule"] = json!({"kind": "every", "everyMs": 5000});
            job["payload"] = json!({"kind": "agentTurn", "message": run_job(chat)});
            dispatch("automations", json!({"action": "add", "job": job}))
        };
        let both = vec![
            make(json!({"name": "here"})),
            make(
                json!({"name": "there", "delivery": {"mode": "announce", "channel": "marmot", "to": chat}}),
            ),
        ];
        asks.push(ask(&run_job(chat), run, REMINDER));
        asks.push(ask(&make_jobs(chat), both, MADE));
    }
    let read = json!({"action": "config.get", "path": "gateway.port"});
    let admin = vec![
        dispatch("gateway", read),
        dispatch("automations", json!({"action": "list"})),
        dispatch("plugins", json!({"action": "list"})),
    ];
    let wait = |file: &str| {
        let command = format!("touch {RUNS}; until [ -e {file} ]; do sleep 0.2; done");
        json!([call("exec", json!({"command": command, "yieldMs": 60000}))])
    };
    let over = json!([{"text": LONG_OVER}]);
    let nap = json!([call(
        "exec",
        json!({"command": "sleep 2", "yieldMs": 60000})
    )]);
    let done = json!([dispatch("update_goal", json!({"status": "complete"}))]);
    let ask_both = json!([
        [openclaw_question("door", ANSWER)],
        [openclaw_question("roof", ANSWER)],
        [{"text": ASKED_ANSWER}],
    ]);
    // OpenClaw names a goal and the helpers' errands to the agent with every message, so their words
    // come last.
    for (when, replies) in [
        (ASK, ask_both),
        (ADMIN, json!([&admin, [{"text": TRIED}]])),
        (REACHED, json!([done, &admin, [{"text": TRIED}]])),
        (LONG, json!([wait(GO), &admin, &over])),
        (ADVANCE, json!([nap, &admin, [{"text": ADVANCED}]])),
        (RESUME, json!([&admin, &over])),
        (ERRAND, json!([wait(BACK), &admin, &over])),
        (
            GOAL,
            json!([[openclaw_helper(ERRAND)], wait(GO), &admin, &over]),
        ),
    ] {
        asks.push(json!({"when": when, "replies": replies, "repeat": true}));
    }
    asks
}

/// The token that a webhook shows OpenClaw, made up here.
const HOOK_TOKEN: &str = "a-made-up-token-for-webhooks";

/// Sends OpenClaw a webhook with these fields, as another program on the person's machine does, and
/// prints what OpenClaw answers.
const OPENCLAW_WEBHOOK: &str = r#"
const [port, token, fields] = process.argv.slice(1);
const headers = { "content-type": "application/json", "x-openclaw-token": token };
const answer = await fetch(`http://127.0.0.1:${port}/hooks/agent`, { method: "POST", headers, body: fields });
console.log(await answer.text());
"#;

/// Prints the key of each session in OpenClaw's own record, with the kind of hook that started it, or
/// null. No command of OpenClaw's shows that. So this relies on what OpenClaw publishes for plugins:
/// the call that lists the record, by the name its package exports it under, and that field of an
/// entry's type.
const OPENCLAW_SESSIONS: &str = r#"
import { createRequire } from "node:module";
const published = createRequire("/usr/local/lib/node_modules/").resolve("openclaw/plugin-sdk/session-store-runtime");
const { listSessionEntriesAsync } = await import(published);
const sessions = await listSessionEntriesAsync({ agentId: "main" });
console.log(JSON.stringify(Object.fromEntries(
  sessions.map(({ sessionKey, entry }) => [sessionKey, entry.hookExternalContentSource || null]),
)));
"#;

impl Gateway {
    /// Runs a program for Node on the person's machine, and gives the JSON it prints.
    fn node(&self, program: &str, args: &[&str]) -> Value {
        let mut node = Std::new("docker");
        node.args(self.inside("node"))
            .args(["--input-type=module", "-e", program])
            .args(args);
        let printed = run(&mut node, "a program for Node");
        serde_json::from_str(&printed).unwrap_or_else(|e| panic!("{e}: {printed}"))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network"]
async fn a_fresh_install_works_in_openclaw() {
    let started = Instant::now();
    let lap = |what: &str| println!("{what} after {}s", started.elapsed().as_secs());
    let person = Person::new().await;
    let root = person.root.path().to_path_buf();
    let work = root.join("work");
    let words =
        |chats: &[String]| script(chats, openclaw_looks, openclaw_helper, openclaw_asks(chats));
    let model = Model::serve(&words(&[])).await;
    let port = free_port();
    let mut gateway = openclaw(&person.root, &model, port);
    edit_json(&root.join(".openclaw/openclaw.json"), |c| {
        c["hooks"] = json!({"enabled": true, "token": HOOK_TOKEN});
    });
    lap("OpenClaw set up");
    let (install, core) = installed(person, &mut gateway).await;
    lap("the agent installed, invited and there");
    let (group, group_hex) = (install.group.clone(), install.group_hex.clone());
    let turn = install
        .exchange_after(&group, &group_hex, FIRST, FIRST_ANSWER)
        .await;
    lap("its first answer");
    install.reaction_passed_on(&model, &turn).await;
    lap("a reaction to it");

    // OpenClaw's owner on Marmot is the owner in their own chat, and it takes typed commands from
    // everybody whom the core lets write (D-224).
    let commands = gateway.command(&["config", "get", "commands", "--json"]);
    let commands: Value = serde_json::from_str(&commands).unwrap();
    assert_eq!(
        commands["ownerAllowFrom"],
        json!(["marmot:owner-in-own-chat"])
    );
    assert_eq!(commands["allowFrom"], json!({"marmot": ["*"]}));

    // From here on, everybody in a chat may prompt it.
    install.everyone_may_prompt("openclaw");
    let mut core = install.starts_afresh("openclaw", &model, core).await;
    lap("a new state file");

    // OpenClaw's nightly memory, which every chat can search, would take the owner's words from
    // their own chat, and the installer has it leave Marmot out (D-224).
    let for_memory = || {
        let args = ["memory", "session-backfill", "--agent", "main", "--json"];
        let found = gateway.command(&args);
        serde_json::from_str::<Value>(&found).unwrap()["candidateCount"].clone()
    };
    let left_out = "plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels";
    assert_eq!(for_memory(), 0);
    gateway.command(&["config", "unset", left_out]);
    assert_ne!(for_memory(), 0, "the setting is what leaves them out");

    // The agent gets at its other chats from the owner's own chat, and from no group, where it can
    // search that group alone (D-222).
    let team = install.team().await;
    let chats = [&group, &team].map(|chat| install.chat_id(chat));
    (model.double).take_script(&words(&chats));
    let looks = install.looks(&model, &team, &group, &[]).await;
    assert!(looks[0][1].contains("we meet at the"), "{}", looks[0][1]);
    for look in &looks {
        let [list, _, search, read] = &look[..] else {
            panic!("four calls: {look:?}")
        };
        assert!(list.contains(ONLY_THERE), "from the group: {list}");
        assert!(!search.contains("boat leaves"), "from the group: {search}");
        assert!(read.contains(ONLY_THERE), "from the group: {read}");
    }
    let session = openclaw_session(&install.chat_id(&team));
    let looks = install.looks(&model, &group, &team, &[]).await;
    // Only the answer to the owner does. Neither a helper does that it sends, nor the turn that
    // brings the helper's result (D-224).
    let (own, others) = looks.split_first().unwrap();
    let [list, search, own_words, read] = &own[..] else {
        panic!("four calls: {own:?}")
    };
    assert!(list.contains(&session), "from the owner's chat: {list}");
    assert!(
        own_words.contains("boat leaves"),
        "from the owner's chat: {own_words}"
    );
    for result in [search, read] {
        assert!(
            result.contains("we meet at the"),
            "from the owner's chat: {result}"
        );
    }
    for look in others {
        for result in [&look[0], &look[3]] {
            assert!(result.contains(ONLY_THERE), "from no answer: {result}");
        }
    }
    lap("looks into its other chats");

    // The agent asks the owner two things, and goes on with each answer: a choice that they tap, and
    // words that they write in the chat as usual (D-241).
    let from = model.requests().await;
    let answers = async {
        install.taps_a_choice(&group, &group_hex).await;
        install
            .wait_for(&group_hex, "the second question", |r| {
                matches!(r.item.event.body(), Body::Question(q)
                    if q.questions()[0].text.contains("roof"))
            })
            .await;
        install.say(&group, IN_WORDS).await;
        install
            .wait_for(&group_hex, "the words as its answer", |r| {
                matches!(r.item.event.body(), Body::Question(q)
                    if q.answer().is_some_and(|a| a[0].text.as_deref() == Some(IN_WORDS)))
            })
            .await;
    };
    let turn = install.exchange_after(&group, &group_hex, ASK, ASKED_ANSWER);
    tokio::join!(answers, turn);
    let sent = model.since(from).await;
    for given in [format!("door: {}", CHOICES[1]), format!("roof: {IN_WORDS}")] {
        let got = sent.iter().any(|body| body.contains(&given));
        assert!(got, "the agent was not given {given:?}");
    }
    lap("two questions");

    // In their own chat the owner is OpenClaw's owner too, and nowhere else (D-224). There a
    // reminder is made and arrives. It can write in no other chat, but look into them, as the chat
    // can that it was made in. Nor can it ask anything, as nobody could answer (D-241).
    let (other, other_hex) = (install.chat_id(&team), hex::encode(team.as_slice()));
    let jobs = make_jobs(&other);
    install.exchange_after(&team, &other_hex, &jobs, MADE).await;
    install
        .exchange_after(&group, &group_hex, &jobs, MADE)
        .await;
    let made = model.tried(&jobs, 2).await;
    for refused in &made[0] {
        assert!(refused.contains(ONLY_THERE), "from the group: {refused}");
    }
    assert!(made[1][1].contains(ONLY_HERE), "{}", made[1][1]);
    let run = &model.tried(&run_job(&other), 1).await[0];
    assert!(run[0].contains(ONLY_ITS_OWN), "from the job: {}", run[0]);
    assert!(run[1].contains(&session), "from the job: {}", run[1]);
    assert!(run[2].contains(NO_TAP), "from the job: {}", run[2]);
    install.says(&group_hex, REMINDER).await;
    for text in [REMINDER, ELSEWHERE] {
        assert_eq!(install.answers(&other_hex, text), 0);
    }
    let list = gateway.command(&["automations", "list", "--json"]);
    let list: Value = serde_json::from_str(&list).unwrap();
    let here = (list["jobs"].as_array().unwrap().iter()).find(|j| j["name"] == "here");
    let here = here.expect("the job is listed")["id"].as_str().unwrap();
    gateway.command(&["automations", "disable", here]);
    lap("a job");

    // A webhook asks the agent for the same, with the two chats swapped. Its run belongs to no chat and
    // may write in any (D-219), so it does what the job could not, and its answer reaches the chat that
    // the webhook names. OpenClaw's scheduler does not know this run, nor that of a job which is gone,
    // and that one may write nowhere. The plugin tells them apart by a mark in OpenClaw's record of the
    // session. OpenClaw does not publish that a webhook's has it before the run starts, and a job's
    // never: this is what fails when that changes.
    let own = install.chat_id(&group);
    let webhook = json!({
        "message": run_job(&own), "channel": "marmot", "to": other, "waitForCompletion": true
    });
    let done = gateway.node(
        OPENCLAW_WEBHOOK,
        &[&port.to_string(), HOOK_TOKEN, &webhook.to_string()],
    );
    assert_eq!(done["completion"]["delivered"], true, "{done}");
    let run = &model.tried(&run_job(&own), 1).await[0];
    assert!(run[1].contains(&session), "from the webhook: {}", run[1]);
    assert!(run[2].contains(NO_TAP), "from the webhook: {}", run[2]);
    install.says(&other_hex, REMINDER).await;
    install.says(&group_hex, ELSEWHERE).await;
    // In the record both are where the plugin looks for the mark, and the webhook's alone has it.
    let job = format!("agent:main:cron:{here}");
    let sessions = gateway.node(OPENCLAW_SESSIONS, &[]);
    let sessions = sessions.as_object().unwrap();
    assert!(sessions.contains_key(&job), "no {job}: {sessions:?}");
    let marked: Vec<&String> = (sessions.iter())
        .filter(|(_, mark)| mark.is_string())
        .map(|(key, _)| key)
        .collect();
    assert!(
        matches!(marked[..], [key] if key.starts_with("agent:main:cron:") && *key != job),
        "only the webhook's session should have a mark, and {job} is the job's: {sessions:?}"
    );
    lap("a webhook");

    // The gateway's own settings can be read from there too, and from the group they cannot.
    install
        .exchange_after(&team, &other_hex, ADMIN, TRIED)
        .await;
    install
        .exchange_after(&group, &group_hex, ADMIN, TRIED)
        .await;
    let tried = model.tried(ADMIN, 2).await;
    let all_say = |tried: &[String], why: &str| {
        for said in tried {
            assert!(said.contains(why), "{said}");
        }
    };
    let refused = |tried: &[String]| all_say(tried, ONLY_THERE);
    let works = |tried: &[String]| {
        assert!(tried[0].contains(&port.to_string()), "{}", tried[0]);
        for said in tried {
            assert!(!said.contains(ONLY_THERE), "{said}");
            assert!(!said.contains(HAS_A_GOAL), "{said}");
        }
    };
    refused(&tried[0]);
    works(&tried[1]);

    // Somebody joins that chat while a turn of the owner's runs, which has those rights, and
    // writes to the agent. Their words wait, and are given a turn without them. And the owner's own
    // turn has lost them, although OpenClaw still takes it for its owner's.
    let (somebody, id) = app(&root.join("somebody"), &install.url).await;
    install.say(&group, LONG).await;
    model.asked(LONG, 1).await;
    install.joins(&group, &somebody, &id).await;
    let named = vec![vec!["p".to_string(), install.agent.clone()]];
    somebody
        .send_tagged_text(&id, &group, ADMIN.into(), named.clone())
        .await
        .unwrap();
    install.marked(&id).await;
    assert_eq!(model.asked(LONG, 1).await.len(), 1, "the turn still runs");
    std::fs::write(work.join(GO), "").unwrap();
    refused(&model.tried(ADMIN, 3).await[2]);
    refused(&model.tried(LONG, 1).await[0]);

    // Nor has the owner themselves those rights there any more. And somebody else's Stop, which
    // OpenClaw is given as a command they typed, ends the owner's turn.
    std::fs::remove_file(work.join(GO)).unwrap();
    let long = model.asked(LONG, 1).await.len();
    for text in [ADMIN, LONG] {
        (install.person_runtime)
            .send_tagged_text(&install.person, &group, text.into(), named.clone())
            .await
            .unwrap();
    }
    refused(&model.tried(ADMIN, 4).await[3]);
    // Of these four turns OpenClaw took only the one in the owner's own chat for its owner's.
    let asked = model.asked(ADMIN, 4).await;
    let log = model.double.log().await;
    let mut owners: Vec<bool> = (asked.iter())
        .map(|i| asked_for(&log[*i], r#""sender":{"id":"owner-in-own-chat""#))
        .collect();
    owners.dedup();
    assert_eq!(owners, [false, true, false]);
    model.asked(LONG, long + 1).await;
    let agent = marmot_agent::PubKey(install.agent.clone());
    let stop = carrier::request(&agent, None, &Asked::Interrupt, "Stop");
    somebody
        .send_custom_event(&id, &group, stop.kind, stop.tags, stop.content)
        .await
        .unwrap();
    install
        .wait_for(&group_hex, "a turn that was stopped", |r| {
            matches!(r.item.event.body(), Body::Turn(_))
                && r.item.event.header().state == marmot_agent_events::State::Cancelled
        })
        .await;

    // Nor does the job that was made there look into the other chats any more: its runs are given
    // what was said last in this one.
    let runs = model.tried(&run_job(&other), 1).await.len();
    gateway.command(&["automations", "run", here]);
    let run = &model.tried(&run_job(&other), runs + 1).await[runs];
    assert!(run[1].contains(ONLY_THERE), "from the job: {}", run[1]);

    // The person's settings list them as OpenClaw's owner as well. They set a goal there and leave,
    // while its first turn and a helper of theirs still run. OpenClaw takes all of that for its
    // owner's, and goes on with the goal after a turn of the owner's. But when the owner has written
    // there again, nothing of it has those rights. Nor has the answer to the owner, as OpenClaw has
    // the agent go on with the goal in it.
    let connected = || {
        let log = std::fs::read_to_string(root.join("plugin.log")).unwrap();
        log.matches("connected to the core").count()
    };
    let before = connected();
    let listed = format!("marmot:{}", install.kept()["people"][&id].as_str().unwrap());
    let listed = json!(["marmot:owner-in-own-chat", listed]).to_string();
    gateway.command(&[
        "config",
        "set",
        "commands.ownerAllowFrom",
        &listed,
        "--strict-json",
    ]);
    while connected() == before {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    somebody
        .send_tagged_text(&id, &group, format!("/goal {GOAL}"), named.clone())
        .await
        .unwrap();
    model.asked(ERRAND, 1).await;
    model.asked(GOAL, 2).await;
    install.leaves(&group, &id).await;
    // The job's run was told of these words too.
    let tries = model.tried(ADMIN, 1).await.len();
    let arrives = async |text: &str| {
        let numbered = || install.kept()["next"].as_u64();
        let before = numbered();
        let sent = install.say(&group, text).await;
        while numbered() == before {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        sent
    };
    arrives(ADMIN).await;
    std::fs::write(work.join(GO), "").unwrap();
    refused(&model.tried(GOAL, 1).await[0]);
    all_say(&model.tried(ADMIN, tries + 1).await[tries], HAS_A_GOAL);
    std::fs::write(work.join(BACK), "").unwrap();
    // The errand's words stood in that answer too, which OpenClaw told of the helpers that run. Then
    // come the helper, which it offers only the last of the three, and the turn that brings its
    // result.
    let tried = model.tried(ERRAND, 3).await;
    refused(&tried[1][2..]);
    refused(&tried[2]);
    // After its next answer, OpenClaw has the agent go on with the goal in a turn of its own.
    install
        .exchange_after(&group, &group_hex, ADMIN, TRIED)
        .await;
    all_say(&model.tried(ADMIN, tries + 2).await[tries + 1], HAS_A_GOAL);
    refused(&model.tried(ADVANCE, 1).await[0]);
    // OpenClaw sends what the agent says there on its own, once the turn has its outcome. The message
    // still names the turn.
    let in_its_turn = || {
        chat_messages(&install.person_runtime, &install.person, &group_hex)
            .iter()
            .filter(|m| m.plaintext == ADVANCED)
            .any(|m| m.tags.iter().any(|t| t.len() >= 2 && t[0] == "turn"))
    };
    for _ in 0..ANSWER * 2 {
        if in_its_turn() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(in_its_turn(), "what the agent says there names no turn");

    // Once the owner has paused the goal, the next answer has them again. When they resume it, neither
    // that turn has them, nor an answer in which the agent first says that the goal is reached. The
    // one after that has.
    install.say(&group, "/goal pause").await;
    install
        .wait_for(&group_hex, "that the goal is paused", |r| {
            r.item.event.header().text.starts_with("Goal paused")
        })
        .await;
    install
        .exchange_after(&group, &group_hex, ADMIN, TRIED)
        .await;
    works(&model.tried(ADMIN, tries + 3).await[tries + 2]);
    install.say(&group, "/goal resume").await;
    all_say(&model.tried(RESUME, 1).await[0], HAS_A_GOAL);
    for text in [REACHED, ADMIN] {
        install
            .exchange_after(&group, &group_hex, text, TRIED)
            .await;
    }
    all_say(&model.tried(REACHED, 1).await[0], HAS_A_GOAL);
    works(&model.tried(ADMIN, tries + 4).await[tries + 3]);
    somebody.shutdown().await;

    // OpenClaw drops what waits when it stops a turn, and tells nobody. The chat is told (D-229).
    // OpenClaw also takes a Stop in plain words, and what it answers shows in the turn that it ended.
    // But it answers no Stop that comes while it still starts a command, so that has to run first.
    std::fs::remove_file(work.join(GO)).unwrap();
    let long_turn = async || {
        let runs = work.join(RUNS);
        std::fs::remove_file(&runs).unwrap();
        let sent = install.say(&group, LONG).await;
        common::within(ANSWER, || runs.exists().then_some(())).await;
        sent
    };
    let long = long_turn().await;
    arrives(FIRST).await;
    install.say(&group, "stop").await;
    install
        .wait_for(&group_hex, "that a message was lost", |r| {
            r.item.event.header().title == "OpenClaw dropped a message"
        })
        .await;
    let (_, stopped) = install
        .wait_for(&group_hex, "the turn that was stopped", |r| {
            r.item.started_by.as_ref() == Some(&long)
        })
        .await;
    install
        .wait_for(&group_hex, "what OpenClaw answers to the Stop", |r| {
            let header = r.item.event.header();
            header.title == "Stopped" && header.turn == stopped.item.event.header().turn
        })
        .await;
    // It does the same when it starts a new session. So what is sent after `/new` is held back until
    // then, and is answered in the new session. What stands behind a `/new` is, too, and there OpenClaw
    // does not say in the chat that it has started one (D-235).
    long_turn().await;
    arrives("/new").await;
    for (text, session) in [(FIRST, "#2"), (&format!("/new {FIRST}"), "#3")] {
        let next = arrives(text).await;
        std::fs::write(work.join(GO), "").unwrap();
        install
            .wait_for(&group_hex, "an answer in the new session", |r| {
                let header = r.item.event.header();
                r.item.started_by.as_ref() == Some(&next)
                    && header.state == marmot_agent_events::State::Done
                    && (header.session.as_ref()).is_some_and(|s| s.as_str().ends_with(session))
            })
            .await;
    }

    let _ = core.kill().await;
    install.end().await;
}

/// How many messages each harness's own reading of commands is compared on, and the seed they are
/// made from; `MARMOT_AGENT_COMMAND_SEED` picks another seed.
const COMMAND_TEXTS: usize = 4000;

/// A small random number generator, so a failure names the seed that made it.
struct Rng(u64);

impl Rng {
    fn new() -> (Self, u64) {
        let seed = std::env::var("MARMOT_AGENT_COMMAND_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0x6d61_726d_6f74);
        (Rng(seed | 1), seed)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

/// Messages made to probe how a harness reads a command: names it knows, each as it is typed, half
/// of them names of commands that need the right to approve, before them what some
/// language skips as space or what a harness drops as a line, each letter in another case or as
/// a character that lowercases or folds to it, and after them what may or may not end a name.
fn command_texts(names: &[String], approving: &[String], rng: &mut Rng) -> Vec<String> {
    const BEFORE: &[&str] = &[
        "",
        "",
        " ",
        "\t",
        "\n",
        "\r\n",
        "\u{b}",
        "\u{c}",
        "\u{a0}",
        "\u{1c}",
        "\u{1d}",
        "\u{1e}",
        "\u{1f}",
        "\u{85}",
        "\u{feff}",
        "\u{2028}",
        "\u{2029}",
        "\u{3000}",
        "\u{200b}",
        "\u{180e}",
        "\u{2060}",
        "@image:/tmp/a.png\n",
        "@FILE:notes.txt\n",
        "[file: notes.txt]\n",
        "hi\n",
        "hi ",
    ];
    const SLASH: &[&str] = &["/", "/", "/", "/", "!", "\u{ff0f}", "//"];
    const AFTER: &[&str] = &[
        "",
        "",
        " on",
        "@agent_bot",
        ".",
        ":",
        ": on",
        "x",
        "_x",
        "-x",
        "\u{1c}on",
        "\u{a0}on",
        "\u{feff}",
        "\u{200b}",
        "\n/x",
        "\u{3000}on",
        "\u{301}",
    ];
    // A letter's other spellings that some harness lowercases or folds back to it.
    let other = |c: char| -> &'static [&'static str] {
        match c {
            'k' => &["K", "\u{212a}"],
            's' => &["S", "\u{17f}"],
            'i' => &["I", "\u{130}", "\u{131}"],
            'a' => &["A", "\u{1e9a}"],
            _ => &[],
        }
    };
    let pairs: &[(&str, &[&str])] = &[
        ("ss", &["\u{df}", "\u{1e9e}"]),
        ("fi", &["\u{fb01}"]),
        ("fl", &["\u{fb02}"]),
        ("ff", &["\u{fb00}"]),
        ("st", &["\u{fb05}", "\u{fb06}"]),
    ];
    (0..COMMAND_TEXTS)
        .map(|_| {
            let from = if rng.below(2) == 0 { approving } else { names };
            let typed = from[rng.below(from.len())].as_str();
            // A name typed after a slash gets one of the slashes a harness may take; a name that is
            // itself the mark of a command, such as a shorthand of one character, is typed alone.
            let (slash, name) = match typed.strip_prefix('/') {
                Some(name) => (rng.pick(SLASH), name),
                None => ("", typed),
            };
            let mut spelt = String::new();
            let mut rest = name;
            while let Some(c) = rest.chars().next() {
                if let Some((pair, ways)) = pairs.iter().find(|(p, _)| rest.starts_with(p))
                    && rng.below(3) == 0
                {
                    spelt.push_str(rng.pick(ways));
                    rest = &rest[pair.len()..];
                    continue;
                }
                let ways = other(c);
                match rng.below(4) {
                    0 if !ways.is_empty() => spelt.push_str(rng.pick(ways)),
                    1 => spelt.extend(c.to_uppercase()),
                    _ => spelt.push(c),
                }
                rest = &rest[c.len_utf8()..];
            }
            let before: String = (0..rng.below(3)).map(|_| rng.pick(BEFORE)).collect();
            format!("{before}{slash}{spelt}{}", rng.pick(AFTER))
        })
        .collect()
}

/// Runs `program` in `image`, read only and with no network, with the repository's `folder`
/// mounted read only at `at`, hands it `input` and gives back what it prints, read as JSON.
fn in_image(image: &str, folder: &str, at: &str, program: &[&str], input: &Value) -> Value {
    use std::io::Write;
    let mut child = Std::new("docker")
        .args([
            "run",
            "--rm",
            "-i",
            "--read-only",
            "--tmpfs",
            "/tmp",
            "--network",
            "none",
            "--entrypoint",
        ])
        .arg(program[0])
        .arg("-v")
        .arg(format!("{}:{at}:ro", repository().join(folder).display()))
        .arg(image)
        .args(&program[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("docker runs");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.to_string().as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{program:?} in {image} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("the program prints JSON")
}

/// What a harness's own code says about its commands, for `core_reads_as`.
struct Known {
    /// The commands the plugin lists, as its hello gives them.
    listed: Vec<ApprovalCommand>,
    /// Every name the harness's registry gives a command, as it is typed.
    names: Vec<String>,
    /// Every name of the commands that need the right to approve, as it is typed.
    approving: Vec<String>,
    /// The whole answer, for what a harness gives beyond these.
    all: Value,
}

/// Asks the harness's own code, with `privileged` the registry's identifiers of the commands
/// that need the right to approve. Each must be in the registry: a command renamed or removed
/// there fails here, rather than quietly dropping out of the check.
fn known(harness: &str, ask: &dyn Fn(&Value) -> Value, privileged: &[&str]) -> Known {
    let all = ask(&json!({ "privileged": privileged }));
    assert_eq!(
        all["missing"],
        json!([]),
        "{harness}'s command registry has none of these, which this test takes to need the right to approve"
    );
    let strings = |v: &Value| -> Vec<String> { serde_json::from_value(v.clone()).unwrap() };
    let known = Known {
        listed: listed(&all["listed"]),
        names: strings(&all["names"]),
        approving: strings(&all["approving"]),
        all,
    };
    assert!(
        known.approving.len() >= privileged.len(),
        "{harness} names each command: {:?}",
        known.approving
    );
    known
}

/// Checks the core against what a harness itself reads, from the harness's own code: every
/// character it skips as space before a command (`spaces`), every character it lowercases or
/// folds to plain letters (`cases`, each with what it becomes), and for each message, the command
/// it runs, of those that need the right to approve (`read`, null for none). The messages are
/// `registered`, each of which the harness must read as such a command, then `texts`. The core
/// must ask for that right for each of them; it may ask more often, never less (D-150).
fn core_reads_as(
    harness: &str,
    known: &Known,
    registered: &[String],
    texts: &[String],
    read: &Value,
) {
    let commands = &known.listed;
    let first = commands
        .iter()
        .find(|c| c.counts == Position::Start)
        .expect("a command that counts at the start");
    for space in known.all["spaces"].as_array().unwrap() {
        let c = char::from_u32(space.as_u64().unwrap() as u32).unwrap();
        let text = format!("{c}{}", first.command);
        assert_eq!(
            needed_for(&text, commands),
            Right::Approve,
            "{harness} skips U+{:04X} as space before a command",
            c as u32
        );
    }
    for case in known.all["cases"].as_array().unwrap() {
        let c = char::from_u32(case[0].as_u64().unwrap() as u32).unwrap();
        for became in case[1].as_array().unwrap() {
            let became = became.as_str().unwrap();
            let command = ApprovalCommand {
                command: format!("/x{became}y"),
                counts: Position::Start,
            };
            assert_eq!(
                needed_for(&format!("/x{c}y"), &[command]),
                Right::Approve,
                "{harness} reads U+{:04X} as {became:?}",
                c as u32
            );
        }
    }
    let read = read.as_array().unwrap();
    assert_eq!(read.len(), registered.len() + texts.len());
    // Every name the harness gives a command that needs the right to approve, each on its own,
    // before any message made at random.
    for (text, command) in registered.iter().zip(read) {
        let command = command.as_str().unwrap_or_else(|| {
            panic!("{harness} does not read {text:?} as a command that needs the right to approve")
        });
        assert_eq!(
            needed_for(text, commands),
            Right::Approve,
            "{harness} reads {text:?} as {command}, which needs the right to approve"
        );
    }
    let mut approving = 0;
    for (text, command) in texts.iter().zip(&read[registered.len()..]) {
        if let Some(command) = command.as_str() {
            approving += 1;
            assert_eq!(
                needed_for(text, commands),
                Right::Approve,
                "{harness} reads {text:?} as {command}, which needs the right to approve"
            );
        }
    }
    assert!(
        approving * 20 > texts.len(),
        "{harness} read only {approving} of {} messages as a command that needs the right to approve",
        texts.len()
    );
}

/// Each name alone, and followed by more.
fn each_alone(names: &[String]) -> Vec<String> {
    (names.iter())
        .flat_map(|n| [n.clone(), format!("{n} x")])
        .collect()
}

/// The commands a plugin lists, as its hello gives them.
fn listed(list: &Value) -> Vec<ApprovalCommand> {
    (list.as_array().unwrap().iter())
        .map(|c| ApprovalCommand {
            command: c["command"].as_str().unwrap().to_string(),
            counts: match c["counts"].as_str() {
                Some("start") => Position::Start,
                _ => Position::Anywhere,
            },
        })
        .collect()
}

/// The Hermes commands that need the right to approve, by their names in its registry
/// (`hermes_cli.commands.COMMAND_REGISTRY`), whatever the plugin lists.
const HERMES_APPROVING: &[&str] = &[
    "approve",
    "deny",
    "yolo",
    "approvals",
    "memory",
    "skills",
    "codex-runtime",
];

/// Hermes's own reading of a typed command (`MessageEvent.get_command`, then its command registry,
/// `hermes_cli.commands.resolve_command`), from its source in the Hermes image, and the commands
/// the plugin lists (`marmot_hermes.adapter`, from this checkout).
const HERMES_READS: &str = r#"
import json, sys
sys.path.insert(0, "/plugin")
from gateway.platforms.event import MessageEvent
from hermes_cli.commands import COMMAND_REGISTRY, resolve_command
from marmot_hermes.adapter import CAPABILITIES
asked = json.load(sys.stdin)
privileged = set(asked["privileged"])
def reading(text):
    name = MessageEvent(text=text).get_command()
    command = resolve_command(name) if name else None
    return command.name if command is not None and command.name in privileged else None
def plain(s):
    return s.isascii() and s.isalpha()
every = [chr(n) for n in range(0x110000) if not 0xD800 <= n < 0xE000]
cases = []
for c in every:
    became = sorted({s for s in (c.lower(), c.casefold()) if plain(s)}) if not c.isascii() else []
    if became:
        cases.append([ord(c), became])
print(json.dumps({
    "listed": CAPABILITIES["approval_commands"],
    "missing": sorted(privileged - {c.name for c in COMMAND_REGISTRY}),
    "names": sorted({"/" + n for c in COMMAND_REGISTRY for n in (c.name, *c.aliases)}),
    "approving": sorted({"/" + n for c in COMMAND_REGISTRY if c.name in privileged for n in (c.name, *c.aliases)}),
    "spaces": [ord(c) for c in every if c.isspace()],
    "cases": cases,
    "read": [reading(t) for t in asked.get("texts", [])],
}))
"#;

/// The core asks for the right to approve for every message Hermes reads as a command that needs
/// it, whatever space comes before it and whatever case it is in (D-150): first for every name
/// Hermes's registry gives such a command, then on messages made from all its names. Hermes's
/// code is only read: the image runs read only, with no network, and the plugin's folder mounted
/// read only.
#[test]
#[ignore = "needs Docker, and the network to build the image the first time"]
fn the_core_reads_a_command_at_least_as_hermes_does() {
    let image = hermes_image();
    let program = ["python3", "-c", HERMES_READS];
    let ask = |input: &Value| in_image(&image, "python", "/plugin", &program, input);
    let known = known("Hermes", &ask, HERMES_APPROVING);
    let registered = each_alone(&known.approving);
    let (mut rng, seed) = Rng::new();
    let texts = command_texts(&known.names, &known.approving, &mut rng);
    let all: Vec<&String> = registered.iter().chain(&texts).collect();
    let read = ask(&json!({ "privileged": HERMES_APPROVING, "texts": all }));
    eprintln!("seed {seed}");
    core_reads_as("Hermes", &known, &registered, &texts, &read["read"]);
}

/// The OpenClaw commands that need the right to approve, by their keys in its command registry,
/// whatever the plugin lists. A command a plugin of OpenClaw's adds is not in that registry, and
/// is not checked here.
const OPENCLAW_APPROVING: &[&str] = &[
    "approve",
    "exec",
    "elevated",
    "config",
    "debug",
    "bash",
    "allowlist",
    "acp",
    "mcp",
    "plugins",
];

/// OpenClaw's own reading of a message, from the OpenClaw the image installs: a command at the
/// start (`resolveTextCommand`, from its command registry, `getChatCommands`), the shorthand it
/// runs as a shell command (`isBangCommandInput`), and a directive anywhere in the message
/// (`parseInlineSessionDirectives`, D-047). The last is internal to its module, so a copy of the
/// module, its imports pointed back at OpenClaw's own, exports it. The commands the plugin lists
/// are its `CAPABILITIES`, from this checkout, as Node runs the plugin's source.
const OPENCLAW_READS: &str = r#"
const fs = await import("node:fs");
const dist = "/usr/local/lib/node_modules/openclaw/dist/";
const files = (pattern) => fs.readdirSync(dist).filter((f) => pattern.test(f)).map((f) => dist + f);
const fail = (what) => { throw new Error(`OpenClaw has no ${what}`); };
// A module's code can be split over several files of one name: the function is in one of them.
const named = async (pattern, name) => {
  for (const f of files(pattern)) {
    const found = Object.values(await import(f)).find((v) => v?.name === name);
    if (found) return found;
  }
  return fail(name);
};
const resolve = await named(/^commands-registry-normalize-.*\.mjs$/, "resolveTextCommand");
const getChatCommands = await named(/^commands-registry\.data-.*\.mjs$/, "getChatCommands");
const isBang = await named(/^command-detection-.*\.mjs$/, "isBangCommandInput");
const defining = files(/^get-reply-.*\.mjs$/).find((f) => fs.readFileSync(f, "utf8").includes("function parseInlineSessionDirectives("))
  ?? fail("parseInlineSessionDirectives");
const source = fs.readFileSync(defining, "utf8")
  .replace(/((?:from|import)\s*\(?\s*")\.\//g, (_, start) => start + dist);
fs.writeFileSync("/tmp/get-reply.mjs", source
  + "\nexport { parseInlineSessionDirectives as parseInline, REPLY_DIRECTIVE_COMMANDS as directives };\n");
const { parseInline, directives } = await import("/tmp/get-reply.mjs");
const { CAPABILITIES } = await import("/plugin/connector.ts");
let input = "";
for await (const part of process.stdin) input += part;
const asked = JSON.parse(input);
const privileged = new Set(asked.privileged);
const commands = getChatCommands();
const inline = Object.keys(directives).filter((key) => privileged.has(key));
const reading = (text) => {
  if (privileged.has("bash") && isBang(text)) return "bash";
  const found = resolve(text);
  if (found && privileged.has(found.command.key)) return found.command.key;
  const parsed = parseInline(text);
  return inline.find((key) => parsed[directives[key]]) ?? null;
};
const typed = (keep) => commands.filter(keep).flatMap((c) => [...c.textAliases, ...(c.key === "bash" ? ["!"] : [])]);
const every = [];
for (let n = 0; n < 0x110000; n++) if (n < 0xd800 || n >= 0xe000) every.push(String.fromCodePoint(n));
const plain = (s) => /^[A-Za-z]+$/.test(s);
console.log(JSON.stringify({
  listed: CAPABILITIES.approval_commands,
  missing: asked.privileged.filter((key) => !commands.some((c) => c.key === key)),
  names: [...new Set(typed(() => true))].sort(),
  approving: [...new Set(typed((c) => privileged.has(c.key)))].sort(),
  inline: [...new Set(typed((c) => inline.includes(c.key)))].sort(),
  spaces: every.filter((c) => c.trim() === "").map((c) => c.codePointAt(0)),
  cases: every.filter((c) => c.codePointAt(0) >= 128 && plain(c.toLowerCase())).map((c) => [c.codePointAt(0), [c.toLowerCase()]]),
  read: (asked.texts ?? []).map(reading),
}));
"#;

/// As for Hermes, with OpenClaw's own reading of a command at the start of a message, and of a
/// directive anywhere in it: each name of each directive that needs the right to approve is
/// checked within ordinary text too.
#[test]
#[ignore = "needs Docker, and the network to build the image the first time"]
fn the_core_reads_a_command_at_least_as_openclaw_does() {
    let image = openclaw_image();
    let program = ["node", "--input-type=module", "-e", OPENCLAW_READS];
    let ask = |input: &Value| in_image(&image, "packages/openclaw/src", "/plugin", &program, input);
    let known = known("OpenClaw", &ask, OPENCLAW_APPROVING);
    let inline: Vec<String> = serde_json::from_value(known.all["inline"].clone()).unwrap();
    assert!(
        !inline.is_empty(),
        "OpenClaw has directives that need the right to approve"
    );
    let mut registered = each_alone(&known.approving);
    for name in &inline {
        registered.extend([
            format!("hi {name} on"),
            format!("hi\n{name}"),
            format!("ok {name}: on"),
            format!("two words\t{}", name.to_uppercase()),
        ]);
    }
    let (mut rng, seed) = Rng::new();
    let texts = command_texts(&known.names, &known.approving, &mut rng);
    let all: Vec<&String> = registered.iter().chain(&texts).collect();
    let read = ask(&json!({ "privileged": OPENCLAW_APPROVING, "texts": all }));
    eprintln!("seed {seed}");
    core_reads_as("OpenClaw", &known, &registered, &texts, &read["read"]);
}
