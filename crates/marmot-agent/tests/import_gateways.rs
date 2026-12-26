//! Moving one of today's gateway installs over (M4's "done when", D-089): Hermes and OpenClaw, each
//! starting from a synthetic legacy `wn-agent` home (created directly via `MarmotAppRuntime` with
//! `wn-agent`'s welcomer allow-list, systemd unit, and a minimal legacy plugin stub, since MDK
//! #4329 removed `wn-agent` and `integrations/`). A person invites the agent and sends a message
//! before the move. Then the move, as `docs/move.md` says: the import, the steps it prints (our
//! installer with `--replace-plugin`, against the real gateway in its container image), the core
//! started as the installer's service starts it, and the gateway with our plugin. The person's next
//! message, sent once, is answered in the same chat, by the same agent key, in the turn that
//! message started, and no request the gateway makes to its model after the move holds anything
//! said before it. The agent's state file is lost, the core makes another, and the chat starts afresh
//! on the same gateway (D-233). Then the agent tries to look into its other chats: from the owner's
//! own chat it can, and from a group it cannot, nor can a helper it sends from there (D-222). In
//! Hermes, what somebody else started in the owner's chat before they left it cannot either (D-230).
//! In OpenClaw the owner then asks for a reminder, which arrives, and nobody else gets the rights
//! they have for it (D-224). What they send right after `/new`, or behind it, is answered in the new
//! session (D-235), and the chat is told of a message that OpenClaw drops (D-229).
//!
//! What stands in: the gateway's model is the model double (`tools/model_double`), scripted, on the
//! loopback address, which answers each request by what the person's words in it say, so no model
//! key is needed and nothing leaves the machine; the service managers are those of the other import
//! tests (`old_connector::Noted` and `old_connector::systemd`), which note what the import stops and
//! what the installer starts (no systemd is touched), and the core is started with the launcher the
//! installer writes. The gateway runs in its container with the test's folder mounted at its own
//! path, so the installer, on this machine, runs the gateway's own commands (`hermes`, `openclaw`)
//! in that container, on the same files.
//!
//! It needs Docker, and the network to build the images the first time. A gateway's home with its runtime takes some hundreds of megabytes in the temporary
//! folder: set `TMPDIR` to another one where that is small, with a short path, since the agent's
//! sockets are in it. The gateways run on this machine's network, and OpenClaw's on a port the test
//! finds free and then lets go of, so run one scenario at a time. They run only when asked for:
//!
//! ```sh
//! cargo test -p marmot-agent --test import_gateways -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Beside them, in the same images, the core's reading of a typed command is checked against each
//! gateway's own (D-150): `the_core_reads_a_command_at_least_as_hermes_does` and its OpenClaw twin.

mod common;
mod model_double;
mod old_connector;

use common::within;
use marmot_account::AccountHome;
use marmot_agent::EventKey;
use marmot_agent::carrier::{self, Asked, EDIT_KIND, ITEM_KIND};
use marmot_agent::import::{self, Connector, Options};
use marmot_agent::rights::{Right, Who, needed_for};
use marmot_agent_driver::{ApprovalCommand, Position};
use marmot_agent_events::body::{Body, NoticeKind};
use marmot_app::{AppMessageQuery, MarmotAppRuntime};
use model_double::Double;
use old_connector::{
    BEFORE, Invited, Noted, as_the_person, chat_messages, follow, invited, places, release, systemd,
};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as Std;
use std::time::Duration;
use tokio::process::{Child, Command};

/// What the person writes after the move; before it, they write `old_connector::BEFORE`.
const AFTER: &str = "after the move";
/// What the scripted model answers to each.
const BEFORE_ANSWER: &str = "first answer";
const AFTER_ANSWER: &str = "second answer";
const OTHER_ANSWER: &str = "some other answer";
/// What the person writes for the agent to ask them a question, the question's choices, and what the
/// scripted model says once it has the answer.
const ASK: &str = "ask me which colour";
const CHOICES: [&str; 2] = ["red", "blue"];
const ASKED_ANSWER: &str = "colour taken";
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
/// What the person writes once the agent's state file is lost.
const ANEW: &str = "who goes there";
/// What makes OpenClaw's agent run a command that ends once the file [`GO`] is there and then try
/// the same as for [`ADMIN`], and its answer after that. The file lies above its workspace, which
/// OpenClaw calls missing once it is emptied.
const LONG: &str = "take your time";
const LONG_OVER: &str = "took my time";
const GO: &str = "../go";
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

/// How long a gateway may take to answer, from its start: it loads its plugins and runtime first.
const ANSWER: u64 = 300;

/// The scripted model: the model double (`tools/model_double`), an OpenAI-compatible endpoint on
/// the loopback address that answers every chat completion by what the person's prompt in it
/// says, streamed or not, and keeps the whole body of each request it was sent, oldest first.
struct Model {
    url: String,
    double: Double,
    script: Script,
}

/// The script, with the words for the chats that have these ids.
type Script = Box<dyn Fn(&[String]) -> Value + Send + Sync>;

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

/// The words with which a job's run writes in the chat `other`, lists the chats and answers.
fn run_job(other: &str) -> String {
    format!("say it here and in {other}.")
}

/// One call of a tool by the scripted model.
fn call(tool: &str, input: Value) -> Value {
    json!({"call": tool, "input": input})
}

