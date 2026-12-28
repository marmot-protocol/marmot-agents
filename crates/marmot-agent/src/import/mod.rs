//! `marmot-agent import`: takes over one of today's connector installs (D-089).
//!
//! The agent keeps its account home where it is, so it keeps its identity, its keys, its
//! encryption state and every group it is in. The import reads the old install without changing
//! it and makes a plan: which connector it is, its one identity, its relays, and how its
//! allow-lists become the owner, who may prompt, who may approve and who may invite (D-010). Then
//! it stops and disables the old services, keeping their files; takes the home's runtime lease,
//! so nothing else runs on it; backs up the whole home, since MDK upgrades its storage forward
//! only and the core has not opened it yet; and writes the settings (D-073). Nothing here opens
//! the store.
//!
//! A step that fails there leaves the person without an agent. So the plan first checks of each
//! step what can be known without taking it, and a dry run, which ends with the plan, fails where
//! the import would.
//!
//! The rule throughout: the new settings never let anyone do more than the old install let them.
//! Where the old lists disagree, only what they all allow is kept; where what the old install
//! allowed cannot be read for certain, it counts as allowing nobody, and the old settings that
//! may have applied are named, with their values, to check by hand (D-135); and where the owner
//! is not the one person the old install let both invite and prompt the agent, it must be named.
//!
//! - [`services`]: finding, reading and stopping the old services.
//! - [`backup`]: the checked, owner-only copy of the home.
//! - [`next`]: what is left for the person to do, up to the agent running as a service.

pub mod backup;
pub mod next;
pub mod services;

use crate::config::Config;
use crate::home;
use crate::keys::PubKey;
use crate::rights::Who;
use marmot_account::AccountHome;
use marmot_app::{MARMOT_ROOT_RUNTIME_LOCK_FILE, MarmotRootRuntimeLease};
use serde::Deserialize;
use services::{Role, Service, Services};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The page about the move, for what is too long to print.
const PAGE: &str = "https://github.com/marmot-protocol/marmot-agents/blob/master/docs/move.md";

/// The White Noise relays `wn-agent` uses when it is given none.
const DEFAULT_RELAYS: [&str; 2] = [
    "wss://relay.eu.whitenoise.chat",
    "wss://relay.us.whitenoise.chat",
];

/// One of today's connectors, as MDK's installers set them up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connector {
    /// `wn-claude`, a terminal harness.
    Claude,
    /// `wn-codex`, a terminal harness.
    Codex,
    /// `wn-opencode`, a terminal harness.
    OpenCode,
    /// `wn-pi`, a terminal harness.
    Pi,
    /// `wn-goose`, a terminal harness.
    Goose,
    /// The Hermes platform plugin.
    Hermes,
    /// The OpenClaw channel plugin.
    OpenClaw,
    /// `wn-agent` alone, for a client of its own socket.
    Custom,
}

const CONNECTORS: [Connector; 8] = [
    Connector::Claude,
    Connector::Codex,
    Connector::OpenCode,
    Connector::Pi,
    Connector::Goose,
    Connector::Hermes,
    Connector::OpenClaw,
    Connector::Custom,
];

impl Connector {
    /// The name `--harness` takes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Goose => "goose",
            Self::Hermes => "hermes",
            Self::OpenClaw => "openclaw",
            Self::Custom => "custom",
        }
    }

    /// The name people know it by.
    pub fn title(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
            Self::Goose => "Goose",
            Self::Hermes => "Hermes",
            Self::OpenClaw => "OpenClaw",
            Self::Custom => "wn-agent for a custom client",
        }
    }

    /// The connector `--harness` names.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        let name = if name == "standalone" {
            "custom"
        } else {
            &name
        };
        CONNECTORS.into_iter().find(|c| c.name() == name)
    }

    /// The home's folder name the installer picks by default.
    fn folder(self) -> &'static str {
        match self {
            Self::OpenCode => "harnesses",
            Self::Custom => "standalone",
            other => other.name(),
        }
    }

    /// The account label the installer picks by default.
    fn label(self) -> &'static str {
        match self {
            Self::Claude => "claude-harness-agent",
            Self::Codex => "codex-harness-agent",
            Self::OpenCode => "terminal-harness-agent",
            Self::Pi => "pi-harness-agent",
            Self::Goose => "goose-harness-agent",
            Self::Hermes => "hermes-agent",
            Self::OpenClaw => "openclaw-agent",
            Self::Custom => "standalone-agent",
        }
    }

    /// The prefix of a terminal harness's own settings, such as `WN_CODEX`.
    fn env_prefix(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("WN_CLAUDE"),
            Self::Codex => Some("WN_CODEX"),
            Self::OpenCode => Some("WN_OPENCODE"),
            Self::Pi => Some("WN_PI"),
            Self::Goose => Some("WN_GOOSE"),
            _ => None,
        }
    }

    /// The harness program a terminal harness runs by default.
    fn program(self) -> &'static str {
        match self {
            Self::OpenCode => "opencode",
            other => other.name(),
        }
    }
}

/// Where the import looks for what lives outside the home.
#[derive(Clone)]
pub struct Places {
    /// The person's own folder: the working folder by default, and `%h` in a systemd unit.
    pub user_home: PathBuf,
    /// Where systemd user units are.
    pub systemd_units: PathBuf,
    /// Where LaunchAgents are.
    pub launch_agents: PathBuf,
    /// Hermes's home, whose `.env` holds its allow-list.
    pub hermes_home: PathBuf,
    /// OpenClaw's settings file, which holds its allow-list.
    pub openclaw_config: PathBuf,
    /// Where our installers keep the agents.
    pub installed: PathBuf,
    /// Where our installers are, if this program is in an unpacked release.
    pub installers: PathBuf,
}

impl Places {
    /// The places for the user running the import, from `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
    /// `HERMES_HOME` and `OPENCLAW_HOME` as the installers read them.
    pub fn of_this_user() -> Result<Self, String> {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        let home = PathBuf::from(var("HOME").ok_or("HOME is not set")?);
        let config = var("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        let data = var("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
        let openclaw = var("OPENCLAW_HOME").map_or_else(|| home.clone(), PathBuf::from);
        // A release has the program in `bin`, and the installers beside that, in `install`.
        let program = std::env::current_exe().and_then(std::fs::canonicalize);
        let program = program.unwrap_or_default();
        let release = program.ancestors().nth(2).unwrap_or(Path::new(""));
        Ok(Self {
            systemd_units: config.join("systemd/user"),
            launch_agents: home.join("Library/LaunchAgents"),
            hermes_home: var("HERMES_HOME").map_or_else(|| home.join(".hermes"), PathBuf::from),
            openclaw_config: openclaw.join(".openclaw/openclaw.json"),
            installed: data.join("marmot-agent"),
            installers: release.join("install"),
            user_home: home,
        })
    }
}

/// What the person asked for.
#[derive(Clone)]
pub struct Options {
    /// The old account home.
    pub home: PathBuf,
    /// The connector, when the home does not say.
    pub harness: Option<String>,
    /// The owner, when the old install does not establish one.
    pub owner: Option<String>,
    /// The harness's working folder; the person's own folder by default.
    pub cwd: Option<String>,
    /// Where the settings go; `marmot-agent.toml` in the home by default.
    pub settings: Option<PathBuf>,
    /// Services that name the home but do not run the old connector's programs, which the
    /// person has said to leave running.
    pub leave_running: Vec<String>,
    /// Where to look outside the home.
    pub places: Places,
    /// The time, which names the backup.
    pub now: SystemTime,
}

/// What the import will do.
pub struct Plan {
    /// The connector.
    pub connector: Connector,
    /// How the connector was told.
    pub found_by: &'static str,
    /// The home, which stays where it is.
    pub home: PathBuf,
    /// The agent's own public key.
    pub agent: PubKey,
    /// Who owns it.
    pub owner: PubKey,
    /// Who may prompt.
    pub prompt: Who,
    /// Who may approve.
    pub approve: Who,
    /// Who, besides the owner, may invite it.
    pub invite: Vec<PubKey>,
    /// Its relays.
    pub relays: Vec<String>,
    /// Whether it used relays on this machine.
    pub allow_loopback_relays: bool,
    /// The folders the agent may send files from: those the old connector allowed.
    pub files_from: Vec<String>,
    /// The harness's section of the settings.
    pub section: String,
    /// The old connector's services, to stop and disable.
    pub services: Vec<Service>,
    /// Other services that name the home, which the person said to leave running.
    pub left_running: Vec<Service>,
    /// The old connector's socket, which must be dead before the backup.
    pub old_socket: PathBuf,
    /// Where the backup goes.
    pub backup: PathBuf,
    /// Where the settings go.
    pub settings: PathBuf,
    /// The settings, as they will be written.
    pub settings_text: String,
    /// What was carried over, in words.
    pub mapped: Vec<String>,
    /// What was not, in words.
    pub not_mapped: Vec<String>,
    /// What the person does after the import.
    pub next: next::Next,
    /// Old settings to check by hand, where only the owner may prompt now.
    pub review: Vec<String>,
    /// The backups of this home that earlier imports left, for the person to remove.
    pub earlier_backups: Vec<PathBuf>,
    /// Those that an earlier import did not finish.
    pub unfinished_backups: Vec<PathBuf>,
}

/// Keys, relay addresses, paths and the settings stay out of logs (D-071): only the shape is shown.
impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("connector", &self.connector)
            .field("relays", &self.relays.len())
            .field("invite", &self.invite.len())
            .field("files_from", &self.files_from.len())
            .field("services", &self.services)
            .finish_non_exhaustive()
    }
}

/// The invite policy, as `wn-agent` reads it from its allow-list record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum InvitePolicy {
    Deny,
    #[default]
    Allowlist,
    #[serde(alias = "any-authenticated-direct")]
    AnyAuthenticatedDirect,
    #[serde(alias = "any-authenticated")]
    AnyAuthenticated,
}

/// The old welcomer allow-list, as `wn-agent` keeps it in `dev/agent-allowlist/<account>.json`.
#[derive(Deserialize)]
struct AllowlistRecord {
    account_id_hex: String,
    #[serde(default)]
    invite_policy: InvitePolicy,
    welcomer_account_ids_hex: Vec<String>,
}

/// Who the old install let do something.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Allowed {
    /// These people, and nobody else; none at all when empty.
    People(BTreeSet<PubKey>),
    /// Anyone.
    Everyone,
}

impl Allowed {
    fn nobody() -> Self {
        Self::People(BTreeSet::new())
    }

    /// What both allow.
    fn and(&self, other: &Allowed) -> Allowed {
        match (self, other) {
            (Self::Everyone, x) | (x, Self::Everyone) => x.clone(),
            (Self::People(a), Self::People(b)) => {
                Self::People(a.intersection(b).cloned().collect())
            }
        }
    }

    fn lets(&self, person: &PubKey) -> bool {
        match self {
            Self::Everyone => true,
            Self::People(people) => people.contains(person),
        }
    }
}

/// Who the old install let write to the agent, and where that was read.
struct Senders {
    allowed: Allowed,
    /// The places it was read from, in words; empty when it could not be established.
    from: Vec<String>,
    /// Where it could not be established: each old setting that may have applied, with its
    /// old value, for the person to check and widen `prompt` by hand (D-135).
    review: Vec<String>,
}

/// Reads the old install, changing nothing, works out what the import will do, and checks that
/// it can finish: what would stop it part way, with the old agent already off, stops it here, and
/// a dry run too. `services` is asked how the old services ran.
pub fn plan(options: &Options, services: &mut dyn Services) -> Result<Plan, String> {
    let unchanged = |why| format!("{why}. Nothing was changed");
    within_reach(&options.home).map_err(unchanged)?;
    let plan = read(options, services)?;
    check(&plan, services).map_err(unchanged)?;
    Ok(plan)
}

/// Checks each step of [`carry_out`], in its order, as far as that can be done without changing
/// anything.
fn check(plan: &Plan, services: &mut dyn Services) -> Result<(), String> {
    for service in &plan.services {
        services.can_stop(service)?;
    }
    // Until it is stopped, the old connector uses the home itself. With none to stop, whatever
    // uses the home now would still use it then.
    if !plan.services.iter().any(|s| s.role == Role::Connector) {
        not_in_use(plan)?;
    }
    backup::can_take(&plan.home, &plan.backup).map_err(|why| {
        let backup = plan.backup.display();
        format!("the home cannot be backed up to {backup}, as {why}")
    })?;
    backup::can_make(&plan.settings).map_err(|why| {
        let settings = plan.settings.display();
        format!("the settings cannot be written to {settings}, as {why}")
    })
}

/// Checks that nothing serves the old connector's socket or holds the home's runtime lease. It goes
/// about the lease as MDK does, but leaves out what changes something: making the lock file, and
/// setting its permissions.
fn not_in_use(plan: &Plan) -> Result<(), String> {
    use rustix::fs::{FlockOperation, flock};
    use std::io::ErrorKind;
    let lock = plan.home.join(MARMOT_ROOT_RUNTIME_LOCK_FILE);
    let locked = fs_private::open_existing_regular_nofollow(
        &lock,
        std::fs::File::options().read(true).write(true),
    )
    .and_then(|file| Ok(flock(file, FlockOperation::NonBlockingLockExclusive)?));
    let sign = match locked {
        Err(e) if e.kind() == ErrorKind::WouldBlock => {
            "another program holds the home's runtime lease"
        }
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(format!(
                "the home's runtime lease could not be taken: {}: {e}",
                lock.display()
            ));
        }
        _ if std::os::unix::net::UnixStream::connect(&plan.old_socket).is_ok() => {
            "something serves the old connector's socket"
        }
        _ => return Ok(()),
    };
    Err(format!(
        "{sign}, so the home is in use, perhaps by a `wn-agent` started by hand; stop it and run \
         the import again"
    ))
}

/// Refuses a home that MDK would not take the lease of later. It goes to a home only by its own
/// path, with no `..` in it and no link but those the system made, through folders it can read.
fn within_reach(home: &Path) -> Result<(), String> {
    let Err(why) = fs_private::inspect_directory_path(home) else {
        return Ok(());
    };
    match std::fs::canonicalize(home) {
        Ok(own) if own != home => Err(format!(
            "give the old home by its own path, with no link and no `..` in it: {}, not {}",
            own.display(),
            home.display()
        )),
        _ => Err(format!("the old home cannot be used: {why}")),
    }
}

