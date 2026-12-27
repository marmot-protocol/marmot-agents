//! Hermes and OpenClaw as a person has them on their machine, with an agent of theirs in it: what
//! the tests of our plugins in the real gateways (`gateways.rs`) and of an install that moves over
//! (`import_gateways.rs`) share, and nothing that only one of them uses.
//!
//! The gateway is the real one, at the release its image in this repository pins. What stands in:
//! its model is the model double (`tools/model_double`), scripted, on the loopback address, which
//! answers each request by what the person's words in it say, so no model key is needed and nothing
//! leaves the machine. And there is no service manager: `systemctl` only notes what the installer
//! asks of it (`person::systemd`), and the test starts the core with the launcher the installer
//! writes.
//!
//! It needs Docker, and the network: for the images the first time, and for what a gateway and our
//! installers fetch. A gateway's home with its runtime takes some hundreds of megabytes in the
//! temporary folder: set `TMPDIR` to another one where that is small, with a path of at most 24
//! characters, since the agent's socket lies far below it.

use crate::common::within;
use crate::model_double::{Double, repository};
use crate::person::{Invited, chat_messages, stand_in};
use marmot_agent::EventKey;
use marmot_agent::carrier::{self, EDIT_KIND, ITEM_KIND};
use marmot_agent_events::body::Body;
use marmot_app::AppMessageQuery;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command as Std;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::process::{Child, Command};

/// What the scripted model answers when its script does not name the person's words.
pub const OTHER_ANSWER: &str = "some other answer";

/// How long a gateway may take to answer, from its start: it loads its plugins and runtime first.
pub const ANSWER: u64 = 300;

/// The scripted model: the model double (`tools/model_double`), an OpenAI-compatible endpoint on
/// the loopback address that answers every chat completion by what the person's prompt in it
/// says, streamed or not, and keeps the whole body of each request it was sent, oldest first.
pub struct Model {
    pub url: String,
    pub double: Double,
}

impl Model {
    pub async fn serve(script: &Value) -> Self {
        let double = Double::scripted_keeping_bodies(script).await;
        Self {
            url: format!("{}/v1", double.url),
            double,
        }
    }

    pub async fn requests(&self) -> usize {
        self.double.log().await.len()
    }

    /// The bodies of the requests the model was sent after the first `from`.
    pub async fn since(&self, from: usize) -> Vec<String> {
        self.double.bodies().await[from..].to_vec()
    }
}

/// A script: what the model does with each of these prompts, the first that fits counting, and
/// [`OTHER_ANSWER`] to all others.
pub fn scripted(mut prompts: Vec<Value>) -> Value {
    prompts.push(answer("", OTHER_ANSWER));
    json!({"prompts": prompts, "side": [{"text": OTHER_ANSWER}]})
}

/// The model answers each prompt that holds `when` with `text`.
pub fn answer(when: &str, text: &str) -> Value {
    json!({"when": when, "replies": [[{"text": text}]], "repeat": true})
}