impl Model {
    /// `looks` gives the calls with which this gateway's agent looks into the chat with an id, and
    /// `helper` the one that starts a helper on a task. `asks` gives what else its scenario asks
    /// for in the chats with these ids, and comes first: a job's run is also given what the chat
    /// said last.
    async fn serve(
        looks: fn(&str) -> Vec<Value>,
        helper: fn(&str) -> Value,
        asks: impl Fn(&[String]) -> Vec<Value> + Send + Sync + 'static,
    ) -> Self {
        let answer = |when: &str, text: &str| json!({"when": when, "replies": [[{"text": text}]], "repeat": true});
        let script = move |chats: &[String]| {
            let mut prompts = asks(chats);
            // Asked to, the model asks a question with Hermes's clarify tool, then answers once it
            // has the reply.
            let clarify = json!({"call": "clarify", "input": {"questions": [{"question": "Which colour?", "choices": CHOICES}]}});
            prompts.extend([
                answer(AFTER, AFTER_ANSWER),
                answer(BEFORE, BEFORE_ANSWER),
                json!({"when": ASK, "replies": [[clarify], [{"text": ASKED_ANSWER}]]}),
            ]);
            for chat in chats {
                let look = look_into(chat);
                prompts.push(
                    json!({"when": send_helper(chat), "replies": [[helper(&look)], [{"text": SENT}]]}),
                );
                prompts.push(json!({"when": look, "replies": [looks(chat), [{"text": LOOKED}]]}));
            }
            prompts.push(answer("", OTHER_ANSWER));
            json!({"prompts": prompts, "side": [{"text": OTHER_ANSWER}]})
        };
        let double = Double::scripted_keeping_bodies(&script(&[])).await;
        Self {
            url: format!("{}/v1", double.url),
            double,
            script: Box::new(script),
        }
    }

    /// Gives the script the words for these chats, whose ids the core made up as it met them.
    fn meet(&self, chats: &[String]) {
        self.double.take_script(&(self.script)(chats));
    }

    async fn requests(&self) -> usize {
        self.double.log().await.len()
    }

    /// The bodies of the requests the model was sent after the first `from`.
    async fn since(&self, from: usize) -> Vec<String> {
        self.double.bodies().await[from..].to_vec()
    }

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

/// The repository's top folder.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Runs a program to its end, and stops the test if it fails, saying what it printed.
fn run(command: &mut Std, what: &str) -> String {
    let out = command.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{what} failed:\n{said}");
    said
}

/// The user and group ids, as the gateway images are built for them.
fn ids() -> (String, String) {
    let id = |flag| run(Std::new("id").arg(flag), "id").trim().to_string();
    (id("-u"), id("-g"))
}

/// A gateway's container, removed when dropped, with the volume its image makes for its data (`-v`).
struct Container(String, #[allow(dead_code)] Child);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Std::new("docker")
            .args(["rm", "-f", "-v", &self.0])
            .output();
    }
}

/// Everything about one legacy install, and the person who uses it.
struct Install {
    root: tempfile::TempDir,
    /// The old connector's account home.
    home: PathBuf,
    relay: nostr_relay_builder::LocalRelay,
    url: String,
    person_runtime: MarmotAppRuntime,
    person: String,
    agent: String,
    group: cgka_traits::GroupId,
    group_hex: String,
}