/// Reads the old install, changing nothing, and works out what the import will do.
#[expect(clippy::too_many_lines, reason = "#518: it goes with the import")]
fn read(options: &Options, services: &mut dyn Services) -> Result<Plan, String> {
    let home = &options.home;
    if !home.is_dir() {
        return Err("the old home is not a folder".into());
    }
    if !home.is_absolute() {
        return Err("give the old home as an absolute path".into());
    }
    // What is still aside in it may be the lists of who may invite and prompt, and without them that is nobody (D-245).
    if home::in_parts(home).map_err(|why| why.to_string())? {
        return Err(format!("the old home {}", home::IN_PARTS));
    }
    let accounts = AccountHome::open(home)
        .accounts()
        .map_err(|_| "the home's accounts could not be read")?;
    let signing: Vec<_> = accounts.into_iter().filter(|a| a.local_signing).collect();
    let account = match signing.as_slice() {
        [one] => one.clone(),
        [] => {
            return Err("the home holds no identity of its own; is it a connector's home?".into());
        }
        several => {
            return Err(format!(
                "the home holds {} identities, and the core runs every identity in its home. Each \
                 identity is its own program (D-072), so a home with several cannot be taken \
                 over in place; nothing was changed",
                several.len()
            ));
        }
    };
    let agent = PubKey(account.account_id_hex.clone());
    let places = &options.places;
    let found = services::find(
        home,
        &places.systemd_units,
        &places.launch_agents,
        &places.user_home,
        services,
    );
    if let Some((name, doubt)) = found
        .iter()
        .filter(|s| s.role != Role::Other)
        .find_map(|s| Some((&s.name, s.doubt.as_ref()?)))
    {
        return Err(format!(
            "{name} runs the old connector on this home, but how it ran cannot be read for \
             certain: {doubt}. Write its settings out plainly in its unit (no `$` references or \
             patterns, every environment file readable), run `systemctl --user daemon-reload` and \
             restart it, then run the import again; or remove it if it is not in use. Nothing \
             was changed"
        ));
    }
    let (others, services): (Vec<Service>, Vec<Service>) =
        found.into_iter().partition(|s| s.role == Role::Other);
    let unnamed: Vec<&str> = others
        .iter()
        .filter(|s| !options.leave_running.contains(&s.name))
        .map(|s| s.name.as_str())
        .collect();
    if !unnamed.is_empty() {
        return Err(format!(
            "these services name the home but do not run the old connector's programs, so the \
             import does not stop them: {}. If they must stop, stop them yourself; if they may \
             keep running, say so with `--leave-running <name>` for each. Nothing was changed",
            unnamed.join(", ")
        ));
    }
    if let Some(name) = options
        .leave_running
        .iter()
        .find(|n| !others.iter().any(|s| &s.name == *n))
    {
        return Err(format!(
            "`--leave-running {name}` names no other service found on this home"
        ));
    }
    let connectors: Vec<&Service> = services
        .iter()
        .filter(|s| s.role == Role::Connector)
        .collect();
    if connectors.len() > 1 {
        return Err(format!(
            "{} wn-agent services run on this home, so which settings it ran with is not clear; \
             remove the ones not in use and run the import again. Nothing was changed",
            connectors.len()
        ));
    }
    let connector_service = connectors.first().copied();
    let (connector, found_by) = detect(options, &account.label, &services)?;

    let mut mapped = Vec::new();
    let mut not_mapped = Vec::new();

    // Who may invite, and who may write to the agent.
    let (policy, welcomers) = read_allowlist(home, &agent, &mut not_mapped);
    let old_socket = connector_service
        .and_then(|s| s.values_of("--socket").pop())
        .map_or_else(|| home.join("dev/wn-agent.sock"), PathBuf::from);
    let senders = read_senders(
        connector,
        home,
        &agent,
        &old_socket,
        places,
        &services,
        &mut not_mapped,
    );
    let env = harness_env(connector, home, &services);

    // The owner prompts, approves and invites, so only someone the old install let both invite
    // and prompt the agent becomes the owner unasked.
    let may_invite = match policy {
        InvitePolicy::Allowlist => Allowed::People(welcomers.clone()),
        InvitePolicy::AnyAuthenticated => Allowed::Everyone,
        // Anyone, but into a chat of two only, which the core has no setting for.
        InvitePolicy::Deny | InvitePolicy::AnyAuthenticatedDirect => Allowed::nobody(),
    };
    let owner = match &options.owner {
        Some(given) => {
            let owner = parse_key(given).ok_or("`--owner` is not a public key")?;
            mapped.push("the owner: `--owner`".into());
            if !may_invite.lets(&owner) {
                not_mapped.push(
                    "the owner named with `--owner` may now invite the agent, which the old \
                     install did not let them do"
                        .into(),
                );
            }
            if !senders.allowed.lets(&owner) {
                not_mapped.push(
                    "the owner named with `--owner` may now prompt the agent and answer its \
                     questions, which the old install did not let them do"
                        .into(),
                );
            }
            owner
        }
        None => match may_invite.and(&senders.allowed) {
            Allowed::People(people) => {
                let count = people.len();
                let mut people = people.into_iter();
                match (people.next(), people.next()) {
                    (Some(one), None) => {
                        mapped.push(
                            "the owner: the one person the old install let both invite and \
                             prompt the agent"
                                .into(),
                        );
                        one
                    }
                    _ => {
                        return Err(format!(
                            "the old install let {count} people both invite and prompt the \
                             agent, so who owns it is not clear; name the owner with `--owner \
                             <npub or hex>`. Nothing was changed"
                        ));
                    }
                }
            }
            Allowed::Everyone => {
                return Err(
                    "the old install let anyone invite and prompt the agent, so who owns it is \
                     not clear; name the owner with `--owner <npub or hex>`. Nothing was changed"
                        .into(),
                );
            }
        },
    };

    let others_than_owner = |people: &BTreeSet<PubKey>| -> Vec<PubKey> {
        people.iter().filter(|p| **p != owner).cloned().collect()
    };
    let invite = match policy {
        InvitePolicy::Allowlist => others_than_owner(&welcomers),
        InvitePolicy::AnyAuthenticated => {
            not_mapped.push(
                "the invite policy let anyone invite the agent; the core has no such setting, so \
                 only the owner and the people on the old allow-list may invite it"
                    .into(),
            );
            others_than_owner(&welcomers)
        }
        InvitePolicy::AnyAuthenticatedDirect => {
            not_mapped.push(
                "the invite policy let anyone invite the agent into a chat of two; the core has \
                 no such setting, so only the owner may invite it"
                    .into(),
            );
            Vec::new()
        }
        InvitePolicy::Deny => {
            not_mapped.push("invites were refused from everyone; only the owner may invite".into());
            Vec::new()
        }
    };
    mapped.push(format!(
        "who may invite: the owner and {} other people from the old allow-list",
        invite.len()
    ));

    let prompt = match &senders.allowed {
        Allowed::Everyone => {
            mapped.push(format!(
                "who may prompt: everyone in the chat, as {} allowed",
                senders.from.join(" and ")
            ));
            Who::Everyone
        }
        Allowed::People(people) => {
            let people = others_than_owner(people);
            if !senders.from.is_empty() {
                mapped.push(format!(
                    "who may prompt: the owner and {} other people, as {} allowed",
                    people.len(),
                    senders.from.join(" and ")
                ));
            }
            if people.is_empty() {
                Who::Owner
            } else {
                Who::People(people)
            }
        }
    };
    not_mapped.push(approve_note(connector).into());

    // Relays, as the old service ran.
    let (relays, allow_loopback_relays) = match connector_service {
        Some(service) => {
            // wn-agent splits each `--relay` at commas.
            let mut relays: Vec<String> = service
                .values_of("--relay")
                .iter()
                .flat_map(|r| csv(r))
                .collect();
            let mut from = "the old service's command line";
            if relays.is_empty()
                && let Some(list) = service
                    .env("MARMOT_RELAYS")
                    .or_else(|| service.env("MARMOT_RELAY"))
            {
                relays = csv(list);
                from = "the old service's environment";
            }
            if relays.is_empty() && !service.has("--no-default-relays") {
                relays = DEFAULT_RELAYS.map(String::from).to_vec();
                from = "wn-agent's defaults, as the old service named none";
            }
            mapped.push(format!("the relays: {}, from {from}", relays.len()));
            (relays, service.has("--allow-loopback-relays"))
        }
        None => {
            not_mapped.push(
                "no service runs on this home, so its relays could not be read; the White \
                 Noise relays wn-agent uses by default are set"
                    .into(),
            );
            (DEFAULT_RELAYS.map(String::from).to_vec(), false)
        }
    };
    if relays.is_empty() {
        return Err(
            "the old service ran with no relays (`--no-default-relays` and none named), so it \
             was offline; the core needs relays. Nothing was changed"
                .into(),
        );
    }

    let backup = backup::place_for(home, options.now);
    let files_from = files_from(
        connector_service,
        home,
        &backup,
        &mut mapped,
        &mut not_mapped,
    );

    let cwd = options
        .cwd
        .clone()
        .unwrap_or_else(|| options.places.user_home.to_string_lossy().into_owned());
    let section = section(connector, &cwd, &env, &mut mapped, &mut not_mapped);

    let settings = options
        .settings
        .clone()
        .unwrap_or_else(|| home.join("marmot-agent.toml"));
    if settings.is_dir() || settings.as_os_str().as_encoded_bytes().ends_with(b"/") {
        return Err(format!(
            "`--settings` names a folder, {}; name the file to write, such as {}",
            settings.display(),
            settings.join("settings.toml").display()
        ));
    }
    if std::fs::symlink_metadata(&settings).is_ok() {
        return Err(format!(
            "the settings file {} is already there; move it away or give another with \
             `--settings`",
            settings.display()
        ));
    }
    if std::fs::symlink_metadata(&backup).is_ok() {
        return Err("the backup folder is already there".into());
    }

    let mut plan = Plan {
        connector,
        found_by,
        home: home.clone(),
        agent,
        owner,
        prompt,
        approve: Who::Owner,
        invite,
        relays,
        allow_loopback_relays,
        files_from,
        section,
        services,
        left_running: others,
        old_socket,
        backup,
        settings,
        settings_text: String::new(),
        mapped,
        not_mapped,
        next: next::Next::default(),
        review: senders.review,
        earlier_backups: backup::backups_of(home),
        unfinished_backups: backup::partials_of(home),
    };
    plan.settings_text = settings_text(&plan, options.now);
    Config::parse(&plan.settings_text).map_err(|e| format!("the settings made are wrong: {e}"))?;
    plan.not_mapped
        .extend(next::refused_folder(&plan, &cwd, places));
    plan.next = next::after(&plan, &cwd, places);
    Ok(plan)
}

/// The folders the agent may send files from: the old connector's `--media-allowed-root`
/// folders, never the working folder by default, and never one that is, holds or lies inside
/// the account home or its backup (D-090). Each is found as `wn-agent` found it: its `..` taken
/// away by the words first, then its links followed; one `wn-agent` could not find is left out.
fn files_from(
    service: Option<&Service>,
    home: &Path,
    backup: &Path,
    mapped: &mut Vec<String>,
    not_mapped: &mut Vec<String>,
) -> Vec<String> {
    let roots = service.map_or_else(Vec::new, |s| s.values_of("--media-allowed-root"));
    let resolve = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let home = resolve(home);
    let backup = match (backup.parent(), backup.file_name()) {
        (Some(parent), Some(name)) => resolve(parent).join(name),
        _ => backup.to_path_buf(),
    };
    let mut kept = Vec::new();
    let mut refused = 0;
    for root in &roots {
        let path = Path::new(root);
        if !path.is_absolute() {
            refused += 1;
            continue;
        }
        // `link/../out` is `out` beside the link, not beside where the link leads.
        let Ok(path) = std::fs::canonicalize(lexical(path)) else {
            refused += 1;
            continue;
        };
        let overlaps = |other: &Path| path.starts_with(other) || other.starts_with(&path);
        if overlaps(&home) || overlaps(&backup) {
            refused += 1;
            continue;
        }
        let root = path.to_string_lossy().into_owned();
        if !kept.contains(&root) {
            kept.push(root);
        }
    }
    if kept.is_empty() && refused == 0 {
        mapped.push(
            "the folders the agent may send files from: none, as the old connector allowed none"
                .into(),
        );
    } else {
        mapped.push(format!(
            "the folders the agent may send files from: {}, the old connector's \
             `--media-allowed-root` folders",
            kept.len()
        ));
    }
    if refused > 0 {
        not_mapped.push(format!(
            "{refused} of the old connector's media folders were left out, being relative, not \
             there, or being, holding or lying inside the account home or its backup"
        ));
    }
    kept
}

/// A path with `.` and `..` taken away by the words alone, as `wn-agent` takes them away before
/// it follows any link.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Which connector the home belongs to, and how that was told.
fn detect(
    options: &Options,
    label: &str,
    services: &[Service],
) -> Result<(Connector, &'static str), String> {
    if let Some(name) = &options.harness {
        let connector = Connector::from_name(name).ok_or(
            "`--harness` takes claude, codex, opencode, pi, goose, hermes, openclaw or custom",
        )?;
        return Ok((connector, "`--harness`"));
    }
    let home = &options.home;
    let by_env: Vec<Connector> = CONNECTORS
        .into_iter()
        .filter(|c| c.env_prefix().is_some())
        .filter(|c| home.join(format!("dev/wn-{}.env", c.name())).is_file())
        .collect();
    if let [one] = by_env.as_slice() {
        return Ok((*one, "the harness's settings in the home"));
    }
    let by_service: Vec<Connector> = CONNECTORS
        .into_iter()
        .filter(|c| c.env_prefix().is_some())
        .filter(|c| services.iter().any(|s| runs_harness(s, *c)))
        .collect();
    if let [one] = by_service.as_slice() {
        return Ok((*one, "the harness's service"));
    }
    if let Some(c) = CONNECTORS.into_iter().find(|c| c.label() == label) {
        return Ok((c, "the account's label"));
    }
    let folder = home.file_name().map(|f| f.to_string_lossy().into_owned());
    if let Some(c) = CONNECTORS
        .into_iter()
        .find(|c| Some(c.folder()) == folder.as_deref())
    {
        return Ok((c, "the home's folder name"));
    }
    Err("which connector this home belongs to could not be told; name it with `--harness`".into())
}