/// Runs a program to its end, and stops the test if it fails, saying what it printed.
pub fn run(command: &mut Std, what: &str) -> String {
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

/// A gateway on the person's machine. Its container is that machine for it: it runs until this is
/// dropped, with the person's folder at its own path and on this machine's network, so that the
/// gateway reaches the scripted model on the loopback address. The gateway's commands run in it, and
/// so does the gateway once it is started. Each sees the other's processes, as on one machine:
/// OpenClaw's commands check that the gateway holding its state is alive.
pub struct Gateway {
    /// Its command: `hermes` or `openclaw`.
    pub program: &'static str,
    /// The container's name.
    container: String,
    /// The person's folder. What the gateway writes there once it is deleted would stay, so it lasts
    /// as long as the gateway, also when a step fails.
    root: Arc<TempDir>,
    _running: Option<Child>,
}

impl Gateway {
    /// Starts the container, with these settings in its environment, and puts the gateway's command
    /// in the person's `~/bin`, where they and our installer find it. The gateway is no service here,
    /// so its restart is only noted, in `~/calls`: the test starts it.
    fn new(program: &'static str, image: &str, folder: &Arc<TempDir>, env: &[String]) -> Self {
        let root = folder.path();
        let container = format!("marmot-test-{program}-{}", std::process::id());
        // As this user, who owns the person's folder.
        let (uid, gid) = ids();
        let mut create = Std::new("docker");
        create
            .args(["create", "--init", "--network", "host"])
            .args(["--name", &container])
            .args(["--user", &format!("{uid}:{gid}")])
            .arg(format!(
                "--mount=type=bind,source={0},target={0}",
                root.display()
            ))
            .arg(format!("--workdir={}", root.display()))
            .args(env.iter().map(|setting| format!("--env={setting}")))
            .args(["--entrypoint", "sleep", image, "infinity"]);
        run(&mut create, "creating the gateway's container");
        // Only from here on is a container of this name ours to remove.
        let gateway = Self {
            program,
            container,
            root: folder.clone(),
            _running: None,
        };
        run(
            Std::new("docker").args(["start", &gateway.container]),
            "starting the gateway's container",
        );
        let inside = gateway.inside().join(" ");
        let command = format!(
            "if [ \"$*\" = 'gateway restart' ]; then echo \"{program} $*\" >>\"$HOME/calls\"; exit; fi\n\
             exec docker {inside} \"$@\""
        );
        stand_in(root, program, &command);
        gateway
    }

    /// What `docker` is given to run the gateway's command in the container. The image's own settings
    /// for its plugin (`MARMOT_AGENT_HOME`, which would point our plugin elsewhere, and
    /// `MARMOT_ALLOW_ALL_USERS`) are taken out first: a person's own gateway has neither.
    fn inside(&self) -> [&str; 9] {
        let container = self.container.as_str();
        let [home, all] = ["MARMOT_AGENT_HOME", "MARMOT_ALLOW_ALL_USERS"];
        [
            "exec",
            "-i",
            container,
            "env",
            "-u",
            home,
            "-u",
            all,
            self.program,
        ]
    }

    /// Runs a command of the gateway's to its end, as the person types it, and gives what it printed.
    pub fn command(&self, args: &[&str]) -> String {
        let program = self.root.path().join("bin").join(self.program);
        let typed = format!("{} {}", self.program, args.join(" "));
        run(Std::new(program).args(args), &typed)
    }

    /// Starts the gateway. Of its output, only the plugins' own lines, which name what happened by
    /// kind (D-071), are kept, in `plugin.log` in the person's folder, to show when a step fails.
    pub fn start(&mut self) {
        let mut child = Command::new("docker")
            .args(self.inside())
            .args(["gateway", "run"])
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
            let log = self.root.path().join("plugin.log");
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
        self._running = Some(child);
    }
}

impl Drop for Gateway {
    /// Removes the container with all that runs in it, and the volume its image makes for its data.
    fn drop(&mut self) {
        let _ = Std::new("docker")
            .args(["rm", "-f", "-v", &self.container])
            .output();
    }
}

/// The repository's Hermes image, built for this user as `python/hermes/run.sh` builds it, when
/// it is not there.
pub fn hermes_image() -> String {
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

/// Hermes as the person has it before anything of Marmot's: with its model, in `~/.hermes`.
pub fn hermes(folder: &Arc<TempDir>, model: &Model) -> Gateway {
    let root = folder.path();
    let home = root.join(".hermes");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!(
            "model:\n  default: scripted\n  provider: custom\n  base_url: {}\n  \
             key_env: SCRIPTED_MODEL_KEY\n  context_length: 128000\n",
            model.url,
        ),
    )
    .unwrap();
    let env = [
        format!("HERMES_HOME={}", home.display()),
        "SCRIPTED_MODEL_KEY=none".into(),
        // Our plugin's own log lines, by kind only (D-071), shown when a step fails.
        format!("MARMOT_LOG={}", root.join("plugin.log").display()),
        // Where Python keeps what it compiled. In the image, Hermes's own folder is not this user's to
        // write in, as it is where a person installed Hermes, and each command would compile all of it.
        "PYTHONPYCACHEPREFIX=/tmp/pycache".into(),
    ];
    Gateway::new("hermes", &hermes_image(), folder, &env)
}

/// The repository's OpenClaw image, built as `packages/openclaw/run.sh` builds it, when it is not
/// there.
pub fn openclaw_image() -> String {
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
pub fn edit_json(file: &Path, change: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    change(&mut value);
    std::fs::write(file, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
}

/// A port on the loopback address nothing listens on now, for the gateway's own. It is let go of
/// before the gateway takes it, so it is one the system does not hand out by itself, below its
/// range of ports for the other end of a connection (`ip_local_port_range`): only a program that
/// asks for it by number can take it meanwhile. A second OpenClaw that runs beside this one is
/// another test program's, which looks from a port of its own on.
pub fn free_port() -> u16 {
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

/// OpenClaw as the person has it before anything of Marmot's: set up, with its model, its own port
/// on this machine and the agent's workspace, `~/work`.
pub fn openclaw(folder: &Arc<TempDir>, model: &Model, port: u16) -> Gateway {
    let root = folder.path();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let env = [
        format!("HOME={}", root.display()),
        format!("OPENCLAW_HOME={}", root.display()),
        "SCRIPTED_MODEL_KEY=none".into(),
    ];
    let gateway = Gateway::new("openclaw", &openclaw_image(), folder, &env);
    gateway.command(&[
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
    ]);
    edit_json(&root.join(".openclaw/openclaw.json"), |c| {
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
    gateway
}

/// The folder our installer keeps this gateway's agent in.
pub fn agent_folder(root: &Path, harness: &str) -> PathBuf {
    root.join(".local/share/marmot-agent/agents").join(harness)
}

/// Starts the core of this gateway's agent, whose account home is `home`, with the installer's
/// launcher, and waits until it serves its socket.
pub async fn launch(root: &Path, harness: &str, home: &Path) -> Child {
    let core = Command::new(agent_folder(root, harness).join("start"))
        .env("HOME", root)
        .kill_on_drop(true)
        .spawn()
        .expect("the launcher starts the core");
    let socket = home.join("socket/marmot-agent.sock");
    within(60, || {
        (socket.exists() && home.join("connector.token").exists()).then_some(())
    })
    .await;
    core
}

impl Invited {
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// The agent's messages in the chat that say `text`.
    pub fn answers(&self, group_hex: &str, text: &str) -> usize {
        chat_messages(&self.person_runtime, &self.person, group_hex)
            .iter()
            .filter(|m| m.sender == self.agent && m.plaintext.contains(text))
            .count()
    }

    /// The person writes `text` once, and in a group names the agent, which otherwise would not
    /// answer there.
    pub async fn say(&self, group: &cgka_traits::GroupId, text: &str) -> EventKey {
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
    pub async fn exchange_after(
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
    pub fn answered_in(&self, group_hex: &str, prompt: &EventKey, answer: &str) -> Option<String> {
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

    /// Every version of every item the agent sent in the chat, read back, oldest first, each with
    /// its own event's id.
    pub fn items(&self, group_hex: &str) -> Vec<(EventKey, carrier::Read)> {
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

    /// Waits for the item version `found` picks, and gives it with its item's first event.
    pub async fn wait_for(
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

    /// Waits until the core's state names `hex`: a chat, once the core has marked where it stands,
    /// which it does on its first start for every chat already there, reading none of it as a
    /// prompt; or a person, once it has read what they wrote.
    pub async fn marked(&self, hex: &str) {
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

    /// Prints the plugin's own log lines, which name what happened by kind only (D-071), when a
    /// step fails.
    pub fn show_log(&self) {
        if let Ok(log) = std::fs::read_to_string(self.root().join("plugin.log")) {
            println!("the plugin's log:\n{log}");
        }
    }

    pub async fn end(self) {
        self.person_runtime.shutdown().await;
        drop(self.relay);
    }
}
