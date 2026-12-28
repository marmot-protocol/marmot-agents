//! What is left for the person to do once the import is done: the steps of `docs/move.md`, with this
//! install's paths filled in, which end with the agent running as a service.
//!
//! What they say of our installers is so in `install/lib.sh`: where one looks for an agent's
//! settings (`set_paths`), which names it takes (`parse_args`), and which work folders it refuses
//! (`check_cwd`). An installer that finds no settings where it looks makes a new agent, with an
//! identity of its own.

use super::{Connector, PAGE, Places, Plan, quote, shell, shell_path};
use std::path::{Component, Path, PathBuf};

/// What is left once the import is done.
#[derive(Default)]
pub struct Next {
    /// What to do, in order.
    pub steps: Vec<Step>,
    /// Where the first step moves the settings, if it does.
    pub moved: Option<PathBuf>,
}

/// One thing to do: in words, and then the commands that do it, if any does.
pub struct Step {
    pub what: String,
    /// Each a line for a shell, whole as it stands.
    pub commands: Vec<String>,
}

impl Connector {
    /// The name of our installer for it, `install/<name>.sh`, which is also the name it gives the
    /// agent. A custom client has none.
    fn installer(self) -> Option<&'static str> {
        match self {
            Self::Custom => None,
            Self::Claude => Some("claude-code"),
            other => Some(other.name()),
        }
    }

    /// Whether its settings name the folder the harness works in. For Claude Code the installer
    /// is told it, and a gateway has a folder of its own.
    fn settings_name_folder(self) -> bool {
        matches!(self, Self::Codex | Self::OpenCode | Self::Pi | Self::Goose)
    }
}

/// `path` with every link and `..` in it followed, and what is not there yet taken by its words, as
/// the installer has it (`canonical`).
fn resolved(path: &Path) -> PathBuf {
    let mut own = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            own.pop();
        } else {
            own.push(part);
            own = std::fs::canonicalize(&own).unwrap_or(own);
        }
    }
    own
}

/// Whether the installer refuses `cwd` as the folder the harness works in. The harness may read
/// anything there, so it must not be, hold or lie in a folder that holds an agent's keys.
fn refused(plan: &Plan, cwd: &str, places: &Places) -> bool {
    let cwd = resolved(Path::new(cwd));
    [&places.installed, &plan.home, &plan.backup]
        .into_iter()
        .map(|keys| resolved(keys))
        .any(|keys| cwd.starts_with(&keys) || keys.starts_with(&cwd))
}

/// What to say before the import of a folder in the settings that the installer refuses.
pub(super) fn refused_folder(plan: &Plan, cwd: &str, places: &Places) -> Option<String> {
    let named = plan.connector.settings_name_folder() && refused(plan, cwd, places);
    named.then(|| {
        format!(
            "the folder {} works in: the settings will say {cwd}, which the installer refuses, as the \
             agent's keys are in it. Give another with `--cwd`, or change it afterwards",
            plan.connector.title()
        )
    })
}

/// The agent's name, if `settings` is where the installer looks for the settings of one,
/// `<agents>/<name>/settings.toml`, and it takes the name.
fn given_name(settings: &Path, agents: &Path) -> Option<String> {
    let folder = settings.parent()?;
    let name = folder.file_name()?.to_str()?;
    let takes = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-';
    let given = settings.file_name()? == "settings.toml"
        && resolved(folder.parent()?) == resolved(agents)
        && name.bytes().all(takes)
        && !name.starts_with('-')
        && name.len() <= 40;
    given.then(|| name.to_string())
}

/// The installer's own name for the agent, or one like it where another agent has that name: its
/// settings would be written over.
fn free_name(installer: &str, agents: &Path) -> String {
    let taken = |name: &str| {
        std::fs::read_dir(agents.join(name)).is_ok_and(|mut held| held.next().is_some())
    };
    let mut name = installer.to_string();
    let mut nth = 2;
    while taken(&name) {
        name = format!("{installer}-{nth}");
        nth += 1;
    }
    name
}