fn runs_harness(service: &Service, connector: Connector) -> bool {
    service.role == Role::Harness
        && service.program().as_deref() == Some(format!("wn-{}", connector.name()).as_str())
}

/// The invite policy and the welcomers, read as `wn-agent` reads them.
fn read_allowlist(
    home: &Path,
    agent: &PubKey,
    not_mapped: &mut Vec<String>,
) -> (InvitePolicy, BTreeSet<PubKey>) {
    let path = home
        .join("dev/agent-allowlist")
        .join(format!("{}.json", agent.as_str()));
    let record = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<AllowlistRecord>(&bytes).ok(),
        Err(_) => {
            not_mapped.push("the home has no invite allow-list, so nobody could invite".into());
            return (InvitePolicy::Allowlist, BTreeSet::new());
        }
    };
    // wn-agent reads a damaged record, or one for another account, as an empty list.
    let Some(record) = record.filter(|r| r.account_id_hex == agent.as_str()) else {
        not_mapped.push(
            "the invite allow-list is damaged, so wn-agent let nobody invite, and nor does the \
             import"
                .into(),
        );
        return (InvitePolicy::Allowlist, BTreeSet::new());
    };
    // wn-agent compares each entry with the welcomer's key in lowercase hex, so an entry in any
    // other form, such as an npub, never let anyone in.
    let mut people = BTreeSet::new();
    let mut unmatched = 0;
    for entry in &record.welcomer_account_ids_hex {
        match parse_key(entry) {
            Some(key) if key.as_str() == entry => {
                people.insert(key);
            }
            _ => unmatched += 1,
        }
    }
    if unmatched > 0 {
        not_mapped.push(format!(
            "{unmatched} entries of the invite allow-list are not keys in lowercase hex, so \
             wn-agent never matched them, and they were left out"
        ));
    }
    (record.invite_policy, people)
}

fn parse_key(value: &str) -> Option<PubKey> {
    AccountHome::account_id_for_public_key(value.trim())
        .ok()
        .map(PubKey)
}

/// A key as the old harnesses and the OpenClaw plugin take one: 64 hex digits, in either case.
fn strict_hex(value: &str) -> Option<PubKey> {
    let value = value.trim().to_ascii_lowercase();
    (value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| parse_key(&value))
        .flatten()
}

fn csv(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect()
}

/// A terminal harness's own settings, as its service ran it, or its env file in the home when
/// no service runs it.
fn harness_env(connector: Connector, home: &Path, services: &[Service]) -> Vec<(String, String)> {
    if connector.env_prefix().is_none() {
        return Vec::new();
    }
    if let Some(service) = services.iter().find(|s| runs_harness(s, connector)) {
        return service.env.clone();
    }
    let file = home.join(format!("dev/wn-{}.env", connector.name()));
    std::fs::read_to_string(file)
        .map(|text| env_file(&text))
        .unwrap_or_default()
}

fn lookup<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Reads `KEY=value` lines as the installers and Hermes write them, values quoted or not.
pub fn env_file(text: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = match value.strip_prefix("$'").and_then(|v| v.strip_suffix('\'')) {
            Some(inner) => inner.replace("\\'", "'").replace("\\\\", "\\"),
            None => services::words(value).join(" "),
        };
        vars.push((key.trim().to_string(), value));
    }
    vars
}

/// The terminal harness's list, parsed as it parses it: every entry 64 hex digits, at least
/// one, or the harness does not start and nobody may write to it.
fn harness_senders(raw: Option<&str>) -> Result<BTreeSet<PubKey>, &'static str> {
    let raw = raw.ok_or("names no senders")?;
    let mut people = BTreeSet::new();
    for entry in raw.split(',').filter(|e| !e.trim().is_empty()) {
        people.insert(strict_hex(entry).ok_or("holds an entry that is not 64 hex digits")?);
    }
    if people.is_empty() {
        return Err("names no senders");
    }
    Ok(people)
}

/// OpenClaw's `senderPolicy`, parsed as the old plugin parses it: any fault denies everyone.
fn openclaw_policy(policy: &serde_json::Value) -> Result<Allowed, &'static str> {
    let Some(fields) = policy.as_object() else {
        return Err("is not an object");
    };
    if fields
        .keys()
        .any(|k| k != "allowedUsers" && k != "allowAll")
    {
        return Err("has a field the plugin does not know");
    }
    let allow_all = match fields.get("allowAll") {
        None => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return Err("has an `allowAll` that is not true or false"),
    };
    let mut people = BTreeSet::new();
    match fields.get("allowedUsers") {
        None => {}
        Some(serde_json::Value::Array(entries)) => {
            for entry in entries {
                let key = entry.as_str().and_then(strict_hex);
                people.insert(key.ok_or("lists an entry that is not 64 hex digits")?);
            }
        }
        Some(_) => return Err("has an `allowedUsers` that is not a list"),
    }
    if allow_all {
        Ok(Allowed::Everyone)
    } else if people.is_empty() {
        Err("lists nobody")
    } else {
        Ok(Allowed::People(people))
    }
}

/// Hermes's `.env` allow-list. Any entry that is not a key leaves it unclear what Hermes did.
fn hermes_policy(env: &[(String, String)]) -> Result<Allowed, &'static str> {
    let everyone =
        match lookup(env, "MARMOT_ALLOW_ALL_USERS").map(|v| v.trim().to_ascii_lowercase()) {
            None => false,
            Some(v) if ["1", "true", "yes", "on"].contains(&v.as_str()) => true,
            Some(v) if ["0", "false", "no", "off"].contains(&v.as_str()) => false,
            Some(_) => return Err("has a `MARMOT_ALLOW_ALL_USERS` that is not true or false"),
        };
    let mut people = BTreeSet::new();
    for entry in csv(lookup(env, "MARMOT_ALLOWED_USERS").unwrap_or_default()) {
        people.insert(parse_key(&entry).ok_or("lists an entry that is not a public key")?);
    }
    Ok(if everyone {
        Allowed::Everyone
    } else {
        Allowed::People(people)
    })
}

/// Who the old install let write to the agent. What cannot be read for certain allows nobody,
/// and names what to check (D-135).
#[expect(clippy::too_many_lines, reason = "#518: it goes with the import")]
fn read_senders(
    connector: Connector,
    home: &Path,
    agent: &PubKey,
    old_socket: &Path,
    places: &Places,
    services: &[Service],
    not_mapped: &mut Vec<String>,
) -> Senders {
    let mut allowed = Allowed::Everyone;
    let mut from = Vec::new();
    let mut review = Vec::new();
    let unclear = |why: String, not_mapped: &mut Vec<String>| {
        not_mapped.push(format!("{why}; only the owner may prompt now"));
        Allowed::nobody()
    };
    match connector {
        Connector::Custom => {
            allowed = unclear(
                "a custom client decided for itself who could prompt".into(),
                not_mapped,
            );
        }
        Connector::Hermes => {
            let config =
                std::fs::read_to_string(places.hermes_home.join("config.yaml")).unwrap_or_default();
            let env = std::fs::read_to_string(places.hermes_home.join(".env"))
                .map(|text| env_file(&text))
                .unwrap_or_default();
            let named = ["MARMOT_ALLOWED_USERS", "MARMOT_ALLOW_ALL_USERS"]
                .iter()
                .any(|k| lookup(&env, k).is_some());
            if ["allowed_users", "allow_all_users"]
                .iter()
                .any(|k| config.contains(k))
            {
                allowed = unclear(
                    "Hermes's config.yaml has an allow-list of its own, which Hermes combines \
                     with its `.env` in ways the import does not follow"
                        .into(),
                    not_mapped,
                );
            } else if !named {
                allowed = unclear(
                    "Hermes's allow-list was not found in its `.env`, and one set in its \
                     service's environment is not read"
                        .into(),
                    not_mapped,
                );
            } else {
                match hermes_policy(&env) {
                    Ok(policy) => {
                        allowed = policy;
                        from.push("Hermes's `.env`".into());
                    }
                    Err(why) => {
                        allowed = unclear(format!("Hermes's allow-list {why}"), not_mapped);
                    }
                }
            }
        }
        Connector::OpenClaw => {
            let config = std::fs::read_to_string(&places.openclaw_config)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
            let here = OpenClawHere {
                agent,
                socket: old_socket,
                user_home: &places.user_home,
            };
            match config.as_ref().map(|c| openclaw_account(c, &here)) {
                Some(Ok((setting, Some(policy)))) => match openclaw_policy(policy) {
                    Ok(policy) => {
                        allowed = policy;
                        from.push(format!("`{setting}.senderPolicy` in OpenClaw's settings"));
                    }
                    // OpenClaw fills a `${...}` reference in from its environment before the
                    // plugin reads the policy.
                    Err(_) if policy.to_string().contains("${") => {
                        allowed = unclear(
                            format!(
                                "OpenClaw's `{setting}.senderPolicy` uses a `${{...}}` reference, \
                                 which OpenClaw fills in from the gateway's environment"
                            ),
                            not_mapped,
                        );
                        review.push(openclaw_policy_line(&setting, policy));
                    }
                    Err(why) => {
                        allowed = unclear(
                            format!(
                                "OpenClaw's `{setting}.senderPolicy` {why}, so the old plugin let \
                                 nobody write"
                            ),
                            not_mapped,
                        );
                    }
                },
                Some(Ok((setting, None))) => {
                    allowed = unclear(
                        format!(
                            "OpenClaw's account on this home, `{setting}`, has no sender policy \
                             of its own, so the old plugin took `MARMOT_ALLOWED_USERS` from the \
                             gateway's environment, which is not read{}",
                            if setting == "channels.marmot" {
                                ""
                            } else {
                                "; a policy at the channel's root applies to no named account"
                            }
                        ),
                        not_mapped,
                    );
                    review.push(OPENCLAW_GATEWAY_POLICY.into());
                }
                Some(Err(OpenClawUnclear { why, review: check })) => {
                    allowed = unclear(
                        format!("{why}, so which sender policy applied is not clear"),
                        not_mapped,
                    );
                    review = check;
                }
                None => {
                    allowed = unclear(
                        "OpenClaw's settings were not found or are not plain JSON, and \
                         `MARMOT_ALLOWED_USERS` in the gateway's environment is not read"
                            .into(),
                        not_mapped,
                    );
                }
            }
        }
        terminal => {
            let prefix = terminal.env_prefix().unwrap_or_default();
            let name = format!("{prefix}_ALLOWED_SENDERS_HEX");
            let legacy = (terminal == Connector::OpenCode).then_some("WN_OPENCODE_ADMIN_HEX");
            let read = |env: &[(String, String)]| {
                harness_senders(lookup(env, &name).or_else(|| legacy.and_then(|l| lookup(env, l))))
            };
            // Every place the harness's settings are kept: each service that runs it, as it
            // ran, and the env file in the home. Only who all of them allow is kept.
            let mut sources: Vec<(String, Result<BTreeSet<PubKey>, &'static str>)> = Vec::new();
            // A service whose environment could not be read in full has stopped the plan; one
            // whose environment file sets the list unsurely lets only the owner prompt.
            for service in services.iter().filter(|s| runs_harness(s, terminal)) {
                let unsure = service.unsure.iter().find(|u| {
                    u.name == name
                        || (Some(u.name.as_str()) == legacy && service.env(&name).is_none())
                });
                if let Some(u) = unsure {
                    allowed = unclear(
                        format!(
                            "`{}` in the service {}'s environment file {} is written in a way \
                             systemd reads otherwise by version",
                            u.name, service.name, u.file
                        ),
                        not_mapped,
                    );
                    review.push(format!(
                        "`{}` in {}, which the service {} read: `{}`",
                        u.name,
                        u.file,
                        service.name,
                        u.written.trim()
                    ));
                    continue;
                }
                sources.push((format!("the service {}", service.name), read(&service.env)));
            }
            let file = home.join(format!("dev/wn-{}.env", terminal.name()));
            if let Ok(text) = std::fs::read_to_string(&file) {
                sources.push(("the harness's env file".into(), read(&env_file(&text))));
            }
            if sources.is_empty() && review.is_empty() {
                allowed = unclear(
                    "the harness's list of senders was not found".into(),
                    not_mapped,
                );
            }
            for (place, read) in sources {
                match read {
                    Ok(people) => {
                        allowed = allowed.and(&Allowed::People(people));
                        from.push(format!("`{name}` in {place}"));
                    }
                    Err(why) => {
                        allowed = unclear(
                            format!("`{name}` in {place} {why}, so the harness could not start"),
                            not_mapped,
                        );
                    }
                }
            }
            if from.len() > 1 {
                not_mapped.push(
                    "the harness's list of senders is kept in several places; only the people on \
                     all of them may prompt"
                        .into(),
                );
            }
        }
    }
    if allowed == Allowed::nobody() {
        from.clear();
    }
    Senders {
        allowed,
        from,
        review,
    }
}

/// What tells OpenClaw's account for this home: the agent, and the old connector's socket.
struct OpenClawHere<'a> {
    agent: &'a PubKey,
    socket: &'a Path,
    /// What `~` stands for, as the plugin expands it.
    user_home: &'a Path,
}

/// Why OpenClaw's account on this home is not certain, and each old setting that may have
/// applied on it, with its value, to check by hand (D-135).
struct OpenClawUnclear {
    why: String,
    review: Vec<String>,
}

/// What the import names when an account took its sender policy from the gateway.
const OPENCLAW_GATEWAY_POLICY: &str = "`MARMOT_ALLOWED_USERS` and `MARMOT_ALLOW_ALL_USERS` in the \
     OpenClaw gateway's environment, which the import does not read";

