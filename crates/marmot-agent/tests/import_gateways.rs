//! Moving one of today's gateway installs over (M4's "done when", D-089): Hermes and OpenClaw, each
//! starting from a synthetic legacy `wn-agent` home (created directly via `MarmotAppRuntime` with
//! `wn-agent`'s welcomer allow-list, systemd unit, and a minimal legacy plugin stub, since MDK
//! #4329 removed `wn-agent` and `integrations/`). A person invites the agent and sends a message
//! before the move. Then the move, as `docs/move.md` says: the import, the steps it prints (our
//! installer with `--replace-plugin`, against the real gateway in its container image), the core
//! started as the installer's service starts it, and the gateway with our plugin. The person's next
//! message, sent once, is answered once, in the same chat, by the same agent key, in the turn that
//! message started, and no request the gateway makes to its model after the move holds anything
//! said before it.
//!
//! That is all a move alone can show, and all this file checks: it goes when the import does. What
//! our plugins do in a real gateway is in `gateways.rs`, after a fresh install.
//!
//! How the gateways run, what stands in and what it all needs is in `real_gateway`. The service
//! manager the import asks stands in too (`old_connector::Noted`): it notes what the import stops.
//! The scenarios do not get in each other's way. They run only when asked for:
//!
//! ```sh
//! cargo test -p marmot-agent --test import_gateways -- --ignored --nocapture
//! ```

mod common;
mod model_double;
mod old_connector;
mod person;
mod real_gateway;

use marmot_account::AccountHome;
use marmot_agent::import::{self, Connector, Options};
use marmot_agent::rights::Who;
use marmot_agent_events::State;
use marmot_agent_events::body::Body;
use old_connector::{BEFORE, Noted, follow, invited, places};
use person::{Invited, as_the_person, release, systemd};
use real_gateway::{
    Gateway, Model, agent_folder, answer, edit_json, free_port, hermes, launch, openclaw, run,
    scripted,
};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as Std;
use tokio::process::Child;

/// What the person writes after the move; before it, they write `old_connector::BEFORE`.
const AFTER: &str = "after the move";
/// What the scripted model answers to each.
const BEFORE_ANSWER: &str = "first answer";
const AFTER_ANSWER: &str = "second answer";

/// The scripted model's answers.
fn answers() -> Value {
    scripted(vec![
        answer(AFTER, AFTER_ANSWER),
        answer(BEFORE, BEFORE_ANSWER),
    ])
}

impl Invited {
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

    /// The import, as `docs/move.md` says for a gateway: the settings go in the agent's folder,
    /// where the installer looks for them. Checks the plan and what was written, and gives back the
    /// settings' path and what it said.
    fn import(&self, connector: Connector, unit: &str) -> (PathBuf, String) {
        let agent_folder = agent_folder(self.root(), connector.name());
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
        let agent_folder = agent_folder(self.root(), harness);
        assert!(
            !agent_folder.join("home").exists(),
            "no new identity: the agent keeps the one in its old home"
        );
        assert!(
            said.contains("keeps the identity it was imported with"),
            "{said}"
        );
    }

    /// The plugin of the old connector's that our installer put ours in the place of, where it keeps
    /// it aside.
    fn old_plugin(&self, harness: &str) -> PathBuf {
        std::fs::read_dir(agent_folder(self.root(), harness).join("backups"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("marmot.")
            })
            .expect("the old plugin is kept aside")
    }

    /// The core starts on the imported `settings`, and the gateway with our plugin. The person's next
    /// message is answered as this file's opening says. Ends the scenario.
    async fn goes_on(self, settings: &Path, model: &Model, mut gateway: Gateway) {
        let mut core = self.start_core(gateway.program, settings).await;
        let moved = model.requests().await;
        gateway.start();
        self.marked(&self.group_hex).await;

        let (group, group_hex) = (&self.group, &self.group_hex);
        let turn = self
            .exchange_after(group, group_hex, AFTER, AFTER_ANSWER)
            .await;
        self.wait_for(group_hex, "the end of its turn", |r| {
            let header = r.item.event.header();
            matches!(r.item.event.body(), Body::Turn(_))
                && header.state == State::Done
                && header.turn.as_ref().is_some_and(|t| t.as_str() == turn)
        })
        .await;
        assert_eq!(self.answers(group_hex, AFTER_ANSWER), 1, "answered once");
        assert_eq!(self.answers(group_hex, BEFORE_ANSWER), 0);
        self.nothing_from_before(model, moved).await;

        let _ = core.kill().await;
        self.end().await;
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
        launch(self.root(), harness, &self.home).await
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network"]
async fn a_hermes_install_moves_over() {
    let install = invited(".marmot-agents/hermes").await;
    let root = install.root().to_path_buf();
    let model = Model::serve(&answers()).await;
    let gateway = hermes(&install.root, &model);

    // The person's Hermes has the legacy wn-agent Marmot plugin and its settings.
    let hermes_home = root.join(".hermes");
    let config = hermes_home.join("config.yaml");
    let platform = format!(
        "platforms:\n  marmot:\n    enabled: true\n    home: {}\n    \
         socket_path: {}/dev/wn-agent.sock\n    account_id_hex: {}\n",
        install.home.display(),
        install.home.display(),
        install.agent,
    );
    let settings = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, settings + &platform).unwrap();
    std::fs::write(
        hermes_home.join(".env"),
        format!("MARMOT_ALLOWED_USERS={}\n", install.person),
    )
    .unwrap();
    install.write_unit("hermes");
    let plugin = hermes_home.join("plugins/marmot");
    old_hermes_plugin(&plugin);
    gateway.command(&["plugins", "enable", "marmot"]);

    // The move.
    let (settings, said) = install.import(Connector::Hermes, "wn-agent-hermes.service");
    install.install("hermes", &said);
    let kept = install.old_plugin("hermes");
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
    let pointed = gateway.command(&["config", "get", "platforms.marmot.home"]);
    assert_eq!(pointed.trim(), install.home.display().to_string());

    install.goes_on(&settings, &model, gateway).await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, and the network"]
async fn an_openclaw_install_moves_over() {
    let install = invited(".marmot-agents/openclaw").await;
    let root = install.root().to_path_buf();
    let model = Model::serve(&answers()).await;
    let gateway = openclaw(&install.root, &model, free_port());

    // Legacy wn-agent service, installed legacy plugin stub, and old channels.marmot settings.
    install.write_unit("openclaw");
    let download = root.join("download/openclaw-marmot-plugin.tgz");
    old_openclaw_plugin(&download);
    let packed = download.display().to_string();
    gateway.command(&[
        "plugins",
        "install",
        "--force",
        "--accept-capabilities",
        &packed,
    ]);
    gateway.command(&["plugins", "enable", "marmot"]);
    let home = install.home.display().to_string();
    let (agent, person) = (install.agent.clone(), install.person.clone());
    edit_json(&root.join(".openclaw/openclaw.json"), |c| {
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

    // The move.
    let (settings, said) = install.import(Connector::OpenClaw, "wn-agent-openclaw.service");
    install.install("openclaw", &said);
    let kept = install.old_plugin("openclaw");
    let package = |folder: &Path| {
        let text = std::fs::read_to_string(folder.join("package.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["name"].clone()
    };
    assert_eq!(
        package(&kept),
        "@marmot-protocol/openclaw-marmot",
        "the old plugin's"
    );
    let channel = gateway.command(&["config", "get", "channels.marmot", "--json"]);
    let channel: Value = serde_json::from_str(&channel).unwrap();
    assert_eq!(channel, json!({"enabled": true, "home": install.home}));

    install.goes_on(&settings, &model, gateway).await;
}