impl Install {
    /// A legacy home under `~/.marmot-agents/<name>` with an identity, an accepted direct chat
    /// carrying [`BEFORE`], and `wn-agent`'s welcomer allow-list.
    async fn new(name: &str) -> Self {
        let Invited {
            root,
            home,
            url,
            person_runtime,
            person,
            agent,
            group,
            group_hex,
            relay,
        } = invited(&format!(".marmot-agents/{name}")).await;
        Self {
            root,
            home,
            relay,
            url,
            person_runtime,
            person,
            agent,
            group,
            group_hex,
        }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    /// The `wn-agent` service MDK's installer writes for this home, as `install-<harness>-marmot.sh`
    /// writes it: the program, the home, the socket, the outbound media folder in the home, and the
    /// relays. The relay is on this machine, which the old connector was told it may use.
    fn write_unit(&self, name: &str) {
        let h = self.home.display();
        let units = self.root().join(".config/systemd/user");
        std::fs::create_dir_all(&units).unwrap();
        let media = self.home.join("dev/outbound-media");
        std::fs::create_dir_all(&media).unwrap();
        std::fs::set_permissions(&media, std::fs::Permissions::from_mode(0o700)).unwrap();
        let program = self.root().join(".local/bin/wn-agent");
        std::fs::write(
            units.join(format!("wn-agent-{name}.service")),
            format!(
                "[Unit]\nDescription=Marmot wn-agent connector\nAfter=network-online.target\n\n\
                 [Service]\nExecStart={} --home {h} --socket {h}/dev/wn-agent.sock \
                 --media-allowed-root {} --relay {} --allow-loopback-relays\n\
                 Restart=always\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
                program.display(),
                media.display(),
                self.url,
            ),
        )
        .unwrap();
    }

    /// The agent's messages in the chat that say `text`.
    fn answers(&self, group_hex: &str, text: &str) -> usize {
        chat_messages(&self.person_runtime, &self.person, group_hex)
            .iter()
            .filter(|m| m.sender == self.agent && m.plaintext.contains(text))
            .count()
    }

    /// The person writes `text` once, and in a group names the agent, which otherwise would not
    /// answer there.
    async fn say(&self, group: &cgka_traits::GroupId, text: &str) -> EventKey {
        let named = (*group != self.group).then(|| vec!["p".to_string(), self.agent.clone()]);
        let tags = named.into_iter().collect();
        let sent = (self.person_runtime)
            .send_tagged_text(&self.person, group, text.into(), tags)
            .await
            .unwrap();
        EventKey(sent.message_ids[0].clone())
    }

    /// Through our plugin: the person writes `text` once, and the agent answers it with `answer`,
    /// from its own key, in the turn that message started. Gives the turn.
    async fn exchange_after(
        &self,
        group: &cgka_traits::GroupId,
        group_hex: &str,
        text: &str,
        answer: &str,
    ) -> String {
        let prompt = self.say(group, text).await;
        for _ in 0..ANSWER * 2 {
            if let Some(turn) = self.answered_in(group_hex, &prompt, answer) {
                return turn;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the agent did not answer {text:?}, sent once");
    }

    /// The turn that `prompt` started in which the agent said `answer`, if there is one yet: a
    /// turn item names the message that started it, and the agent's words name their turn.
    fn answered_in(&self, group_hex: &str, prompt: &EventKey, answer: &str) -> Option<String> {
        let sent = |kind: u64| {
            let query = AppMessageQuery {
                group_id_hex: Some(group_hex.to_string()),
                kinds: Some(vec![kind]),
                limit: None,
            };
            (self.person_runtime.messages_with_query(&self.person, query))
                .unwrap_or_default()
                .into_iter()
                .filter(|m| m.sender == self.agent)
        };
        let turns: Vec<String> = sent(ITEM_KIND)
            .filter_map(|m| carrier::read_item(ITEM_KIND, &m.plaintext, &m.tags))
            .filter(|r| matches!(r.item.event.body(), Body::Turn(_)))
            .filter(|r| r.item.started_by.as_ref() == Some(prompt))
            .filter_map(|r| {
                r.item
                    .event
                    .header()
                    .turn
                    .as_ref()
                    .map(|t| t.as_str().to_string())
            })
            .collect();
        sent(9)
            .filter(|m| m.plaintext.contains(answer))
            .find_map(|m| {
                let turn = m.tags.iter().find(|t| t.len() >= 2 && t[0] == "turn")?;
                turns.contains(&turn[1]).then(|| turn[1].clone())
            })
    }

    /// What the core keeps of its conversations.
    fn kept(&self) -> Value {
        let state = std::fs::read(self.home.join("marmot-agent-state.json")).unwrap();
        serde_json::from_slice::<Value>(&state).unwrap()["conversation"].take()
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

    /// Every version of every item the agent sent in the chat, read back, oldest first, each with
    /// its own event's id.
    fn items(&self, group_hex: &str) -> Vec<(EventKey, carrier::Read)> {
        let query = AppMessageQuery {
            group_id_hex: Some(group_hex.to_string()),
            kinds: Some(vec![ITEM_KIND, EDIT_KIND]),
            limit: None,
        };
        (self.person_runtime.messages_with_query(&self.person, query))
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.sender == self.agent)
            .filter_map(|m| {
                let read = carrier::read_item(m.kind, &m.plaintext, &m.tags)?;
                Some((EventKey(m.message_id_hex.clone()), read))
            })
            .collect()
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

    /// Waits for the item version `found` picks, and gives it with its item's first event.
    async fn wait_for(
        &self,
        group_hex: &str,
        what: &str,
        found: impl Fn(&carrier::Read) -> bool,
    ) -> (EventKey, carrier::Read) {
        for _ in 0..ANSWER * 2 {
            let hit = self.items(group_hex).into_iter().find(|(_, r)| found(r));
            if let Some((event, read)) = hit {
                return (read.item.first.clone().unwrap_or(event), read);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the agent never sent {what}");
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
        let sent = self
            .person_runtime
            .send_message(&self.person, group, ASK.as_bytes().to_vec())
            .await
            .unwrap();
        let prompt = EventKey(sent.message_ids[0].clone());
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
        let out = carrier::request(
            &marmot_agent::PubKey(self.agent.clone()),
            Some(&target),
            &answer,
            CHOICES[1],
        );
        let sent = (self.person_runtime)
            .send_custom_event(&self.person, group, out.kind, out.tags, out.content)
            .await
            .unwrap();
        let answered = EventKey(sent.message_ids[0].clone());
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
        for _ in 0..ANSWER * 2 {
            if self.answered_in(group_hex, &prompt, ASKED_ANSWER).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(
            self.answered_in(group_hex, &prompt, ASKED_ANSWER).is_some(),
            "the agent answered once it had the reply"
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

    /// The import, as `docs/move.md` says for a gateway: the settings go in the agent's folder,
    /// where the installer looks for them. Checks the plan and what was written, and gives back the
    /// settings' path and what it said.
    fn import(&self, connector: Connector, unit: &str) -> (PathBuf, String) {
        let agent_folder = self
            .root()
            .join(".local/share/marmot-agent/agents")
            .join(connector.name());
        std::fs::create_dir_all(&agent_folder).unwrap();
        release(self.root());
        let options = Options {
            home: self.home.clone(),
            harness: None,
            owner: None,
            cwd: None,
            settings: Some(agent_folder.join("settings.toml")),
            leave_running: Vec::new(),
            places: places(self.root()),
            now: std::time::SystemTime::now(),
        };
        let plan = import::plan(&options, &mut Noted::default()).unwrap();
        let mut printed = Vec::new();
        plan.print(&mut printed).unwrap();
        let printed = String::from_utf8(printed).unwrap();
        println!("{printed}");
        assert_eq!(plan.connector, connector);
        assert_eq!(plan.owner.as_str(), self.person, "the one person allowed");
        assert_eq!(plan.prompt, Who::Owner, "the owner was the only sender");
        assert!(plan.invite.is_empty());
        assert!(!plan.backup.exists() && !plan.settings.exists());
        assert!(
            !printed.contains(&self.person) && !printed.contains(&self.url),
            "keys and relays are counted, not shown"
        );

        let mut services = Noted::default();
        let mut said = Vec::new();
        import::carry_out(&options, &plan, &mut services, &mut said).unwrap();
        let said = String::from_utf8(said).unwrap();
        println!("{said}");
        assert_eq!(
            services.0,
            [unit],
            "only wn-agent: the gateway is the person's"
        );
        assert!(said.contains("checked against the home"), "{said}");
        let accounts = AccountHome::open(&plan.backup).accounts().unwrap();
        assert_eq!(accounts[0].account_id_hex, self.agent, "the backup");
        let mode = std::fs::metadata(&plan.settings)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let config = marmot_agent::config::Config::read(&plan.settings).unwrap();
        assert_eq!(config.home, self.home, "the home, in place");
        assert_eq!(
            config.relays,
            std::slice::from_ref(&self.url),
            "the old relays"
        );
        assert!(config.allow_loopback_relays);
        assert_eq!(config.owner.as_str(), self.person);
        assert!(config.connector.is_some(), "a connector on the socket");
        assert!(
            config.file_folders().is_empty(),
            "the old outbound media folder is in the home, which no file is sent from"
        );
        (plan.settings.clone(), said)
    }

    /// Does what the import `said` is next, as it stands, on this machine as the person: runs our
    /// installer for `harness`, with the gateway's own command, which runs in the gateway's
    /// container, first on their PATH, and restarts the gateway.
    fn install(&self, harness: &str, said: &str) {
        systemd(self.root());
        let said = follow(said, || as_the_person(self.root(), "sh"));
        println!("{said}");
        let calls = std::fs::read_to_string(self.root().join("calls")).unwrap();
        let started = format!("--user restart marmot-agent-{harness}.service\n");
        let restarted = format!("{harness} gateway restart\n");
        assert!(
            calls.contains(&started) && calls.ends_with(&restarted),
            "{calls}"
        );
        let agent_folder = self.agent_folder(harness);
        assert!(
            !agent_folder.join("home").exists(),
            "no new identity: the agent keeps the one in its old home"
        );
        assert!(
            said.contains("keeps the identity it was imported with"),
            "{said}"
        );
    }

    fn agent_folder(&self, harness: &str) -> PathBuf {
        self.root()
            .join(".local/share/marmot-agent/agents")
            .join(harness)
    }

    /// Starts the core as the installer's launcher runs it, on the imported settings. White
    /// Noise's own relays are out of reach in a test, so the settings are told to use only the
    /// old relay first.
    async fn start_core(&self, harness: &str, settings: &Path) -> Child {
        let text = std::fs::read_to_string(settings).unwrap();
        let text = text.replacen(
            "allow_loopback_relays = true\n",
            "allow_loopback_relays = true\nwhite_noise = false\n",
            1,
        );
        assert!(text.contains("white_noise = false"), "{text}");
        std::fs::write(settings, text).unwrap();
        self.launch(harness).await
    }

    /// Starts the core with the installer's launcher, and waits until it serves its socket.
    async fn launch(&self, harness: &str) -> Child {
        let core = Command::new(self.agent_folder(harness).join("start"))
            .env("HOME", self.root())
            .kill_on_drop(true)
            .spawn()
            .expect("the launcher starts the core");
        let socket = self.home.join("socket/marmot-agent.sock");
        within(60, || {
            (socket.exists() && self.home.join("connector.token").exists()).then_some(())
        })
        .await;
        core
    }

    /// Waits until the core's state names `hex`: a chat, once the core has marked where it stands,
    /// which it does on its first start for every chat already there, reading none of it as a
    /// prompt; or a person, once it has read what they wrote.
    async fn marked(&self, hex: &str) {
        let state = self.home.join("marmot-agent-state.json");
        for _ in 0..ANSWER * 2 {
            let kept = std::fs::read_to_string(&state).unwrap_or_default();
            if kept.contains(hex) {
                // MDK gives the time a message arrived in whole seconds: one that arrives in the
                // second the core subscribed in is history to it.
                tokio::time::sleep(Duration::from_secs(2)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.show_log();
        panic!("the core's state never named it");
    }

    /// Checks that the gateway asked its model about the message after the move, and that none of
    /// the requests it made to its model since `moved` holds what was said before the move: the
    /// person's words or the agent's answer.
    async fn nothing_from_before(&self, model: &Model, moved: usize) {
        let after = model.since(moved).await;
        assert!(
            after.iter().any(|b| b.contains(AFTER)),
            "the gateway asked its model about the message after the move"
        );
        for (i, body) in after.iter().enumerate() {
            for old in [BEFORE, BEFORE_ANSWER] {
                assert!(
                    !body.contains(old),
                    "request {i} after the move holds {old:?}: something from before reached the model"
                );
            }
        }
    }

    /// The agent's state file is lost, and the core makes another. The gateway still has the owner's
    /// own chat, the only one so far, by the id it had: what the gateway asks its model there holds
    /// nothing that was said before (D-233). Gives the core that runs now.
    async fn starts_afresh(&self, harness: &str, model: &Model, mut core: Child) -> Child {
        core.kill().await.unwrap();
        std::fs::remove_file(self.home.join("marmot-agent-state.json")).unwrap();
        let core = self.launch(harness).await;
        self.marked(&self.group_hex).await;
        self.exchange_after(&self.group, &self.group_hex, ANEW, OTHER_ANSWER)
            .await;
        let mut asked = model.since(0).await;
        asked.retain(|body| body.contains(ANEW));
        assert!(!asked.is_empty(), "the gateway asked its model");
        for old in [AFTER, AFTER_ANSWER] {
            assert!(
                !asked.iter().any(|body| body.contains(old)),
                "{old:?} came back"
            );
        }
        core
    }

    /// Prints the plugin's own log lines, which name what happened by kind only (D-071), when a
    /// step fails.
    fn show_log(&self) {
        if let Ok(log) = std::fs::read_to_string(self.root().join("plugin.log")) {
            println!("the plugin's log:\n{log}");
        }
    }

    async fn end(self) {
        self.person_runtime.shutdown().await;
        drop(self.relay);
    }
}

/// The repository's Hermes image, built for this user as `python/hermes/run.sh` builds it, when
/// it is not there.
fn hermes_image() -> String {
    let (uid, gid) = ids();
    let image = format!("marmot-agents-hermes-{uid}-{gid}");
    let there = Std::new("docker")
        .args(["image", "inspect", &image])
        .output()
        .expect("docker runs");
    if !there.status.success() {
        run(
            Std::new("docker")
                .args(["build", "--build-arg"])
                .arg(format!("UID={uid}"))
                .arg("--build-arg")
                .arg(format!("GID={gid}"))
                .arg("-f")
                .arg(repository().join("python/hermes/Dockerfile"))
                .arg("-t")
                .arg(&image)
                .arg(repository().join("python")),
            "building the Hermes image",
        );
    }
    image
}

/// A gateway's image, run with the test's folder at its own path and on this machine's network,
/// so the gateway reaches the scripted model on the loopback address.
struct Image {
    image: String,
    /// The gateway's container's name.
    name: String,
    /// `docker run`'s options, before the image.
    options: Vec<String>,
}

impl Image {
    fn new(image: &str, root: &Path, env: &[String], name: &str) -> Self {
        let mut options: Vec<String> = ["--init", "--network", "host", "--log-driver", "none"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // As this user, who owns the test's folder.
        let (uid, gid) = ids();
        options.extend(["--user".into(), format!("{uid}:{gid}")]);
        options.push("--mount".into());
        options.push(format!("type=bind,source={0},target={0}", root.display()));
        options.extend(["-w".into(), root.display().to_string()]);
        for e in env {
            options.extend(["-e".into(), e.clone()]);
        }
        Self {
            image: image.to_string(),
            name: name.to_string(),
            options,
        }
    }

    /// `docker run` with `more` options, of `program` and its arguments. The image's own settings
    /// for its plugin (`MARMOT_AGENT_HOME`, which would point our plugin elsewhere, and
    /// `MARMOT_ALLOW_ALL_USERS`) are taken out first: a person's own gateway has neither.
    fn run(&self, more: &[&str], program: &[&str]) -> Vec<String> {
        let mut args = vec!["run".to_string()];
        args.extend(self.options.iter().cloned());
        args.extend(more.iter().map(|s| s.to_string()));
        args.extend([
            "--entrypoint".into(),
            "/usr/bin/env".into(),
            self.image.clone(),
        ]);
        args.extend(["-u", "MARMOT_AGENT_HOME", "-u", "MARMOT_ALLOW_ALL_USERS"].map(String::from));
        args.extend(program.iter().map(|s| s.to_string()));
        args
    }

    /// Writes `bin/<program>` in the test's folder: the gateway's command, run in its image, as the
    /// person runs it on their machine. While the gateway runs, the command sees its processes, as
    /// on one machine: OpenClaw's commands check that the gateway holding its state is alive. The
    /// gateway is no service here, so its restart is only noted, in `~/calls`: the test starts it.
    fn wrapper(&self, root: &Path, program: &str) {
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let args = self.run(&["--rm", "-i"], &[program]);
        let quoted: Vec<String> = args[1..].iter().map(|a| format!("'{a}'")).collect();
        let name = &self.name;
        let script = format!(
            "#!/bin/sh\nif [ \"$*\" = 'gateway restart' ]; then echo \"{program} $*\" >>\"$HOME/calls\"; exit; fi\n\
             pid=\nif [ \"$(docker inspect -f '{{{{.State.Running}}}}' '{name}' 2>/dev/null)\" = true ]; \
             then pid=--pid=container:'{name}'; fi\nexec docker run $pid {} \"$@\"\n",
            quoted.join(" ")
        );
        let file = bin.join(program);
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Starts the gateway, `program`, in its container, removed when the result is dropped.
    /// Of the gateway's output, only the plugins' own lines, which name what happened by kind
    /// (D-071), are kept, in `plugin.log` in the test's folder, to show when a step fails.
    fn start(&self, program: &[&str], log: &Path) -> Container {
        let name = self.name.as_str();
        let mut child = Command::new("docker")
            .args(self.run(&["--name", name], program))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("docker runs the gateway");
        let out = child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>);
        let err = child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>);
        for stream in [out, err].into_iter().flatten() {
            let log = log.to_path_buf();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(at) = line.find("marmot-agent-openclaw: ") {
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&log)
                            .unwrap();
                        let _ = std::io::Write::write_all(
                            &mut file,
                            format!("{}\n", &line[at..]).as_bytes(),
                        );
                    }
                }
            });
        }
        Container(name.to_string(), child)
    }
}

/// Places a minimal legacy Hermes Marmot plugin stub where MDK's installer puts it, so
/// `install/hermes.sh --replace-plugin` backs it up and installs ours in its place.
fn old_hermes_plugin(plugin: &Path) {
    std::fs::create_dir_all(plugin).unwrap();
    std::fs::write(
        plugin.join("plugin.yaml"),
        "name: marmot\ndescription: Legacy Marmot plugin using wn-agent control socket\n",
    )
    .unwrap();
    std::fs::write(plugin.join("__init__.py"), "").unwrap();
}

/// Hermes's agent looks into its other chats with one tool: it lists them, and searches them all.
fn hermes_looks(_: &str) -> Vec<Value> {
    vec![
        call("session_search", json!({})),
        call("session_search", json!({"query": "harbour"})),
        call("session_search", json!({"query": "move"})),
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
    vec![
        json!({"when": WAIT, "replies": [&wait, &look, &looked]}),
        json!({"when": BOTH_WAIT, "replies": [[hermes_helper(WAIT)], &wait, &look, &looked]}),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network to build the image the first time"]
async fn a_hermes_install_moves_over() {
    let image = hermes_image();
    let install = Install::new("hermes").await;
    let root = install.root().to_path_buf();
    let go = root.join("go");
    let asks = hermes_asks(&go);
    let model = Model::serve(hermes_looks, hermes_helper, move |_| asks.clone()).await;
    let hermes_home = root.join(".hermes");
    std::fs::create_dir_all(&hermes_home).unwrap();
    let env = [
        format!("HERMES_HOME={}", hermes_home.display()),
        "SCRIPTED_MODEL_KEY=none".into(),
        // Our plugin's own log lines, by kind only (D-071), shown when a step fails.
        format!("MARMOT_LOG={}", root.join("plugin.log").display()),
    ];
    let name = format!("marmot-import-hermes-{}", std::process::id());
    let gateway = Image::new(&image, &root, &env, &name);
    gateway.wrapper(&root, "hermes");
    let hermes =
        |args: &[&str], what: &str| run(Std::new(root.join("bin/hermes")).args(args), what);

    // The person's Hermes, set up with its model and the legacy wn-agent Marmot plugin config.
    std::fs::write(
        hermes_home.join("config.yaml"),
        format!(
            "model:\n  default: scripted\n  provider: custom\n  base_url: {}\n  \
             key_env: SCRIPTED_MODEL_KEY\n  context_length: 128000\n\
             platforms:\n  marmot:\n    enabled: true\n    home: {}\n    \
             socket_path: {}/dev/wn-agent.sock\n    account_id_hex: {}\n",
            model.url,
            install.home.display(),
            install.home.display(),
            install.agent,
        ),
    )
    .unwrap();
    std::fs::write(
        hermes_home.join(".env"),
        format!("MARMOT_ALLOWED_USERS={}\n", install.person),
    )
    .unwrap();

    install.write_unit("hermes");
    let plugin = hermes_home.join("plugins/marmot");
    old_hermes_plugin(&plugin);
    hermes(
        &["plugins", "enable", "marmot"],
        "hermes plugins enable marmot",
    );

    let (group, group_hex) = (install.group.clone(), install.group_hex.clone());

    // The move.
    let (settings, said) = install.import(Connector::Hermes, "wn-agent-hermes.service");
    install.install("hermes", &said);
    let kept = std::fs::read_dir(install.agent_folder("hermes").join("backups"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("marmot.")
        })
        .expect("the old plugin is kept aside");
    assert!(
        std::fs::read_to_string(kept.join("plugin.yaml"))
            .unwrap()
            .contains("wn-agent control socket"),
        "the old plugin's"
    );
    assert!(
        std::fs::read_to_string(plugin.join("plugin.yaml"))
            .unwrap()
            .contains("marmot-agent's local socket"),
        "ours, in its place"
    );
    let pointed = hermes(
        &["config", "get", "platforms.marmot.home"],
        "hermes config get",
    );
    assert_eq!(pointed.trim(), install.home.display().to_string());

    // The owner lets everybody in a chat prompt the agent.
    let imported = std::fs::read_to_string(&settings).unwrap();
    let everyone = imported.replacen("\nprompt = \"owner\"\n", "\nprompt = \"everyone\"\n", 1);
    assert_ne!(imported, everyone, "{imported}");
    std::fs::write(&settings, everyone).unwrap();
    let core = install.start_core("hermes", &settings).await;
    let moved = model.requests().await;
    let new_gateway = gateway.start(&["hermes", "gateway", "run"], &root.join("plugin.log"));
    install.marked(&group_hex).await;

    install
        .exchange_after(&group, &group_hex, AFTER, AFTER_ANSWER)
        .await;
    install.nothing_from_before(&model, moved).await;
    assert_eq!(install.answers(&group_hex, BEFORE_ANSWER), 0);
    let mut core = install.starts_afresh("hermes", &model, core).await;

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
    model.meet(&[&group, &team].map(|chat| install.chat_id(chat)));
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
    let somebody = old_connector::local_app(&root.join("somebody"), &install.url);
    let somebody = MarmotAppRuntime::new(somebody);
    let setup = old_connector::setup(&install.url);
    let made = somebody.create_identity(setup).await.unwrap();
    let id = made.account.account_id_hex;
    somebody.start().await.unwrap();
    (install.person_runtime)
        .invite_members(&install.person, &group, std::slice::from_ref(&id))
        .await
        .unwrap();
    for _ in 0..ANSWER * 2 {
        if somebody.accept_group_invite(&id, &group).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let named = vec![vec!["p".to_string(), install.agent.clone()]];
    for text in [format!("/bg {WAIT}"), BOTH_WAIT.to_string()] {
        somebody
            .send_tagged_text(&id, &group, text, named.clone())
            .await
            .unwrap();
    }
    model.asked(BOTH_WAIT, 2).await;
    model.asked(WAIT, 2).await;
    (install.person_runtime)
        .remove_members(&install.person, &group, std::slice::from_ref(&id))
        .await
        .unwrap();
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
    // While it runs it writes in the folder that goes away next, and part of that would stay.
    drop(new_gateway);
    install.end().await;
}

/// The repository's OpenClaw image, built as `packages/openclaw/run.sh` builds it, when it is not
/// there.
fn openclaw_image() -> String {
    let image = "marmot-agent-openclaw".to_string();
    let there = Std::new("docker")
        .args(["image", "inspect", &image])
        .output()
        .expect("docker runs");
    if !there.status.success() {
        let package = repository().join("packages/openclaw");
        run(
            Std::new("docker")
                .arg("build")
                .arg("-f")
                .arg(package.join("container/Dockerfile"))
                .arg("-t")
                .arg(&image)
                .arg(&package),
            "building the OpenClaw image",
        );
    }
    image
}

/// Changes OpenClaw's settings file as `change` says.
fn edit_json(file: &Path, change: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    change(&mut value);
    std::fs::write(file, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
}

/// A port on the loopback address nothing listens on now, for the gateway's own. It is let go of
/// before the gateway takes it, so it is one the system does not hand out by itself, below its
/// range of ports for the other end of a connection (`ip_local_port_range`): only a program that
/// asks for it by number can take it meanwhile, as a second scenario run beside this one could.
fn free_port() -> u16 {
    let lowest = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|r| r.split_whitespace().next()?.parse::<u16>().ok())
        .unwrap_or(32768);
    let start = 20000 + (std::process::id() % 5000) as u16;
    (start..lowest)
        .chain(20000..start)
        .find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port below the system's own range")
}

/// Packs a minimal valid legacy OpenClaw Marmot plugin archive (`@marmot-protocol/openclaw-marmot`)
/// so `openclaw plugins install` records a real install that `install/openclaw.sh --replace-plugin`
/// recognizes, backs up, and replaces.
fn old_openclaw_plugin(dest: &Path) {
    let work = tempfile::tempdir().unwrap();
    let pkg = work.path().join("package");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@marmot-protocol/openclaw-marmot",
            "version": "0.1.0",
            "type": "module",
            "openclaw": {
                "extensions": ["./index.js"],
                "channel": {
                    "id": "marmot",
                    "label": "Marmot",
                    "blurb": "Legacy wn-agent Marmot channel."
                }
            }
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("openclaw.plugin.json"),
        serde_json::to_string_pretty(&json!({
            "id": "marmot",
            "name": "Marmot",
            "description": "Legacy wn-agent Marmot channel.",
            "channels": ["marmot"],
            "configSchema": { "type": "object", "additionalProperties": true, "properties": {} },
            "channelConfigs": {
                "marmot": {
                    "label": "Marmot",
                    "description": "Legacy wn-agent Marmot channel.",
                    "schema": { "type": "object", "additionalProperties": true, "properties": {} }
                }
            }
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("index.js"),
        "export default function register() {}\n",
    )
    .unwrap();
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    run(
        Std::new("tar")
            .args(["-czf"])
            .arg(dest)
            .args(["-C"])
            .arg(work.path())
            .arg("package"),
        "packing the legacy OpenClaw plugin stub",
    );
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
        dispatch("sessions_search", json!({"query": "move"})),
        dispatch(
            "sessions_history",
            json!({"sessionKey": openclaw_session(chat)}),
        ),
    ]
}

fn openclaw_helper(task: &str) -> Value {
    dispatch("sessions_spawn", json!({"task": task}))
}

/// What OpenClaw's agent does when it is asked for scheduled jobs and for a setting of the gateway,
/// which OpenClaw gives its owner alone (D-224), and when it is asked for something that takes a
/// while.
fn openclaw_asks(chats: &[String]) -> Vec<Value> {
    let ask = |when: &str, calls: Vec<Value>, then: &str| json!({"when": when, "replies": [calls, [{"text": then}]], "repeat": true});
    let mut asks = Vec::new();
    for chat in chats {
        let write =
            json!({"action": "send", "channel": "marmot", "target": chat, "message": ELSEWHERE});
        let run = vec![call("message", write), dispatch("sessions_list", json!({}))];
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
        let command = format!("until [ -e {file} ]; do sleep 0.2; done");
        json!([call("exec", json!({"command": command, "yieldMs": 60000}))])
    };
    let over = json!([{"text": LONG_OVER}]);
    let nap = json!([call(
        "exec",
        json!({"command": "sleep 2", "yieldMs": 60000})
    )]);
    let done = json!([dispatch("update_goal", json!({"status": "complete"}))]);
    // OpenClaw names a goal and the helpers' errands to the agent with every message, so their words
    // come last.
    for (when, replies) in [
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network to build the image the first time"]
async fn an_openclaw_install_moves_over() {
    let image = openclaw_image();
    let model = Model::serve(openclaw_looks, openclaw_helper, openclaw_asks).await;
    let install = Install::new("openclaw").await;
    let root = install.root().to_path_buf();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let env = [
        format!("HOME={}", root.display()),
        format!("OPENCLAW_HOME={}", root.display()),
        "SCRIPTED_MODEL_KEY=none".into(),
    ];
    let name = format!("marmot-import-openclaw-{}", std::process::id());
    let gateway = Image::new(&image, &root, &env, &name);
    gateway.wrapper(&root, "openclaw");
    let openclaw =
        |args: &[&str], what: &str| run(Std::new(root.join("bin/openclaw")).args(args), what);

    // The person's OpenClaw, set up, with its model, its own port on this machine and the agent's
    // workspace.
    openclaw(
        &[
            "onboard",
            "--non-interactive",
            "--accept-risk",
            "--mode",
            "local",
            "--flow",
            "quickstart",
            "--suppress-gateway-token-output",
            "--no-install-daemon",
            "--skip-channels",
            "--skip-skills",
            "--skip-ui",
            "--skip-search",
            "--skip-hooks",
            "--skip-health",
            "--skip-bootstrap",
            "--auth-choice",
            "skip",
        ],
        "openclaw onboard",
    );
    let config = root.join(".openclaw/openclaw.json");
    let port = free_port();
    edit_json(&config, |c| {
        c["models"] = json!({"providers": {"scripted": {
            "baseUrl": model.url, "apiKey": "${SCRIPTED_MODEL_KEY}", "api": "openai-completions",
            "models": [{"id": "scripted", "name": "scripted", "reasoning": false, "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 128000, "maxTokens": 8192}],
        }}});
        c["agents"]["defaults"]["model"] = json!({"primary": "scripted/scripted"});
        c["agents"]["defaults"]["workspace"] = json!(work);
        if let Some(entries) = c["agents"]["entries"].as_object_mut() {
            for entry in entries.values_mut() {
                entry["workspace"] = json!(work);
            }
        }
        c["gateway"]["port"] = json!(port);
        // Every group in one session, unless the channel asks for one per group, as the plugin does (D-222).
        c["session"]["groupScope"] = json!("main");
    });

    // Legacy wn-agent service, installed legacy plugin stub, and old channels.marmot settings.
    install.write_unit("openclaw");
    let download = root.join("download/openclaw-marmot-plugin.tgz");
    old_openclaw_plugin(&download);
    let packed = download.display().to_string();
    openclaw(
        &[
            "plugins",
            "install",
            "--force",
            "--accept-capabilities",
            &packed,
        ],
        "installing the legacy plugin stub",
    );
    openclaw(
        &["plugins", "enable", "marmot"],
        "enabling the legacy plugin stub",
    );
    let home = install.home.display().to_string();
    let (agent, person) = (install.agent.clone(), install.person.clone());
    edit_json(&config, |c| {
        let existing = c["channels"]["marmot"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut channel = serde_json::Map::from_iter(existing);
        channel.insert("enabled".into(), json!(true));
        channel.insert("home".into(), json!(home));
        channel.insert(
            "socketPath".into(),
            json!(format!("{home}/dev/wn-agent.sock")),
        );
        channel.insert("accountIdHex".into(), json!(agent));
        channel.insert("dm".into(), json!({"allowFrom": [person]}));
        channel.insert("senderPolicy".into(), json!({"allowedUsers": [person]}));
        if !c["channels"].is_object() {
            c["channels"] = json!({});
        }
        c["channels"]["marmot"] = Value::Object(channel);
    });

    let (group, group_hex) = (install.group.clone(), install.group_hex.clone());

    // The move.
    let (settings, said) = install.import(Connector::OpenClaw, "wn-agent-openclaw.service");
    install.install("openclaw", &said);
    let kept = std::fs::read_dir(install.agent_folder("openclaw").join("backups"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("marmot.")
        })
        .expect("the old plugin is kept aside");
    let package = |folder: &Path| {
        let text = std::fs::read_to_string(folder.join("package.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["name"].clone()
    };
    assert_eq!(
        package(&kept),
        "@marmot-protocol/openclaw-marmot",
        "the old plugin's"
    );
    let channel = openclaw(
        &["config", "get", "channels.marmot", "--json"],
        "openclaw config get",
    );
    let channel: Value = serde_json::from_str(&channel).unwrap();
    assert_eq!(channel, json!({"enabled": true, "home": install.home}));

    // OpenClaw's owner on Marmot is the owner in their own chat, and it takes typed commands from
    // everybody whom the core lets write (D-224).
    let commands = openclaw(
        &["config", "get", "commands", "--json"],
        "openclaw config get",
    );
    let commands: Value = serde_json::from_str(&commands).unwrap();
    assert_eq!(
        commands["ownerAllowFrom"],
        json!(["marmot:owner-in-own-chat"])
    );
    assert_eq!(commands["allowFrom"], json!({"marmot": ["*"]}));

    // The owner lets everybody in a chat prompt the agent.
    let imported = std::fs::read_to_string(&settings).unwrap();
    let everyone = imported.replacen("\nprompt = \"owner\"\n", "\nprompt = \"everyone\"\n", 1);
    assert_ne!(imported, everyone, "{imported}");
    std::fs::write(&settings, everyone).unwrap();
    let core = install.start_core("openclaw", &settings).await;
    let moved = model.requests().await;
    let new_gateway = gateway.start(&["openclaw", "gateway", "run"], &root.join("plugin.log"));
    install.marked(&group_hex).await;

    install
        .exchange_after(&group, &group_hex, AFTER, AFTER_ANSWER)
        .await;
    install.nothing_from_before(&model, moved).await;
    assert_eq!(install.answers(&group_hex, BEFORE_ANSWER), 0);
    let mut core = install.starts_afresh("openclaw", &model, core).await;

    // OpenClaw's nightly memory, which every chat can search, would take the owner's words from
    // their own chat, and the installer has it leave Marmot out (D-224).
    let for_memory = || {
        let args = ["memory", "session-backfill", "--agent", "main", "--json"];
        let found = openclaw(&args, "openclaw memory session-backfill");
        serde_json::from_str::<Value>(&found).unwrap()["candidateCount"].clone()
    };
    let left_out = "plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels";
    assert_eq!(for_memory(), 0);
    openclaw(&["config", "unset", left_out], "openclaw config unset");
    assert_ne!(for_memory(), 0, "the setting is what leaves them out");

    // The agent gets at its other chats from the owner's own chat, and from no group, where it can
    // search that group alone (D-222).
    let team = install.team().await;
    model.meet(&[&group, &team].map(|chat| install.chat_id(chat)));
    let looks = install.looks(&model, &team, &group, &[]).await;
    assert!(looks[0][1].contains("we meet at the"), "{}", looks[0][1]);
    for look in &looks {
        let [list, _, search, read] = &look[..] else {
            panic!("four calls: {look:?}")
        };
        assert!(list.contains(ONLY_THERE), "from the group: {list}");
        assert!(!search.contains("after the"), "from the group: {search}");
        assert!(read.contains(ONLY_THERE), "from the group: {read}");
    }
    let session = openclaw_session(&install.chat_id(&team));
    let looks = install.looks(&model, &group, &team, &[]).await;
    // Only the answer to the owner does. Neither a helper does that it sends, nor the turn that
    // brings the helper's result (D-224).
    let (own, others) = looks.split_first().unwrap();
    let [list, search, _, read] = &own[..] else {
        panic!("four calls: {own:?}")
    };
    assert!(list.contains(&session), "from the owner's chat: {list}");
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

    // In their own chat the owner is OpenClaw's owner too, and nowhere else (D-224). There a
    // reminder is made and arrives. It can write in no other chat, but look into them, as the chat
    // can that it was made in.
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
    for _ in 0..ANSWER * 2 {
        if install.answers(&group_hex, REMINDER) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(install.answers(&group_hex, REMINDER) > 0, "{}", made[1][0]);
    assert_eq!(install.answers(&other_hex, ELSEWHERE), 0);
    let list = openclaw(&["automations", "list", "--json"], "openclaw automations");
    let list: Value = serde_json::from_str(&list).unwrap();
    let here = (list["jobs"].as_array().unwrap().iter()).find(|j| j["name"] == "here");
    let here = here.expect("the job is listed")["id"].as_str().unwrap();
    openclaw(&["automations", "disable", here], "openclaw automations");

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
    let somebody = old_connector::local_app(&root.join("somebody"), &install.url);
    let somebody = MarmotAppRuntime::new(somebody);
    let setup = old_connector::setup(&install.url);
    let made = somebody.create_identity(setup).await.unwrap();
    let id = made.account.account_id_hex;
    somebody.start().await.unwrap();
    install.say(&group, LONG).await;
    model.asked(LONG, 1).await;
    (install.person_runtime)
        .invite_members(&install.person, &group, std::slice::from_ref(&id))
        .await
        .unwrap();
    for _ in 0..ANSWER * 2 {
        if somebody.accept_group_invite(&id, &group).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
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
    openclaw(&["automations", "run", here], "openclaw automations");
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
    openclaw(
        &[
            "config",
            "set",
            "commands.ownerAllowFrom",
            &listed,
            "--strict-json",
        ],
        "openclaw config set",
    );
    while connected() == before {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    somebody
        .send_tagged_text(&id, &group, format!("/goal {GOAL}"), named.clone())
        .await
        .unwrap();
    model.asked(ERRAND, 1).await;
    model.asked(GOAL, 2).await;
    (install.person_runtime)
        .remove_members(&install.person, &group, std::slice::from_ref(&id))
        .await
        .unwrap();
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
    std::fs::remove_file(work.join(GO)).unwrap();
    let long_turn = async || {
        let asked = model.asked(LONG, 1).await.len();
        install.say(&group, LONG).await;
        model.asked(LONG, asked + 1).await;
    };
    long_turn().await;
    arrives(AFTER).await;
    install.say(&group, "/stop").await;
    install
        .wait_for(&group_hex, "that a message was lost", |r| {
            r.item.event.header().title == "OpenClaw dropped a message"
        })
        .await;
    // It does the same when it starts a new session. So what is sent after `/new` is held back until
    // then, and is answered in the new session. What stands behind a `/new` is, too, and there OpenClaw
    // does not say in the chat that it has started one (D-235).
    long_turn().await;
    arrives("/new").await;
    for (text, session) in [(AFTER, "#2"), (&format!("/new {AFTER}"), "#3")] {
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
    // While it runs it writes in the folder that goes away next, and part of that would stay.
    drop(new_gateway);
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