/// Which of OpenClaw's Marmot accounts ran on this home, as MDK's plugin picks its settings:
/// with `accounts`, each named account runs on its own settings and nothing at the channel's
/// root; without, the root is the one account. An account is on this home when its
/// `socketPath` is the old connector's socket and its `accountIdHex`, if any, is the agent's.
///
/// Only literal settings tell (D-135). An account whose socket or identity uses a `${...}`
/// reference, which OpenClaw fills in from its environment, names no socket, so took it from
/// the gateway's environment, names one relative to where the gateway ran, or whose socket is
/// not certainly another place than this home's ([`same_place_now`]), may be on this home. So
/// may every account when the settings include another file with `$include`. Only one account
/// certainly on this home, and none that may be, gives that account's setting and its own
/// sender policy, if it has one.
#[expect(clippy::too_many_lines, reason = "#518: it goes with the import")]
fn openclaw_account<'a>(
    config: &'a serde_json::Value,
    here: &OpenClawHere,
) -> Result<(String, Option<&'a serde_json::Value>), OpenClawUnclear> {
    let unclear = |why: String| OpenClawUnclear {
        why,
        review: Vec::new(),
    };
    let Some(marmot) = config.pointer("/channels/marmot") else {
        return Err(unclear(
            "OpenClaw's Marmot channel was not found in its settings".into(),
        ));
    };
    let Some(root) = marmot.as_object() else {
        return Err(unclear(
            "OpenClaw's Marmot channel settings are not an object".into(),
        ));
    };
    let accounts: Vec<(String, &serde_json::Value)> = match root.get("accounts") {
        // The plugin takes any value JavaScript counts as true as naming accounts.
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => {
            vec![("channels.marmot".into(), marmot)]
        }
        Some(serde_json::Value::Object(named)) => named
            .iter()
            .map(|(id, cfg)| (format!("channels.marmot.accounts.{id}"), cfg))
            .collect(),
        Some(_) => {
            return Err(unclear(
                "OpenClaw's Marmot `accounts` is not an object".into(),
            ));
        }
    };
    // Settings from another file could name or change any account.
    let included = ["", "/channels"]
        .iter()
        .any(|at| config.pointer(at).and_then(|v| v.get("$include")).is_some())
        || includes(marmot);
    // Each account certainly or maybe on this home, with why it is not certain.
    let mut on_home: Vec<(String, Option<&serde_json::Value>, Option<String>)> = Vec::new();
    for (setting, cfg) in accounts {
        let Some(fields) = cfg.as_object() else {
            on_home.push((setting, None, Some("is not an object".into())));
            continue;
        };
        let mut maybe = included.then(|| {
            "is in settings that include another file with `$include`, which the import does \
             not follow"
                .to_string()
        });
        let text = |key: &str| fields.get(key).map(|v| v.as_str().map(str::trim));
        match text("accountIdHex") {
            None | Some(Some("")) => {}
            Some(Some(id)) if id.contains("${") => {
                maybe.get_or_insert_with(|| {
                    "takes its `accountIdHex` from the gateway's environment".into()
                });
            }
            Some(Some(id)) => {
                let id = id.to_ascii_lowercase();
                if id.strip_prefix("0x").unwrap_or(&id) != here.agent.as_str() {
                    continue;
                }
            }
            Some(None) => {
                maybe.get_or_insert_with(|| "has an `accountIdHex` that is not text".into());
            }
        }
        match text("socketPath") {
            None | Some(Some("")) => {
                maybe.get_or_insert_with(|| {
                    "names no `socketPath`, so took its socket from the gateway's environment"
                        .into()
                });
            }
            Some(Some(path)) if path.contains("${") => {
                maybe.get_or_insert_with(|| {
                    "takes its `socketPath` from the gateway's environment".into()
                });
            }
            Some(Some(path)) => {
                // As the plugin's `expandHome`: `~` alone, or `~/` joined by string.
                let path = if path == "~" {
                    here.user_home.to_path_buf()
                } else if let Some(rest) = path.strip_prefix("~/") {
                    let mut joined = here.user_home.as_os_str().to_owned();
                    joined.push("/");
                    joined.push(rest);
                    PathBuf::from(joined)
                } else {
                    PathBuf::from(path)
                };
                match same_place_now(&path, here.socket) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => {
                        maybe.get_or_insert_with(|| {
                            "names a `socketPath` that may be this home's socket".into()
                        });
                    }
                }
            }
            Some(None) => {
                maybe.get_or_insert_with(|| "has a `socketPath` that is not text".into());
            }
        }
        on_home.push((setting, cfg.get("senderPolicy"), maybe));
    }
    let maybe = on_home
        .iter()
        .find_map(|(s, _, why)| Some((s, why.as_ref()?)));
    let why = match (maybe, on_home.as_slice()) {
        (None, [(setting, policy, _)]) => return Ok((setting.clone(), *policy)),
        (None, []) => {
            "no account of OpenClaw's Marmot channel names this home's socket and identity"
                .to_string()
        }
        (None, _) => format!(
            "{} accounts of OpenClaw's Marmot channel name this home's socket",
            on_home.len()
        ),
        (Some((setting, why)), _) => {
            format!("OpenClaw's account `{setting}` {why}, so it may have run on this home")
        }
    };
    let mut review: Vec<String> = on_home
        .iter()
        .filter_map(|(setting, policy, _)| Some(openclaw_policy_line(setting, (*policy)?)))
        .collect();
    if on_home.iter().any(|(_, policy, _)| policy.is_none()) {
        review.push(OPENCLAW_GATEWAY_POLICY.into());
    }
    Err(OpenClawUnclear { why, review })
}

/// Whether `value` has an `$include` anywhere in it.
fn includes(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => {
            fields.contains_key("$include") || fields.values().any(includes)
        }
        serde_json::Value::Array(items) => items.iter().any(includes),
        _ => false,
    }
}

/// An OpenClaw sender policy, with its old value, to check.
fn openclaw_policy_line(setting: &str, policy: &serde_json::Value) -> String {
    format!("`{setting}.senderPolicy` in OpenClaw's settings: `{policy}`")
}

/// Whether two absolute paths are certainly the same place now (`Some(true)`), certainly not
/// (`Some(false)`), or not known (`None`). Paths written alike are the same. Otherwise each is
/// resolved as the file system finds it: the file itself where it is there and not a broken
/// link, else its folder. A path whose folder is not there is not the same place as one whose
/// folder is; anything else not resolved is not known. `..` is never taken off by hand, as a
/// link before it leads elsewhere.
fn same_place_now(a: &Path, b: &Path) -> Option<bool> {
    if a == b {
        return Some(true);
    }
    if !a.is_absolute() || !b.is_absolute() {
        return None;
    }
    // `Err(true)` when the folder is certainly not there.
    let resolve = |p: &Path| -> Result<PathBuf, bool> {
        match std::fs::symlink_metadata(p) {
            Ok(_) => std::fs::canonicalize(p).map_err(|_| false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(folder), Some(name)) = (p.parent(), p.file_name()) else {
                    return Err(false);
                };
                match std::fs::canonicalize(folder) {
                    Ok(folder) => Ok(folder.join(name)),
                    Err(e) => Err(e.kind() == std::io::ErrorKind::NotFound),
                }
            }
            Err(_) => Err(false),
        }
    };
    match (resolve(a), resolve(b)) {
        (Ok(x), Ok(y)) => Some(x == y),
        (Err(true), Ok(_)) | (Ok(_), Err(true)) => Some(false),
        _ => None,
    }
}

fn approve_note(connector: Connector) -> &'static str {
    match connector {
        Connector::Hermes | Connector::OpenClaw => {
            "who may approve: the owner alone (D-010), where the old plugin let the people \
             allowed to write answer approvals; widen `approve` in the settings to keep that"
        }
        Connector::Custom => "who may approve: the owner alone (D-010)",
        _ => {
            "who may approve: the owner alone (D-010); the old harness could not be asked for \
             approval at all"
        }
    }
}

fn quote(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|i| quote(i)).collect();
    format!("[{}]", quoted.join(", "))
}

fn who(who: &Who) -> String {
    match who {
        Who::Owner => quote("owner"),
        Who::Everyone => quote("everyone"),
        Who::People(people) => {
            let people: Vec<String> = people.iter().map(|p| p.0.clone()).collect();
            format!("{{ people = {} }}", list(&people))
        }
    }
}

/// The harness's section of the settings.
fn section(
    connector: Connector,
    cwd: &str,
    env: &[(String, String)],
    mapped: &mut Vec<String>,
    not_mapped: &mut Vec<String>,
) -> String {
    let named = connector
        .env_prefix()
        .and_then(|prefix| lookup(env, &format!("{prefix}_BIN")))
        .filter(|p| !p.is_empty());
    let program = match (named, connector) {
        (None, _) => None,
        // The Claude Code driver takes no program: it runs the Claude Code its SDK brings. Even
        // plain `claude` is said, as the old connector looked it up on the service's `PATH`,
        // which may have found a pinned program or a wrapper.
        (Some(_), Connector::Claude) => {
            not_mapped.push(
                "the harness's program, `WN_CLAUDE_BIN`: the Claude Code driver runs the Claude \
                 Code that comes with it"
                    .into(),
            );
            None
        }
        (Some(p), _) if p == connector.program() => None,
        (Some(p), _) => {
            mapped.push("the harness's program".into());
            Some(p.to_string())
        }
    };
    let program = program.unwrap_or_else(|| connector.program().to_string());
    if let Some(profile) =
        lookup(env, "MARMOT_HARNESS_EXECUTION_PROFILE").filter(|p| !p.is_empty() && *p != "inherit")
    {
        not_mapped.push(format!(
            "the execution profile `{profile}`: the core uses the harness's own safe defaults \
             and asks in the chat, so set the harness section by hand to give it more"
        ));
    }
    if let Some(prefix) = connector.env_prefix() {
        let limits: Vec<&str> = [
            "TIMEOUT_SECS",
            "IDLE_TIMEOUT_SECS",
            "REQUEST_TIMEOUT_SECS",
            "MAX_REPLY_BYTES",
            "MAX_PENDING_PER_GROUP",
        ]
        .into_iter()
        .filter(|l| lookup(env, &format!("{prefix}_{l}")).is_some())
        .collect();
        if !limits.is_empty() {
            not_mapped.push(
                "the harness's time limits and reply limits: the core has no such settings".into(),
            );
        }
        not_mapped.push(format!(
            "the folder each chat chose with `/<path>`: each starts in the folder {} works in, and \
             can choose again in its session settings. It may choose a folder inside that one; \
             `folders` in the agent's settings allows others",
            connector.title()
        ));
    }
    match connector {
        Connector::Codex => {
            let mut text = "[codex]\n".to_string();
            if program != "codex" {
                text += &format!("program = {}\n", quote(&program));
            }
            text + &format!("cwd = {}\n", quote(cwd))
        }
        Connector::Pi => {
            let mut text = "[pi]\n".to_string();
            if program != "pi" {
                text += &format!("program = {}\n", quote(&program));
            }
            text + &format!("cwd = {}\n", quote(cwd))
        }
        Connector::OpenCode | Connector::Goose => {
            let command = vec![program, "acp".to_string()];
            format!(
                "[acp]\nname = {}\ncommand = {}\ncwd = {}\n",
                quote(connector.name()),
                list(&command),
                quote(cwd)
            )
        }
        Connector::Claude | Connector::Hermes | Connector::OpenClaw | Connector::Custom => {
            "[connector]\n".to_string()
        }
    }
}

/// The settings file's text.
fn settings_text(plan: &Plan, now: SystemTime) -> String {
    let invite: Vec<String> = plan.invite.iter().map(|p| p.0.clone()).collect();
    let mut text = format!(
        "# Imported by `marmot-agent import` from a {} install, at {}.\n\
         # The home before the import is backed up in {}.\n\
         home = {}\n\
         relays = {}\n\
         owner = {}\n\
         prompt = {}\n\
         approve = {}\n\
         invite = {}\n\
         # Only the folders the old connector let files be sent from; never the working folder.\n\
         files_from = {}\n",
        plan.connector.title(),
        backup::utc_stamp(now),
        plan.backup.display(),
        quote(&plan.home.to_string_lossy()),
        list(&plan.relays),
        quote(plan.owner.as_str()),
        who(&plan.prompt),
        who(&plan.approve),
        list(&invite),
        list(&plan.files_from),
    );
    if plan.allow_loopback_relays {
        text += "allow_loopback_relays = true\n";
    }
    text + "\n" + &plan.section
}

/// `text` as one word for a POSIX shell: as it is when that is safe, else in single quotes.
fn shell(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:=@%+,-".contains(&b));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn shell_path(path: &Path) -> String {
    shell(&path.to_string_lossy())
}

impl Plan {
    /// Prints what the import found and will do. Keys and relay addresses are counted, not
    /// shown; they are in the settings file. Only an old sender setting to check by hand is
    /// shown as it was written (D-135).
    pub fn print(&self, out: &mut dyn Write) -> std::io::Result<()> {
        writeln!(
            out,
            "A {} install, told by {}.",
            self.connector.title(),
            self.found_by
        )?;
        writeln!(
            out,
            "Its one identity and its home stay where they are: {}",
            self.home.display()
        )?;
        writeln!(out, "\nCarried over:")?;
        for line in &self.mapped {
            writeln!(out, "  - {line}")?;
        }
        writeln!(out, "\nNot carried over, or changed:")?;
        for line in &self.not_mapped {
            writeln!(out, "  - {line}")?;
        }
        if !self.review.is_empty() {
            writeln!(
                out,
                "\nOnly the owner may prompt now, as which of these the old install applied is not \
                 certain. Check them, and widen `prompt` in the settings by hand to keep one:"
            )?;
            for line in &self.review {
                writeln!(out, "  - {line}")?;
            }
        }
        writeln!(out, "\nThe import will:")?;
        if self.services.is_empty() {
            writeln!(
                out,
                "  - find no service of the old connector running on this home; if it runs some \
                 other way, stop it first"
            )?;
        }
        for service in &self.services {
            writeln!(
                out,
                "  - stop and disable {}, keeping its file {}",
                service.name,
                service.file.display()
            )?;
        }
        for service in &self.left_running {
            writeln!(out, "  - leave {} running, as asked", service.name)?;
        }
        writeln!(
            out,
            "  - take the home's runtime lease, and stop if anything else holds it"
        )?;
        writeln!(
            out,
            "  - back up the whole home to {}, owner-only, and check the copy",
            self.backup.display()
        )?;
        writeln!(out, "  - write the settings to {}", self.settings.display())?;
        if !self.earlier_backups.is_empty() || !self.unfinished_backups.is_empty() {
            writeln!(
                out,
                "\nEarlier imports left these backups. Each is a copy of the whole home, with the \
                 agent's keys. The import never deletes one, so remove those you no longer need:"
            )?;
            for backup in &self.earlier_backups {
                writeln!(out, "  - {}", backup.display())?;
            }
            for backup in &self.unfinished_backups {
                writeln!(out, "  - {}, which was not finished", backup.display())?;
            }
        }
        Ok(())
    }
}