/// What is left after the import that `plan` is for. `cwd` is the folder the harness works in, as
/// the person gave it or by default.
#[expect(clippy::too_many_lines, reason = "#518: it goes with the import")]
pub(super) fn after(plan: &Plan, cwd: &str, places: &Places) -> Next {
    let title = plan.connector.title();
    let Some(installer) = plan.connector.installer() else {
        let start = Step {
            what:
                "Start the agent. A custom client of wn-agent's socket does not work with it: it \
                   speaks another protocol, on another socket."
                    .into(),
            commands: vec![format!("marmot-agent run {}", shell_path(&plan.settings))],
        };
        return Next {
            steps: vec![start],
            moved: None,
        };
    };

    let mut steps = Vec::new();
    let agents = resolved(&places.installed).join("agents");
    let given = given_name(&plan.settings, &agents);
    let moves = given.is_none();
    let name = given.unwrap_or_else(|| free_name(installer, &agents));
    let folder = agents.join(&name);
    let settings = folder.join("settings.toml");
    if moves {
        steps.push(Step {
            what:
                "Put the settings where the installer looks for them. Without them it makes a new \
                   agent, which is in none of your chats. If `mv` asks whether to overwrite a \
                   file, answer no and stop: another agent has this name by now."
                    .into(),
            commands: vec![
                format!("mkdir -p {}", shell_path(&folder)),
                format!(
                    "mv -i {} {}",
                    shell_path(&plan.settings),
                    shell_path(&settings)
                ),
            ],
        });
    }

    let refused = refused(plan, cwd, places);
    // Where the installer lets a new agent work.
    let own = places.user_home.join("marmot-agent").join(&name);
    let own = own.to_string_lossy();
    if refused && plan.connector.settings_name_folder() {
        steps.push(Step {
            what: format!(
                "Choose the folder {title} works in. The installer refuses the one in the settings, as \
                 the agent's keys are in it. Open {} in an editor, and change `cwd = {}` to a folder of \
                 its own, such as `cwd = {}`. The installer makes the folder if it is not there.",
                settings.display(),
                quote(cwd),
                quote(&own)
            ),
            commands: Vec::new(),
        });
    }
    if !plan.review.is_empty() {
        steps.push(Step {
            what: format!(
                "Check who may prompt the agent. Only the owner may for now; to let others, widen \
                 `prompt` in {}. The old install had:\n   - {}",
                settings.display(),
                plan.review.join("\n   - ")
            ),
            commands: Vec::new(),
        });
    }

    let script = format!("{installer}.sh");
    let beside = places.installers.join(&script);
    let (mut what, mut run) = if beside.is_file() {
        ("Run the installer.".to_string(), shell_path(&beside))
    } else {
        let what = format!(
            "Run the installer, in the folder of an unpacked release ({PAGE}#steps says how to get \
             one)."
        );
        (what, format!("install/{script}"))
    };
    what += " It starts the agent as a service, with the identity and the chats it had.";
    if name != installer {
        run += &format!(" --name {name}");
    }
    let mut restart = None;
    match plan.connector {
        Connector::Claude => {
            run += &format!(" --cwd {}", shell(if refused { &own } else { cwd }));
            if refused {
                what += " Claude Code works in the folder after `--cwd`; name another there if you like.";
            }
        }
        Connector::Hermes | Connector::OpenClaw => {
            run += " --replace-plugin";
            what += &format!(" It also puts the new plugin in {title}, in place of the old one.");
            restart = Some(Step {
                what: format!("Restart {title}'s gateway, which then loads the new plugin."),
                commands: vec![format!("{} gateway restart", plan.connector.name())],
            });
        }
        _ => {}
    }
    steps.push(Step {
        what,
        commands: vec![run],
    });
    steps.extend(restart);
    Next {
        steps,
        moved: moves.then_some(settings),
    }
}