/// Carries out the plan made from `options`: stops and disables the old services, takes the
/// home's runtime lease, reads the old install again and checks it still makes the same plan,
/// backs up the home and writes the settings, saying what it did as it goes. Stops at the first
/// step that fails, and says what was done.
#[expect(clippy::too_many_lines, reason = "#518: it goes with the import")]
pub fn carry_out(
    options: &Options,
    plan: &Plan,
    services: &mut dyn Services,
    out: &mut dyn Write,
) -> Result<(), String> {
    let say = |out: &mut dyn Write, line: String| {
        let _ = writeln!(out, "{line}");
    };
    let mut stopped = Vec::new();
    for service in &plan.services {
        if let Err(why) = services.stop_and_disable(service) {
            // It may be stopped or disabled in part, so it is started again with the rest.
            let mut touched = stopped.clone();
            touched.push(service);
            return Err(format!(
                "{} could not be stopped and disabled: {why}; it may be stopped or disabled in \
                 part. {}To run the old install again, {}. Nothing was copied or written",
                service.name,
                already(&stopped),
                start_again(touched)
            ));
        }
        say(
            out,
            format!(
                "Stopped and disabled {}; its file is kept: {}",
                service.name,
                service.file.display()
            ),
        );
        stopped.push(service);
    }
    // Held until the settings are written: nothing that takes the lease, wn-agent or the core,
    // can open the home meanwhile.
    let _lease = not_in_use(plan)
        .and_then(|()| {
            MarmotRootRuntimeLease::try_acquire(&plan.home)
                .map_err(|why| format!("the home's runtime lease could not be taken: {why}"))
        })
        .map_err(|why| {
            format!(
                "{why}. {}Nothing was copied or written",
                stopped_so_far(&stopped)
            )
        })?;
    // The old programs could change what they allow as they stop, such as the welcomers wn-agent
    // keeps in the home; read with them stopped and the home held, it must make the same plan.
    let again = read(options, services).map_err(|why| {
        format!(
            "read again with the old services stopped, the install does not make a plan: {why}. \
             {}Nothing was copied or written",
            stopped_so_far(&stopped)
        )
    })?;
    if again.settings_text != plan.settings_text || again.services != plan.services {
        return Err(format!(
            "the old install changed while its services stopped, so it no longer makes the plan \
             shown. {}Run the import again to see the plan it makes now; nothing was copied or \
             written",
            stopped_so_far(&stopped)
        ));
    }
    let copied = backup::take(&plan.home, &plan.backup).map_err(|failed| match failed {
        backup::Failed::NotMade(e) => format!(
            "the backup failed, and what was copied is removed: {e}. {}Nothing was written",
            stopped_so_far(&stopped)
        ),
        backup::Failed::Unconfirmed(e) => format!(
            "the backup is in place in {}, but whether it reached the disk could not be \
             confirmed ({e}). {}The settings were not written; run the import again, which \
             takes a new backup",
            plan.backup.display(),
            stopped_so_far(&stopped)
        ),
    })?;
    say(
        out,
        format!(
            "Backed up the home to {}: {} files, {} bytes, checked against the home",
            plan.backup.display(),
            copied.files,
            copied.bytes
        ),
    );
    backup::publish_file(&plan.settings, plan.settings_text.as_bytes()).map_err(|failed| {
        match failed {
            backup::Failed::NotMade(e) => format!(
                "the settings could not be written to {}: {e}. The backup is kept in {}. {}",
                plan.settings.display(),
                plan.backup.display(),
                stopped_so_far(&stopped)
            ),
            backup::Failed::Unconfirmed(e) => format!(
                "the settings are written to {}, but whether they reached the disk could not be \
                 confirmed ({}); run `sync` before starting the core. The backup is in {}",
                plan.settings.display(),
                e.kind(),
                plan.backup.display()
            ),
        }
    })?;
    say(
        out,
        format!("Wrote the settings to {}", plan.settings.display()),
    );
    say(
        out,
        "\nThe old agent is off, and the new one does not run yet. Next:".into(),
    );
    for (at, step) in plan.next.steps.iter().enumerate() {
        say(out, format!("\n{}. {}", at + 1, step.what));
        for command in &step.commands {
            say(out, format!("     {command}"));
        }
    }
    let settings = match &plan.next.moved {
        Some(to) => format!("{} after step 1", to.display()),
        None => plan.settings.display().to_string(),
    };
    say(
        out,
        format!(
            "\nTo go back to the old agent before the new one has started, delete the settings file, \
             which is {settings}, and {}.\nOnce the new one has started, going back takes more, and \
             is safe only if the agent has done nothing since: {PAGE}#going-back says how. The home as \
             it was is in {}.",
            start_again(plan.services.iter().collect()),
            plan.backup.display()
        ),
    );
    Ok(())
}

/// How to start the given services again, the connector first.
fn start_again(services: Vec<&Service>) -> String {
    let again: Vec<String> = services
        .iter()
        .rev()
        .map(|s| match s.manager {
            services::Manager::Systemd => {
                format!("`systemctl --user enable --now {}`", shell(&s.name))
            }
            services::Manager::Launchd => format!(
                "`launchctl enable gui/$(id -u)/{0}` and `launchctl bootstrap gui/$(id -u) {1}`",
                shell(&s.name),
                shell_path(&s.file)
            ),
        })
        .collect();
    if again.is_empty() {
        "start the old connector again".to_string()
    } else {
        format!("start the old services again: {}", again.join(", then "))
    }
}

/// The services already stopped and disabled, as a sentence; nothing when there are none.
fn already(stopped: &[&Service]) -> String {
    if stopped.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = stopped.iter().map(|s| s.name.as_str()).collect();
    format!("Already stopped and disabled: {}. ", names.join(", "))
}

fn stopped_so_far(stopped: &[&Service]) -> String {
    if stopped.is_empty() {
        return String::new();
    }
    format!(
        "{}To run the old install again, {}. ",
        already(stopped),
        start_again(stopped.to_vec())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home with identities made by `labels`, as `wn-agent`'s account creation makes them.
    fn home_with(root: &Path, folder: &str, labels: &[&str]) -> (PathBuf, Vec<String>) {
        let home = root.join(folder);
        std::fs::create_dir_all(&home).unwrap();
        let accounts = AccountHome::open(&home);
        let ids = labels
            .iter()
            .map(|l| accounts.create_account(l).unwrap().account_id_hex)
            .collect();
        (home, ids)
    }

    /// Public keys that are real points, from a scratch home.
    fn people(root: &Path, n: usize) -> Vec<String> {
        let labels: Vec<String> = (0..n).map(|i| format!("p{i}")).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        home_with(root, "people", &labels).1
    }

    fn options(root: &Path, home: &Path) -> Options {
        Options {
            home: home.to_path_buf(),
            harness: None,
            owner: None,
            cwd: None,
            settings: None,
            leave_running: Vec::new(),
            places: Places {
                user_home: root.to_path_buf(),
                systemd_units: root.join("units"),
                launch_agents: root.join("agents"),
                hermes_home: root.join(".hermes"),
                openclaw_config: root.join(".openclaw/openclaw.json"),
                installed: root.join("data/marmot-agent"),
                installers: root.join("release/install"),
            },
            now: SystemTime::UNIX_EPOCH,
        }
    }

    fn welcomers(home: &Path, agent: &str, policy: &str, people: &[String]) {
        let dir = home.join("dev/agent-allowlist");
        std::fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({
            "account_id_hex": agent,
            "invite_policy": policy,
            "welcomer_account_ids_hex": people,
        });
        std::fs::write(dir.join(format!("{agent}.json")), record.to_string()).unwrap();
    }

    /// The Codex harness's env file in the home, letting `senders` write.
    fn codex_env(home: &Path, senders: &[String]) {
        std::fs::create_dir_all(home.join("dev")).unwrap();
        std::fs::write(
            home.join("dev/wn-codex.env"),
            format!("WN_CODEX_ALLOWED_SENDERS_HEX={}\n", senders.join(",")),
        )
        .unwrap();
    }

    /// A unit in the test's systemd folder.
    fn unit(root: &Path, name: &str, text: &str) {
        let path = root.join("units").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The plan, with no systemd to ask: the units' files are read.
    fn plan(options: &Options) -> Result<Plan, String> {
        super::plan(options, &mut Noted(Vec::new()))
    }

    fn plan_err(options: &Options) -> String {
        plan(options).unwrap_err()
    }

    /// A home that a restore left in parts may lack the lists of who may invite and prompt, which are in `dev`, and
    /// that would count as nobody. So it is refused, for the plan and again once the import holds it.
    #[test]
    fn a_home_in_parts_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, people) = installed(root.path());
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people[0].clone());
        let whole = plan(&asked).unwrap();
        let aside = home.join(".marmot-agent-restore");
        std::fs::create_dir_all(aside.join("old")).unwrap();
        std::fs::create_dir(aside.join("rest")).unwrap();
        std::fs::rename(home.join("dev"), aside.join("rest/dev")).unwrap();

        let why = plan_err(&asked);
        assert!(why.contains(home::IN_PARTS), "{why}");
        let carried = carry_out(&asked, &whole, &mut Noted(Vec::new()), &mut Vec::new());
        let why = carried.unwrap_err();
        assert!(why.contains(home::IN_PARTS), "{why}");
        assert!(!whole.backup.exists() && !whole.settings.exists());
    }

    #[test]
    fn a_home_with_several_identities_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "codex", &["a", "b"]);
        let why = plan_err(&options(root.path(), &home));
        assert!(why.contains("2 identities"), "{why}");
        let (empty, _) = home_with(root.path(), "pi", &[]);
        assert!(plan(&options(root.path(), &empty)).is_err());
    }

    #[test]
    fn the_owner_is_the_one_person_who_could_invite_and_prompt() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 3);
        // p0 may invite and prompt, p1 may only invite, p2 may only prompt.
        welcomers(&home, &ids[0], "allowlist", &p[..2]);
        codex_env(&home, &[p[0].clone(), p[2].clone()]);
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.connector, Connector::Codex);
        assert_eq!(plan.owner.as_str(), p[0]);
        assert_eq!(plan.invite, [PubKey(p[1].clone())]);
        assert_eq!(plan.prompt, Who::People(vec![PubKey(p[2].clone())]));
        assert_eq!(plan.approve, Who::Owner);
        // No service: the relays wn-agent uses by default, and it is said.
        assert_eq!(plan.relays, DEFAULT_RELAYS);
        assert!(plan.not_mapped.iter().any(|l| l.contains("no service")));
        // No media folders: no files, and never the working folder.
        assert!(plan.files_from.is_empty());
        let config = Config::parse(&plan.settings_text).unwrap();
        assert!(config.file_folders().is_empty());
    }

    #[test]
    fn a_sole_welcomer_who_could_not_prompt_is_not_the_owner() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 2);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        codex_env(&home, &p[1..]);
        assert!(plan_err(&options(root.path(), &home)).contains("0 people"));

        // Named, the owner gains what the old install did not give them, and the plan says so.
        let mut named = options(root.path(), &home);
        named.owner = Some(marmot_app::npub_for_account_id(&p[0]).unwrap());
        let plan = plan(&named).unwrap();
        assert_eq!(plan.owner.as_str(), p[0]);
        assert_eq!(plan.prompt, Who::People(vec![PubKey(p[1].clone())]));
        assert!(plan.not_mapped.iter().any(|l| l.contains("may now prompt")));
    }

    #[test]
    fn under_deny_nobody_becomes_the_owner_unasked() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "deny", &[]);
        codex_env(&home, &p);
        assert!(plan_err(&options(root.path(), &home)).contains("--owner"));
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let plan = plan(&named).unwrap();
        assert!(plan.invite.is_empty());
        assert!(plan.not_mapped.iter().any(|l| l.contains("may now invite")));
    }

    #[test]
    fn one_key_in_hex_and_as_an_npub_is_one_person() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "hermes", &["hermes-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        let npub = marmot_app::npub_for_account_id(&p[0]).unwrap();
        std::fs::create_dir_all(root.path().join(".hermes")).unwrap();
        std::fs::write(
            root.path().join(".hermes/.env"),
            format!("MARMOT_ALLOWED_USERS={},{npub}\n", p[0]),
        )
        .unwrap();
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.owner.as_str(), p[0]);
        assert_eq!(plan.prompt, Who::Owner);
    }

    #[test]
    fn a_drop_in_that_narrows_the_senders_is_read() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 2);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        let h = home.display();
        // The unit lets both write; a drop-in and an environment file narrow it to p0.
        unit(
            root.path(),
            "wn-codex.service",
            &format!(
                "[Service]\nEnvironment=\"MARMOT_HOME={h}\"\n\
                 Environment=\"WN_CODEX_ALLOWED_SENDERS_HEX={},{}\"\nExecStart=/x/wn-codex\n",
                p[0], p[1]
            ),
        );
        std::fs::write(
            root.path().join("narrow.env"),
            format!("WN_CODEX_ALLOWED_SENDERS_HEX={}\n", p[0]),
        )
        .unwrap();
        unit(
            root.path(),
            "wn-codex.service.d/narrow.conf",
            "[Service]\nEnvironmentFile=%h/narrow.env\n",
        );
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.owner.as_str(), p[0]);
        assert_eq!(
            plan.prompt,
            Who::Owner,
            "only the owner, as the drop-in said"
        );

        // The env file in the home and the service disagree: only who both allow is kept.
        codex_env(&home, &p[1..]);
        assert!(plan_err(&options(root.path(), &home)).contains("0 people"));
    }

    #[test]
    fn a_harness_list_with_a_bad_entry_lets_nobody_write() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        // The old harness takes hex only, and refuses to start on anything else.
        let npub = marmot_app::npub_for_account_id(&p[0]).unwrap();
        codex_env(&home, &[p[0].clone(), npub]);
        assert!(plan_err(&options(root.path(), &home)).contains("--owner"));
    }

    #[test]
    fn hermes_lets_everyone_write_and_an_open_invite_policy_is_narrowed() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "hermes", &["hermes-agent"]);
        let p = people(root.path(), 2);
        welcomers(&home, &ids[0], "any_authenticated", &p[..1]);
        std::fs::create_dir_all(root.path().join(".hermes")).unwrap();
        std::fs::write(
            root.path().join(".hermes/.env"),
            format!(
                "OTHER=1\nexport MARMOT_ALLOWED_USERS=\"{}\"\nMARMOT_ALLOW_ALL_USERS=true\n",
                p[1]
            ),
        )
        .unwrap();
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let plan = plan(&named).unwrap();
        assert_eq!(plan.connector, Connector::Hermes);
        assert_eq!(plan.found_by, "the account's label");
        assert_eq!(plan.prompt, Who::Everyone);
        assert!(plan.invite.is_empty());
        assert!(
            plan.not_mapped
                .iter()
                .any(|l| l.contains("let anyone invite"))
        );
        assert!(plan.settings_text.ends_with("[connector]\n"));
        // Anyone could invite and write, so the owner is not clear unasked.
        assert!(plan_err(&options(root.path(), &home)).contains("anyone"));
    }

    #[test]
    fn openclaw_senders_are_read_as_the_old_plugin_reads_them() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "openclaw", &["some-label"]);
        let p = people(root.path(), 3);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        let socket = home.join("dev/wn-agent.sock");
        let write = |policy: serde_json::Value| {
            let config = serde_json::json!({ "channels": { "marmot": {
                "socketPath": socket, "senderPolicy": policy
            } } });
            std::fs::create_dir_all(root.path().join(".openclaw")).unwrap();
            std::fs::write(
                root.path().join(".openclaw/openclaw.json"),
                config.to_string(),
            )
            .unwrap();
        };
        write(serde_json::json!({ "allowedUsers": [p[0], p[1].to_uppercase(), p[2]] }));
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.connector, Connector::OpenClaw);
        assert_eq!(plan.found_by, "the home's folder name");
        assert_eq!(plan.owner.as_str(), p[0]);
        let mut others = vec![PubKey(p[1].clone()), PubKey(p[2].clone())];
        others.sort();
        assert_eq!(plan.prompt, Who::People(others));

        // The old plugin needs raw hex: an npub, even beside `allowAll`, voids the whole policy.
        let npub = marmot_app::npub_for_account_id(&p[2]).unwrap();
        write(serde_json::json!({ "allowedUsers": [p[0], npub], "allowAll": true }));
        assert!(plan_err(&options(root.path(), &home)).contains("--owner"));
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let voided = self::plan(&named).unwrap();
        assert_eq!(voided.prompt, Who::Owner);
        assert!(
            voided
                .not_mapped
                .iter()
                .any(|l| l.contains("let nobody write"))
        );
    }

    /// OpenClaw's settings, as `channels.marmot`.
    fn openclaw_settings(root: &Path, marmot: serde_json::Value) {
        std::fs::create_dir_all(root.join(".openclaw")).unwrap();
        std::fs::write(
            root.join(".openclaw/openclaw.json"),
            serde_json::json!({ "channels": { "marmot": marmot } }).to_string(),
        )
        .unwrap();
    }

    /// With named accounts, MDK's plugin runs each on its own settings, and a sender policy at
    /// the channel's root applies to none of them (#138). The import reads the policy of the
    /// one account on this home's socket, and where it cannot tell which, or that account has
    /// none of its own, lets only the owner prompt and names each policy to check.
    #[test]
    fn openclaw_reads_the_policy_of_the_account_on_this_home() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "openclaw", &["some-label"]);
        let p = people(root.path(), 3);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        std::fs::create_dir_all(home.join("dev")).unwrap();
        let socket = home.join("dev/wn-agent.sock");
        let wide = serde_json::json!({ "allowedUsers": [p[0], p[1], p[2]] });
        let main = serde_json::json!({ "allowedUsers": [p[0], p[1]] });
        openclaw_settings(
            root.path(),
            serde_json::json!({
                "senderPolicy": wide,
                "accounts": {
                    "other": { "socketPath": "/elsewhere/wn-agent.sock",
                               "senderPolicy": { "allowAll": true } },
                    "main": { "socketPath": "~/openclaw/dev/wn-agent.sock",
                              "accountIdHex": ids[0].to_uppercase(),
                              "senderPolicy": main },
                },
            }),
        );
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.owner.as_str(), p[0]);
        assert_eq!(plan.prompt, Who::People(vec![PubKey(p[1].clone())]));
        assert!(plan.review.is_empty(), "{:?}", plan.review);

        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let owner_only = |marmot: serde_json::Value, why: &str, settings: &[&str]| {
            openclaw_settings(root.path(), marmot.clone());
            let plan = self::plan(&named).unwrap();
            assert_eq!(plan.prompt, Who::Owner, "{marmot}");
            assert!(
                plan.not_mapped
                    .iter()
                    .any(|l| l.contains(why) && l.contains("only the owner may prompt now")),
                "{why}: {:?}",
                plan.not_mapped
            );
            // Only what could have applied on this home is named to check, each once.
            assert_eq!(
                plan.review.len(),
                settings.len(),
                "{marmot}: {:?}",
                plan.review
            );
            for setting in settings {
                assert!(
                    plan.review.iter().any(|l| l.contains(setting)),
                    "{setting}: {:?}",
                    plan.review
                );
                assert!(plan.next.steps.iter().any(|s| s.what.contains(setting)));
            }
            if settings.is_empty() {
                return;
            }
            // Each policy named is shown as it was, to widen `prompt` by hand.
            if settings.iter().any(|s| s.ends_with("senderPolicy`")) {
                assert!(
                    plan.review.iter().any(|l| l.contains(&p[0])),
                    "{:?}",
                    plan.review
                );
            }
            let mut printed = Vec::new();
            plan.print(&mut printed).unwrap();
            let printed = String::from_utf8(printed).unwrap();
            assert!(printed.contains(settings[0]), "{printed}");
        };
        let gateway = "`MARMOT_ALLOWED_USERS`";
        // The account on this home has no policy of its own: the gateway's environment
        // decided, never the root's, which is not named.
        owner_only(
            serde_json::json!({
                "senderPolicy": wide,
                "accounts": { "main": { "socketPath": socket } },
            }),
            "no sender policy of its own",
            &[gateway],
        );
        // Two accounts on this home.
        owner_only(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "socketPath": socket, "senderPolicy": wide },
            } }),
            "2 accounts",
            &[
                "`channels.marmot.accounts.a.senderPolicy`",
                "`channels.marmot.accounts.b.senderPolicy`",
            ],
        );
        // An account whose socket came from the gateway's environment may be on this home;
        // the root's policy applies to neither, and one elsewhere is not named.
        owner_only(
            serde_json::json!({
                "senderPolicy": wide,
                "accounts": {
                    "a": { "socketPath": socket, "senderPolicy": main },
                    "b": { "home": home, "senderPolicy": wide },
                    "c": { "socketPath": "/elsewhere/wn-agent.sock", "senderPolicy": wide },
                },
            }),
            "`socketPath`",
            &[
                "`channels.marmot.accounts.a.senderPolicy`",
                "`channels.marmot.accounts.b.senderPolicy`",
            ],
        );
        // No account on this home: the root's names another socket, or another identity, so
        // nothing that applied here is left to check.
        owner_only(
            serde_json::json!({ "socketPath": "/elsewhere/wn-agent.sock", "senderPolicy": main }),
            "no account",
            &[],
        );
        owner_only(
            serde_json::json!({ "socketPath": socket, "accountIdHex": p[2], "senderPolicy": main }),
            "no account",
            &[],
        );
    }

    /// The import takes OpenClaw's account on this home only from literal settings (D-135).
    /// A socket or identity OpenClaw fills in from its environment, settings it includes from
    /// another file, a socket relative to where the gateway ran, and a path whose place is not
    /// certain, may be this home's; then only the owner may prompt.
    #[test]
    fn openclaw_takes_the_account_on_this_home_only_from_literal_settings() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "openclaw", &["some-label"]);
        let p = people(root.path(), 3);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        std::fs::create_dir_all(home.join("dev")).unwrap();
        let socket = home.join("dev/wn-agent.sock");
        let wide = serde_json::json!({ "allowedUsers": [p[0], p[1], p[2]] });
        let main = serde_json::json!({ "allowedUsers": [p[0], p[1]] });
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let check = |marmot: serde_json::Value, prompt: Who, review: &[&str]| {
            openclaw_settings(root.path(), marmot.clone());
            let plan = self::plan(&named).unwrap();
            assert_eq!(plan.prompt, prompt, "{marmot}: {:?}", plan.not_mapped);
            assert_eq!(
                plan.review.len(),
                review.len(),
                "{marmot}: {:?}",
                plan.review
            );
            for setting in review {
                assert!(
                    plan.review.iter().any(|l| l.contains(setting)),
                    "{setting}: {:?}",
                    plan.review
                );
            }
        };
        let a = "`channels.marmot.accounts.a.senderPolicy`";
        let b = "`channels.marmot.accounts.b.senderPolicy`";
        let only_p1 = Who::People(vec![PubKey(p[1].clone())]);
        // Two accounts on the same socket, one written out and one from the environment.
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "socketPath": "${MARMOT_SOCKET}", "senderPolicy": wide },
            } }),
            Who::Owner,
            &[a, b],
        );
        // An identity from the environment, on this home's socket.
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "accountIdHex": "${MARMOT_ID}",
                       "senderPolicy": main },
            } }),
            Who::Owner,
            &[a],
        );
        // Settings included from another file may name any account.
        check(
            serde_json::json!({ "$include": "./more.json5", "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
            } }),
            Who::Owner,
            &[a],
        );
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "$include": "./b.json5", "senderPolicy": wide },
            } }),
            Who::Owner,
            &[a, b],
        );
        // A socket relative to where the gateway ran, or under another user's `~`.
        for relative in ["dev/wn-agent.sock", "~someone/dev/wn-agent.sock"] {
            check(
                serde_json::json!({ "accounts": {
                    "a": { "socketPath": socket, "senderPolicy": main },
                    "b": { "socketPath": relative, "senderPolicy": wide },
                } }),
                Who::Owner,
                &[a, b],
            );
        }
        // `~//x` is the user's home followed by `/x`, as the plugin joins them, not `/x`.
        let doubled = format!("~/{}", socket.display());
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "socketPath": doubled, "senderPolicy": wide },
            } }),
            only_p1.clone(),
            &[],
        );
        check(
            serde_json::json!({ "socketPath": doubled, "senderPolicy": main }),
            Who::Owner,
            &[],
        );
        // `..` after a link goes up from where the link leads, not back to this home.
        let far = root.path().join("far");
        std::fs::create_dir_all(far.join("deep")).unwrap();
        std::fs::create_dir_all(far.join("dev")).unwrap();
        std::os::unix::fs::symlink(far.join("deep"), home.join("link")).unwrap();
        let linked = home.join("link/../dev/wn-agent.sock");
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "socketPath": linked, "senderPolicy": wide },
            } }),
            only_p1.clone(),
            &[],
        );
        // A link that does lead to this home's folder is this home's socket.
        std::os::unix::fs::symlink(home.join("dev"), root.path().join("to-dev")).unwrap();
        check(
            serde_json::json!({ "accounts": {
                "a": { "socketPath": socket, "senderPolicy": main },
                "b": { "socketPath": root.path().join("to-dev/wn-agent.sock"),
                       "senderPolicy": wide },
            } }),
            Who::Owner,
            &[a, b],
        );
        // A policy OpenClaw fills in from its environment is named to check.
        check(
            serde_json::json!({ "socketPath": socket,
                                "senderPolicy": { "allowedUsers": ["${OWNER}"] } }),
            Who::Owner,
            &["`channels.marmot.senderPolicy`"],
        );
    }

    /// A harness's unit with `vars.env` as its `EnvironmentFile=`, holding `text`, and its list
    /// in `Environment=` as `p0`.
    fn codex_unit_with_file(root: &Path, home: &Path, first: &str, text: &str) {
        let vars = root.join("vars.env");
        std::fs::write(&vars, text).unwrap();
        unit(
            root,
            "wn-codex.service",
            &format!(
                "[Service]\nEnvironment=MARMOT_HOME={}\nEnvironment=WN_CODEX_ALLOWED_SENDERS_HEX={first}\n\
                 EnvironmentFile={}\nExecStart=/x/wn-codex\n",
                home.display(),
                vars.display()
            ),
        );
    }

    /// A harness's list in a systemd `EnvironmentFile=` is read as systemd reads it, not as a
    /// shell would (#147); a line systemd reads otherwise by version lets only the owner prompt,
    /// naming the setting and the line to check.
    #[test]
    fn a_harness_list_in_an_environment_file_is_read_as_systemd_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 2);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let senders = "WN_CODEX_ALLOWED_SENDERS_HEX";
        let prompt = |text: String| {
            codex_unit_with_file(root.path(), &home, &p[0], &text);
            self::plan(&named).unwrap()
        };
        // A quoted value goes on over the line's end, so the list below is part of `FOO`.
        let plan = prompt(format!("FOO=\"x\n{senders}={},{}\"\n", p[0], p[1]));
        assert_eq!(plan.prompt, Who::Owner);
        // Quotes inside a bare value are kept, so the harness refused the list.
        let plan = prompt(format!("{senders}={},\"{}\"\n", p[0], p[1]));
        assert_eq!(plan.prompt, Who::Owner);
        assert!(
            plan.not_mapped
                .iter()
                .any(|l| l.contains("could not start"))
        );
        // A backslash at the end goes on to the next line.
        let plan = prompt(format!("{senders}={},\\\n{}\n", p[0], p[1]));
        assert_eq!(plan.prompt, Who::People(vec![PubKey(p[1].clone())]));
        assert!(plan.review.is_empty());
        // After a comment ending in a backslash, systemd before 254 read the next line as
        // comment too, and later ones as a setting.
        let plan = prompt(format!("# old \\\n{senders}={},{}\n", p[0], p[1]));
        assert_eq!(plan.prompt, Who::Owner);
        assert!(
            plan.not_mapped
                .iter()
                .any(|l| l.contains(senders) && l.contains("only the owner may prompt now")),
            "{:?}",
            plan.not_mapped
        );
        assert!(
            plan.review
                .iter()
                .any(|l| l.contains(senders) && l.contains(&p[1]) && l.contains("vars.env")),
            "{:?}",
            plan.review
        );
    }

    /// systemd refuses a whole environment file that holds a NUL, so the service ran without
    /// it, or did not start: how it ran is doubtful, and the plan stops rather than read the
    /// wider list in that file over the narrower one in the unit.
    #[test]
    fn an_environment_file_systemd_refuses_makes_the_service_doubtful() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 2);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        let mut named = options(root.path(), &home);
        named.owner = Some(p[0].clone());
        let text = format!(
            "WN_CODEX_ALLOWED_SENDERS_HEX={},{}\nOTHER=a\0b\n",
            p[0], p[1]
        );
        codex_unit_with_file(root.path(), &home, &p[0], &text);
        let why = plan_err(&named);
        assert!(
            why.contains("wn-codex.service") && why.contains("NUL"),
            "{why}"
        );
    }

    #[test]
    fn files_come_only_from_the_old_media_folders_away_from_the_home() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        codex_env(&home, &p);
        let out = root.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let h = home.display();
        let (r, o) = (root.path().display(), out.display());
        unit(
            root.path(),
            "wn-agent-codex.service",
            &format!(
                "[Service]\nExecStart=/x/wn-agent --home {h} --relay wss://a,wss://b \
                 --media-allowed-root {o} --media-allowed-root {r} --media-allowed-root {h}/dev \
                 --media-allowed-root rel\n"
            ),
        );
        let plan = plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.relays, ["wss://a", "wss://b"]);
        let out = std::fs::canonicalize(&out).unwrap();
        assert_eq!(plan.files_from, [out.to_string_lossy()]);
        assert!(
            plan.not_mapped
                .iter()
                .any(|l| l.starts_with("3 of the old"))
        );
        let config = Config::parse(&plan.settings_text).unwrap();
        assert_eq!(config.file_folders(), std::slice::from_ref(&out));

        // wn-agent takes `..` away by the words before it follows a link: `link/../out` is the
        // `out` beside the link, never one beside where the link leads, and `link/../codex/dev`
        // is inside the home wherever the link leads.
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("sub")).unwrap();
        std::fs::create_dir_all(elsewhere.join("out")).unwrap();
        std::fs::create_dir_all(elsewhere.join("codex/dev")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("sub"), root.path().join("link")).unwrap();
        std::fs::remove_dir_all(home.join("dev/agent-allowlist")).ok();
        welcomers(&home, &ids[0], "allowlist", &p);
        unit(
            root.path(),
            "wn-agent-codex.service",
            &format!(
                "[Service]\nExecStart=/x/wn-agent --home {h} --relay wss://a \
                 --media-allowed-root {r}/link/../out --media-allowed-root {r}/link/../codex/dev \
                 --media-allowed-root {r}/link/../missing\n"
            ),
        );
        let plan = self::plan(&options(root.path(), &home)).unwrap();
        assert_eq!(plan.files_from, [out.to_string_lossy()]);
        assert!(
            plan.not_mapped
                .iter()
                .any(|l| l.starts_with("2 of the old"))
        );
    }

    /// A service of the old connector whose settings systemd fills in only as it starts it, or
    /// that cannot be read in full, stops the plan, saying what to do.
    #[test]
    fn a_doubtful_service_stops_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        codex_env(&home, &p);
        let h = home.display();
        for text in [
            format!("ExecStart=/x/wn-agent --home {h} --media-allowed-root ${{MEDIA}}"),
            "ExecStart=/x/wn-agent --home ${HOME_DIR}".to_string(),
            format!("Environment=MARMOT_HOME={h}\nEnvironmentFile=%h/*.env\nExecStart=/x/wn-codex"),
            format!(
                "Environment=MARMOT_HOME={h}\nEnvironmentFile=%h/gone.env\nExecStart=/x/wn-codex"
            ),
        ] {
            unit(root.path(), "wn-x.service", &format!("[Service]\n{text}\n"));
            let why = plan_err(&options(root.path(), &home));
            assert!(
                why.contains("wn-x.service") && why.contains("daemon-reload"),
                "{text}: {why}"
            );
        }
    }

    #[test]
    fn an_offline_connector_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        codex_env(&home, &p);
        let h = home.display();
        unit(
            root.path(),
            "wn-agent-codex.service",
            &format!("[Service]\nExecStart=/x/wn-agent --home {h} --no-default-relays\n"),
        );
        assert!(plan_err(&options(root.path(), &home)).contains("no relays"));
        // `MARMOT_RELAY`, the older name, still names relays.
        unit(
            root.path(),
            "wn-agent-codex.service",
            &format!(
                "[Service]\nEnvironment=MARMOT_RELAY=wss://old\n\
                 ExecStart=/x/wn-agent --home {h} --no-default-relays\n"
            ),
        );
        assert_eq!(
            plan(&options(root.path(), &home)).unwrap().relays,
            ["wss://old"]
        );
    }

    #[test]
    fn printed_commands_quote_their_paths() {
        assert_eq!(shell("/a/b-c_d.toml"), "/a/b-c_d.toml");
        assert_eq!(shell("/my agents/it's"), "'/my agents/it'\\''s'");
        assert_eq!(shell(""), "''");
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "my claude", &["claude-harness-agent"]);
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people(root.path(), 1).remove(0));
        asked.cwd = Some("/w $x".into());
        let next = commands(&plan(&asked).unwrap());
        let moved = format!("mv -i '{}/marmot-agent.toml' ", home.display());
        assert!(next[1].starts_with(&moved), "{next:?}");
        assert!(next[2].ends_with(" --cwd '/w $x'"), "{next:?}");
    }

    /// The commands of the steps after the import, in order.
    fn commands(plan: &Plan) -> Vec<String> {
        let steps = plan.next.steps.iter();
        steps.flat_map(|step| step.commands.clone()).collect()
    }

    /// The agent gets the installer's name for its harness, unless another agent here has it, whose
    /// settings the steps would write over; or the one whose folder `--settings` named.
    #[test]
    fn the_steps_give_the_agent_a_name_that_is_free() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people(root.path(), 1).remove(0));
        asked.cwd = Some("/work".into());
        let agents = root.path().join("data/marmot-agent/agents");
        for (name, holds) in [("codex", true), ("codex-2", false), ("My Codex", false)] {
            std::fs::create_dir_all(agents.join(name)).unwrap();
            if holds {
                std::fs::write(agents.join(name).join("settings.toml"), "").unwrap();
            }
        }
        let own = std::fs::canonicalize(&agents).unwrap().join("codex-2");
        let moved = |from: &Path| {
            vec![
                format!("mkdir -p {}", own.display()),
                format!("mv -i {} {}/settings.toml", shell_path(from), own.display()),
                "install/codex.sh --name codex-2".to_string(),
            ]
        };
        let from = home.join("marmot-agent.toml");
        assert_eq!(commands(&plan(&asked).unwrap()), moved(&from));
        asked.settings = Some(agents.join("codex-2/settings.toml"));
        let there = ["install/codex.sh --name codex-2"];
        assert_eq!(commands(&plan(&asked).unwrap()), there);
        // The installer does not take such a name.
        let from = agents.join("My Codex/settings.toml");
        asked.settings = Some(from.clone());
        assert_eq!(commands(&plan(&asked).unwrap()), moved(&from));
    }

    /// Two agents of one harness are given the same name when both are imported before the steps of
    /// either are done. Then the second does not get the place of the first, whose settings would be
    /// gone, and whose service would run the second.
    #[test]
    fn the_steps_do_not_replace_the_settings_of_an_agent_that_came_since() {
        let root = tempfile::tempdir().unwrap();
        let owner = people(root.path(), 1).remove(0);
        let plans = ["one", "two"].map(|name| {
            let (home, _) = home_with(root.path(), name, &["codex-harness-agent"]);
            let mut asked = options(root.path(), &home);
            asked.owner = Some(owner.clone());
            asked.cwd = Some("/work".into());
            plan(&asked).unwrap()
        });
        for plan in &plans {
            std::fs::write(&plan.settings, &plan.settings_text).unwrap();
            for command in &commands(plan)[..2] {
                // Nobody answers what it asks, which it takes for a no.
                let mut shell = std::process::Command::new("sh");
                shell.args(["-c", command]).output().unwrap();
            }
        }
        let [first, second] = &plans;
        let moved = first.next.moved.as_ref().unwrap();
        assert_eq!(Some(moved), second.next.moved.as_ref());
        assert_eq!(std::fs::read_to_string(moved).unwrap(), first.settings_text);
        let left = std::fs::read_to_string(&second.settings).unwrap();
        assert_eq!(left, second.settings_text);
    }

    /// The installer refuses a work folder that holds an agent's keys or lies among them, as the
    /// person's own folder does, which is the default. So the plan says so, while another can still
    /// be given, and the steps have it changed before the installer runs.
    #[test]
    fn the_steps_change_a_work_folder_the_installer_refuses() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people(root.path(), 1).remove(0));
        let under = |path: &str| Some(root.path().join(path).display().to_string());
        let backup = backup::place_for(&home, asked.now).display().to_string();
        for (cwd, refused) in [
            (None, true),
            (under("data/marmot-agent/agents/other"), true),
            (under("codex/work"), true),
            (under("link/work"), true),
            (under("new/../codex/work"), true),
            (Some(backup), true),
            (under("codex-work"), false),
        ] {
            asked.cwd = cwd.clone();
            for harness in ["codex", "claude"] {
                asked.harness = Some(harness.into());
                let plan = plan(&asked).unwrap();
                let said = plan
                    .not_mapped
                    .iter()
                    .any(|l| l.contains("installer refuses"));
                let mut steps = plan.next.steps.iter();
                let step = steps.find(|s| s.what.contains("change `cwd = "));
                assert_eq!(said, refused && harness == "codex", "{cwd:?}");
                assert_eq!(step.is_some(), said, "{cwd:?}");
                // Claude Code's installer is told the folder.
                let own = under("marmot-agent/claude-code");
                let told = if refused { &own } else { &cwd };
                let run = commands(&plan).pop().unwrap();
                match harness {
                    "claude" => {
                        assert!(run.ends_with(&format!(" --cwd {}", told.as_ref().unwrap())))
                    }
                    _ => assert_eq!(run, "install/codex.sh"),
                }
            }
        }
    }

    /// A gateway's installer puts the new plugin in, which the gateway loads when it starts again. A
    /// release's own installer is named by its whole path.
    #[test]
    fn the_steps_of_a_gateway_end_with_its_restart() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "hermes", &["hermes-agent"]);
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people(root.path(), 1).remove(0));
        let installers = root.path().join("release/install");
        std::fs::create_dir_all(&installers).unwrap();
        std::fs::write(installers.join("hermes.sh"), "").unwrap();
        for harness in ["hermes", "openclaw"] {
            asked.harness = Some(harness.into());
            let installer = match harness {
                "hermes" => installers.join("hermes.sh").display().to_string(),
                _ => "install/openclaw.sh".into(),
            };
            let steps = [
                format!("{installer} --replace-plugin"),
                format!("{harness} gateway restart"),
            ];
            assert_eq!(commands(&plan(&asked).unwrap())[2..], steps);
        }
    }

    #[test]
    fn a_service_that_is_not_the_old_connector_is_never_stopped_unasked() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let p = people(root.path(), 1);
        welcomers(&home, &ids[0], "allowlist", &p);
        codex_env(&home, &p);
        let h = home.display();
        unit(
            root.path(),
            "nightly-backup.service",
            &format!("[Service]\nExecStart=/usr/bin/restic backup --home {h}\n"),
        );
        unit(
            root.path(),
            "my-agent.service",
            &format!("[Service]\nExecStart=/opt/bin/wn-agent --home {h}\n"),
        );
        let why = plan_err(&options(root.path(), &home));
        assert!(why.contains("nightly-backup.service"), "{why}");
        let mut asked = options(root.path(), &home);
        asked.leave_running = vec!["nightly-backup.service".into()];
        let plan = plan(&asked).unwrap();
        let stopped: Vec<_> = plan.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            stopped,
            ["my-agent.service"],
            "a renamed unit of wn-agent is stopped"
        );
        assert_eq!(plan.left_running.len(), 1);
        asked.leave_running.push("nothing.service".into());
        assert!(plan_err(&asked).contains("names no other service"));
    }

    #[test]
    fn a_terminal_harness_becomes_its_section() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "elsewhere", &["x"]);
        let mut goose = options(root.path(), &home);
        goose.harness = Some("goose".into());
        goose.owner = Some(people(root.path(), 1).remove(0));
        goose.cwd = Some("/w".into());
        let plan = plan(&goose).unwrap();
        assert!(
            plan.settings_text.ends_with(
                "[acp]\nname = \"goose\"\ncommand = [\"goose\", \"acp\"]\ncwd = \"/w\"\n"
            ),
            "{}",
            plan.settings_text
        );
        let shown = format!("{plan:?}");
        assert!(
            !shown.contains(plan.owner.as_str()) && !shown.contains("/w"),
            "{shown}"
        );
        let mut unknown = options(root.path(), &home);
        unknown.owner = goose.owner.clone();
        assert!(plan_err(&unknown).contains("--harness"));
    }

    /// The settings name the harness's program only where its section has one: the Claude Code
    /// driver runs the Claude Code its SDK brings, so the old program is said not to carry over,
    /// even when it was plain `claude`, which the old connector looked up on the service's `PATH`
    /// and which may have been a pinned program or a wrapper there. Once, the plan said it had
    /// carried over for Claude Code too, and then said nothing for plain `claude`.
    #[test]
    fn the_harness_program_carries_over_only_where_the_section_has_one() {
        let root = tempfile::tempdir().unwrap();
        let owner = people(root.path(), 1).remove(0);
        // The harness, its `_BIN`, whether the settings name it, and whether the plan says it
        // does not carry over.
        for (harness, bin, carried, dropped) in [
            ("claude", "/opt/claude/bin/claude", false, true),
            ("claude", "claude", false, true),
            ("pi", "/opt/pi/bin/pi", true, false),
            ("pi", "pi", false, false),
            ("opencode", "/opt/opencode/bin/opencode", true, false),
        ] {
            let (home, ids) = home_with(root.path(), harness, &["x"]);
            welcomers(&home, &ids[0], "allowlist", std::slice::from_ref(&owner));
            let prefix = format!("WN_{}", harness.to_ascii_uppercase());
            std::fs::create_dir_all(home.join("dev")).unwrap();
            std::fs::write(
                home.join(format!("dev/wn-{harness}.env")),
                format!("{prefix}_ALLOWED_SENDERS_HEX={owner}\n{prefix}_BIN={bin}\n"),
            )
            .unwrap();
            let plan = plan(&options(root.path(), &home)).unwrap();
            let named = plan.settings_text.contains("/opt/");
            let mapped = plan.mapped.iter().any(|m| m == "the harness's program");
            let said = plan.not_mapped.iter().any(|m| m.contains("program"));
            assert_eq!(named, carried, "{harness} {bin}: {}", plan.settings_text);
            assert_eq!(mapped, carried, "{harness} {bin}: {:?}", plan.mapped);
            assert_eq!(said, dropped, "{harness} {bin}: {:?}", plan.not_mapped);
            std::fs::remove_dir_all(&home).unwrap();
        }
    }

    /// The services the tests stop: none really, each noted. There is no systemd to ask.
    struct Noted(Vec<String>);

    impl Services for Noted {
        fn stop_and_disable(&mut self, service: &Service) -> Result<(), String> {
            self.0.push(service.name.clone());
            Ok(())
        }

        fn systemd_unit(&mut self, _: &str) -> Option<Result<services::Loaded, String>> {
            None
        }
    }

    #[test]
    fn a_home_another_program_holds_is_not_copied() {
        let root = tempfile::tempdir().unwrap();
        let (home, _) = home_with(root.path(), "codex", &["codex-harness-agent"]);
        let mut asked = options(root.path(), &home);
        asked.owner = Some(people(root.path(), 1).remove(0));
        let plan = plan(&asked).unwrap();
        // Held as wn-agent or a core holds it, with no socket to find it by.
        let held = marmot_app::MarmotRootRuntimeLease::try_acquire(&home).unwrap();
        let why = carry_out(&asked, &plan, &mut Noted(Vec::new()), &mut Vec::new()).unwrap_err();
        assert!(why.contains("runtime lease"), "{why}");
        assert!(!plan.backup.exists() && !plan.settings.exists());
        assert!(backup::partials_of(&home).is_empty());

        drop(held);
        carry_out(&asked, &plan, &mut Noted(Vec::new()), &mut Vec::new()).unwrap();
        assert!(plan.backup.is_dir() && plan.settings.is_file());
        // Released once done, for the core.
        drop(marmot_app::MarmotRootRuntimeLease::try_acquire(&home).unwrap());
    }

    /// Stops services as told, and as the first one stops, changes what the install allows, as
    /// wn-agent could on its way down.
    struct Changing {
        stopped: Vec<String>,
        fail: Option<&'static str>,
        on_stop: Option<Box<dyn FnMut()>>,
    }

    impl Services for Changing {
        fn stop_and_disable(&mut self, service: &Service) -> Result<(), String> {
            if self.fail == Some(service.name.as_str()) {
                return Err("systemd does not report it stopped".into());
            }
            self.stopped.push(service.name.clone());
            if let Some(mut change) = self.on_stop.take() {
                change();
            }
            Ok(())
        }

        fn systemd_unit(&mut self, _: &str) -> Option<Result<services::Loaded, String>> {
            None
        }
    }

    /// A Codex install with both its services, for carrying out.
    fn installed(root: &Path) -> (PathBuf, Vec<String>, Vec<String>) {
        let (home, ids) = home_with(root, "codex", &["codex-harness-agent"]);
        let p = people(root, 2);
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        codex_env(&home, &p[..1]);
        let h = home.display();
        unit(
            root,
            "wn-agent-codex.service",
            &format!("[Service]\nExecStart=/x/wn-agent --home {h} --relay wss://a\n"),
        );
        unit(
            root,
            "wn-codex.service",
            &format!(
                "[Service]\nEnvironment=MARMOT_HOME={h}\n\
                 Environment=WN_CODEX_ALLOWED_SENDERS_HEX={}\nExecStart=/x/wn-codex\n",
                p[0]
            ),
        );
        (home, ids, p)
    }

    #[test]
    fn an_install_that_changes_as_it_stops_is_not_carried_out() {
        let root = tempfile::tempdir().unwrap();
        let (home, ids, p) = installed(root.path());
        let asked = options(root.path(), &home);
        let plan = plan(&asked).unwrap();
        let (home2, agent, person) = (home.clone(), ids[0].clone(), p[1].clone());
        let mut services = Changing {
            stopped: Vec::new(),
            fail: None,
            on_stop: Some(Box::new(move || {
                welcomers(&home2, &agent, "allowlist", std::slice::from_ref(&person));
            })),
        };
        let why = carry_out(&asked, &plan, &mut services, &mut Vec::new()).unwrap_err();
        assert!(why.contains("enable --now wn-agent-codex.service"), "{why}");
        assert!(why.contains("Nothing was copied"), "{why}");
        assert!(!plan.backup.exists() && !plan.settings.exists());

        // Unchanged, it goes ahead.
        welcomers(&home, &ids[0], "allowlist", &p[..1]);
        let mut services = Changing {
            stopped: Vec::new(),
            fail: None,
            on_stop: None,
        };
        carry_out(&asked, &plan, &mut services, &mut Vec::new()).unwrap();
        assert!(plan.settings.is_file());
    }

    /// A service that may be stopped or disabled in part is started again with the rest.
    #[test]
    fn a_service_that_fails_to_stop_is_in_the_restart_steps() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, _) = installed(root.path());
        let asked = options(root.path(), &home);
        let plan = plan(&asked).unwrap();
        let mut services = Changing {
            stopped: Vec::new(),
            fail: Some("wn-agent-codex.service"),
            on_stop: None,
        };
        let why = carry_out(&asked, &plan, &mut services, &mut Vec::new()).unwrap_err();
        assert!(
            why.contains(
                "`systemctl --user enable --now wn-agent-codex.service`, then \
                 `systemctl --user enable --now wn-codex.service`"
            ),
            "{why}"
        );
        assert!(
            why.contains("Already stopped and disabled: wn-codex.service"),
            "{why}"
        );
    }

    fn mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// What would keep the home from being copied, once the old agent is off, stops the plan and
    /// is named (#485).
    #[test]
    fn a_home_that_cannot_be_copied_stops_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, _) = installed(root.path());
        let asked = options(root.path(), &home);
        plan(&asked).unwrap();

        // A file with a hole in it, longer than the disk has room for.
        let disk = rustix::fs::statvfs(&home).unwrap();
        let file = home.join("big");
        let big = std::fs::File::create(&file).unwrap();
        big.set_len(disk.f_bavail * disk.f_frsize + (1 << 40))
            .unwrap();
        let why = plan_err(&asked);
        assert!(why.contains("MB free"), "{why}");
        std::fs::remove_file(&file).unwrap();

        // What another user's file in it, or a folder of another user's around it, comes to.
        let file = home.join("dev/theirs");
        std::fs::write(&file, b"").unwrap();
        mode(&file, 0o000);
        if std::fs::File::open(&file).is_ok() {
            return; // Run with powers that read anything, neither can be made.
        }
        let why = plan_err(&asked);
        let named = format!("{}: Permission denied", file.display());
        assert!(why.contains(&named), "{why}");
        std::fs::remove_file(&file).unwrap();

        mode(root.path(), 0o500);
        let why = plan_err(&asked);
        mode(root.path(), 0o700);
        let named = format!("the folder {} cannot be", root.path().display());
        assert!(why.contains(&named), "{why}");
        plan(&asked).unwrap();
    }

    /// So does a folder above the home that MDK, which takes the home's lease, cannot read, though
    /// the import could reach the home through it.
    #[test]
    fn a_home_that_mdk_cannot_reach_stops_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let above = root.path().join("above");
        let inside = above.join("inside");
        std::fs::create_dir_all(&inside).unwrap();
        let (home, _, _) = installed(&inside);
        let asked = options(&inside, &home);
        plan(&asked).unwrap();
        mode(&above, 0o300);
        if std::fs::read_dir(&above).is_ok() {
            return; // Run with powers that read anything, it cannot be made.
        }
        let why = plan_err(&asked);
        mode(&above, 0o700);
        let named = format!("{}: Permission denied", above.display());
        assert!(why.contains(&named), "{why}");
        assert!(why.contains("Nothing was changed"), "{why}");
    }

    /// So does what would keep the settings from being written: here a folder in the place of the
    /// file, and a file in the place of its folder.
    #[test]
    fn settings_that_cannot_be_written_stop_the_plan() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, _) = installed(root.path());
        std::fs::write(root.path().join("file"), b"").unwrap();
        for (settings, expected) in [
            ("agents/codex", "names a folder"),
            ("not/there/", "names a folder"),
            ("file/settings.toml", "file is not a folder"),
        ] {
            std::fs::create_dir_all(root.path().join("agents/codex")).unwrap();
            let mut asked = options(root.path(), &home);
            asked.settings = Some(root.path().join(settings));
            let why = plan_err(&asked);
            assert!(why.contains(expected), "{settings}: {why}");
        }
    }

    /// A step that fails all the same, with the old services stopped, says where and why (#485).
    #[test]
    fn a_step_that_fails_names_the_place_and_the_error() {
        // What happens as the services stop, given the root, and what must be said of it.
        type Change = fn(&Path);
        let cases: [(&str, Change, &str); 3] = [
            (
                "a home that is a link by then",
                |root| {
                    std::fs::rename(root.join("codex"), root.join("moved")).unwrap();
                    std::os::unix::fs::symlink("moved", root.join("codex")).unwrap();
                },
                "/codex: Not a directory",
            ),
            (
                "a file that cannot be read by then",
                |root| {
                    std::fs::write(root.join("codex/late"), b"").unwrap();
                    mode(&root.join("codex/late"), 0o000);
                },
                "/codex/late: Permission denied",
            ),
            (
                "a settings folder that is gone by then",
                |root| std::fs::remove_dir(root.join("agent")).unwrap(),
                "/agent: No such file or directory",
            ),
        ];
        for (name, change, expected) in cases {
            let root = tempfile::tempdir().unwrap();
            let (home, _, _) = installed(root.path());
            std::fs::create_dir(root.path().join("agent")).unwrap();
            let mut asked = options(root.path(), &home);
            asked.settings = Some(root.path().join("agent/settings.toml"));
            let plan = plan(&asked).unwrap();
            let folder = root.path().to_path_buf();
            let mut services = Changing {
                stopped: Vec::new(),
                fail: None,
                on_stop: Some(Box::new(move || change(&folder))),
            };
            let done = carry_out(&asked, &plan, &mut services, &mut Vec::new());
            if std::fs::File::open(home.join("late")).is_ok() {
                continue; // Run with powers that read anything, that one cannot be made.
            }
            let why = done.unwrap_err();
            assert!(why.contains(expected), "{name}: {why}");
        }
    }

    /// With no `wn-agent` service to stop, whatever holds the home would still hold it once the
    /// harness's service is stopped, so the plan stops there (#485). While there is one, that is
    /// what holds the home, as it does whenever the old agent runs.
    #[test]
    fn a_home_in_use_stops_the_plan_unless_the_import_stops_its_user() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, _) = installed(root.path());
        let asked = options(root.path(), &home);
        let held = MarmotRootRuntimeLease::try_acquire(&home).unwrap();
        let socket = home.join("dev/wn-agent.sock");
        let served = std::os::unix::net::UnixListener::bind(socket).unwrap();
        assert_eq!(plan(&asked).unwrap().services.len(), 2);

        // Taking the lease would set its lock file's permissions; the plan only looks.
        let lock = home.join(MARMOT_ROOT_RUNTIME_LOCK_FILE);
        mode(&lock, 0o644);
        let before = std::fs::metadata(&lock).unwrap().permissions();
        std::fs::remove_file(root.path().join("units/wn-agent-codex.service")).unwrap();
        let why = plan_err(&asked);
        assert!(why.contains("holds the home's runtime lease"), "{why}");
        drop(held);
        let why = plan_err(&asked);
        assert!(why.contains("serves the old connector's socket"), "{why}");
        drop(served);
        assert_eq!(plan(&asked).unwrap().services.len(), 1);
        assert_eq!(std::fs::metadata(&lock).unwrap().permissions(), before);

        // MDK opens the lock file for writing, so one that cannot be written stops the plan too.
        mode(&lock, 0o400);
        if std::fs::File::options().write(true).open(&lock).is_err() {
            let why = plan_err(&asked);
            let named = format!("{}: Permission denied", lock.display());
            assert!(why.contains(&named), "{why}");
        }

        // Without a lock file nothing holds the home, and the plan makes none.
        std::fs::remove_file(&lock).unwrap();
        plan(&asked).unwrap();
        assert!(!lock.exists());
    }

    /// The backups that earlier imports of this home left are listed, as each holds the agent's
    /// keys, and nothing else beside the home is. The import removes none of them (#485).
    #[test]
    fn backups_of_earlier_imports_are_listed_and_kept() {
        let root = tempfile::tempdir().unwrap();
        let (home, _, _) = installed(root.path());
        let asked = options(root.path(), &home);
        let printed = |plan: &Plan| {
            let mut out = Vec::new();
            plan.print(&mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert!(!printed(&plan(&asked).unwrap()).contains("Earlier imports"));

        let left = [
            "codex.backup-20261120T080000Z",
            "codex.backup-20261121T093000Z",
            ".codex.backup-20261119T070000Z.partial-7-1",
        ];
        let others = ["codex2.backup-20261120T080000Z", "codex.backup-of-mine"];
        for name in left.iter().chain(&others) {
            std::fs::create_dir(root.path().join(name)).unwrap();
        }
        let plan = plan(&asked).unwrap();
        let said = printed(&plan);
        let (_, listed) = said.split_once("Earlier imports left these").unwrap();
        assert!(listed.contains("the agent's keys"), "{listed}");
        let listed: Vec<&str> = listed.lines().filter(|l| l.starts_with("  - ")).collect();
        let at = |name: &str| format!("  - {}/{name}", root.path().display());
        assert_eq!(
            listed,
            [
                at(left[0]),
                at(left[1]),
                at(left[2]) + ", which was not finished"
            ]
        );
        carry_out(&asked, &plan, &mut Noted(Vec::new()), &mut Vec::new()).unwrap();
        for name in left {
            assert!(root.path().join(name).is_dir(), "{name}");
        }
    }

    #[test]
    fn env_files_are_read_as_written() {
        let vars = env_file("# c\nexport A=1\nB='two words'\nC=/a\\ b\nD=$'x\\'y'\n\nE=\"q\"\n");
        let get = |k: &str| lookup(&vars, k).map(String::from);
        assert_eq!(get("A").as_deref(), Some("1"));
        assert_eq!(get("B").as_deref(), Some("two words"));
        assert_eq!(get("C").as_deref(), Some("/a b"));
        assert_eq!(get("D").as_deref(), Some("x'y"));
        assert_eq!(get("E").as_deref(), Some("q"));
    }
}
