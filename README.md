# marmot-agents

Talk to the coding agent on your own computer from your phone, your desktop or the web, in an end-to-end
encrypted chat.

You already run an agent harness: Claude Code, Codex, OpenCode, Goose, Pi, Hermes, OpenClaw, Cursor or
Antigravity. This project connects it to an end-to-end encrypted
[Marmot](https://github.com/marmot-protocol/marmot) group. From [White Noise](https://www.whitenoise.chat) on your
phone, your desktop or the web, you and the people you choose can give it work, see what it is doing, answer
what it asks, stop it, and change the settings its harness offers, such as its model or mode.

## What you get

- **Encrypted from your device to your machine.** Each chat with your agent is a Marmot group: end-to-end
  encrypted with MLS and carried by Nostr relays. The relays cannot read it; they see delivery metadata, such as
  when messages pass and roughly how big they are. Your model provider still sees what the agent sees, as it
  does now.
- **The work, not only the answer.** The agent sends its reasoning, tool calls, plans and notices to the chat as
  it works, each an item that updates in place. Your two-person chat with it gets all of it. A group gets its
  words, its turns, what it asks and its errors, unless you choose to send it more.
- **Approvals in the chat.** When your harness asks before it acts, the request comes to the chat with its
  choices, and you allow or deny it there. Pi never asks, and Goose asks only in its approve mode
  (`--goose-mode approve`).
- **Only you, until you say otherwise.** Only you, its owner, may give it work or approve what it does, until you
  change its settings.
- **Your harness, your sign-in, your machine.** The install script connects the harness you already have, with
  your own model and sign-in, and never installs one. The agent runs as a service of your own account.
- **One script per harness, with a checked download.** Each script fetches the core from the latest release and
  checks it against the release's `SHA256SUMS`. That catches a broken download, not a replaced one: releases are
  not signed yet. `--dry-run` shows every file and command first.
- **Other Marmot apps work too.** Your agent is a member of an ordinary Marmot group, so you can also talk to it
  from another [Marmot app](https://github.com/marmot-protocol/awesome-marmot). Its replies arrive there as plain
  chat messages, and you can write to it and use its harness's slash commands. Its activity, approvals,
  questions, Stop, settings and subagent threads need an app that supports agents, as White Noise does.

## Quick start

You need Linux (x86_64 or arm64) or a Mac with Apple silicon, your harness installed and signed in, and your
public key from White Noise.

**Have your agent install itself.** Paste White Noise's setup prompt into your agent, or ask it to follow
[`INSTALL.md`](INSTALL.md). The guide has it change nothing on your computer until you approve its plan.

**Or install by hand** with your harness's script, here Codex's:

```sh
git clone https://github.com/marmot-protocol/marmot-agents
cd marmot-agents
install/codex.sh --dry-run --owner <your public key, hex or npub>   # shows what it would do
install/codex.sh --owner <your public key, hex or npub>
```

The script prints the agent's public key. Invite that key to a chat in White Noise and send it a message; it
welcomes you once in your two-person chat. [Using your agent](docs/using.md) says what you can do from there.

## Supported harnesses

| Harness | How it connects | Install script |
| --- | --- | --- |
| Codex | Driver built into the core, over `codex app-server` | [`install/codex.sh`](install/codex.sh) |
| Claude Code | Connector over the core's local socket | [`install/claude-code.sh`](install/claude-code.sh) |
| OpenCode | Built-in ACP driver | [`install/opencode.sh`](install/opencode.sh) |
| Cursor | Built-in ACP driver | [`install/cursor.sh`](install/cursor.sh) |
| Antigravity | Built-in ACP driver | [`install/antigravity.sh`](install/antigravity.sh) |
| Goose | Built-in ACP driver | [`install/goose.sh`](install/goose.sh) |
| Pi | Driver built into the core, over `pi --mode rpc` | [`install/pi.sh`](install/pi.sh) |
| Hermes | Channel plugin inside the Hermes gateway | [`install/hermes.sh`](install/hermes.sh) |
| OpenClaw | Channel plugin inside the OpenClaw gateway | [`install/openclaw.sh`](install/openclaw.sh) |

Another harness that speaks ACP can be connected with `[acp]` settings
([Using another ACP harness](docs/design/drivers.md#using-another-acp-harness)).

## The idea in four sentences

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/overview-dark.svg">
  <img alt="People in a Marmot group reach agent harnesses through one core program. Codex, Pi and ACP harnesses, Cursor among them, use drivers built into the core. Claude Code, Hermes and OpenClaw connect as separate programs over a local socket." src="docs/images/overview-light.svg">
</picture>

1. Every harness is driven through its own richest interface, so nothing it can do is lost.
2. Each harness gets a small driver that translates its events into one shared set of Marmot events.
3. One core program handles everything that is the same for all harnesses: the Marmot account, who may talk to the
   agent, and which chat belongs to which session.
4. Harnesses that need another language connect to the core over a local socket, and so do Hermes and OpenClaw,
   messaging gateways in their own right, through a channel plugin that runs inside each.

## Installing an agent

To have your agent install itself, paste White Noise's setup prompt into it, or ask it to follow
[`INSTALL.md`](INSTALL.md). Once it runs, [Using your agent](docs/using.md) says how to work with it. To install
by hand, read on.

### Before you start

Each harness has an install script in [`install/`](install): `codex.sh`, `claude-code.sh`, `opencode.sh`,
`cursor.sh`, `antigravity.sh`, `goose.sh`, `pi.sh`, `openclaw.sh` and `hermes.sh`. They work the same on Linux,
on x86_64 or arm64, and on macOS with Apple silicon. Intel Macs are not supported: there is no release of the
core for them.

A script never installs the harness: it uses the one you already have, set up with your own model and sign-in.
Codex, Claude Code, OpenCode, Cursor, Antigravity (tested with `agy` 1.5.18, signed in with `agy acp --login` or
`agy`), Goose and Pi must be on your `PATH`; Hermes and OpenClaw installed, as `hermes` and `openclaw`. If one is
missing, the script says how to get it and stops. Claude Code must be signed in on your account (run `claude`,
then `/login`): an `ANTHROPIC_API_KEY` in your shell does not reach the service, and the script refuses to rely
on one.

### Running the script

From a checkout of this repository, or an unpacked release:

```sh
install/codex.sh --owner <your public key, hex or npub>
```

The script downloads `marmot-agent` from the latest
[release](https://github.com/marmot-protocol/marmot-agents/releases), for Linux on x86_64 or arm64 or macOS on
Apple silicon, and checks it against the release's `SHA256SUMS`. To build the core here instead, give
`--from-source`. That needs Rust, from [rustup](https://rustup.rs) (the pinned compiler installs itself on the
first build), and a C toolchain (on macOS, Xcode's command-line tools):

```sh
install/codex.sh --from-source --owner <your public key, hex or npub>
```

The first build takes a while. To try what comes next, give `--channel staging`: the script then takes the
newest release, stable or release candidate. A release candidate is cut from `master` after each nightly run
whose checks of the code pass. Every install on the machine stays on staging until one is given `--channel stable`. An account
home a release candidate has opened may be too new for an older release; the script then refuses to install that one.

The script makes the agent's identity and prints its public key, for you to invite it from White Noise, and runs
it as a service of your account: systemd `--user` on Linux, launchd on macOS.

### Who may use it, and what each chat sees

Only you may prompt it or approve what it does until you change its settings. Each chat's session item, sent as
soon as the agent joins, says who there may. In its settings, `label = "laptop"` names the install there and
`show_owner = true` names you, by key.

Its reasoning, tools, plans and notices go only to your two-person chat with it: a group gets its words, its
turns, what it asks and its errors, unless you list the group's id as `full_activity` in its settings, or set
`full_activity = "all"`. You can also set any chat, your two-person chat included, to everything or to the words
alone from the "Activity sent" setting on its session item. To find a group's id, stop the agent and run
`marmot-agent groups` on its settings, `~/.local/share/marmot-agent/agents/<harness>/settings.toml`: it prints,
to the terminal only, each group the agent is in, with its id, its name, whether it is your two-person chat and
whether `full_activity` lists it.

### Where it works, and what it may touch

The core runs the coding harnesses as you, in the work folder (`--cwd`), which must not hold the agents' folder.
Pi asks nobody before a tool runs, so it acts with your rights, as when you run it yourself; `pi.sh --container`
runs it in a throwaway container instead, for a boundary, and `goose.sh --container` does the same for Goose.
Goose runs in its own default mode, which asks nothing; `--goose-mode approve` makes it ask in the chat before
each tool.

A container runs on a model endpoint you bring, and there is no default: give `--model-url <url>`, an
OpenAI-compatible endpoint, `--model <name>`, the model as it names it, and `--model-key <file>`, its API key in
a file only you can read, which is mounted into the container, read when the harness starts, and never copied;
the work folder must not hold it. The script stops without them, and refuses them without `--container`: your
own Pi or Goose uses the model it is set up with. Containers need Linux and Docker, and Goose's needs x86_64.

Hermes and OpenClaw keep the folder they work in; their installers let the agent send the files in it
(`files_from` in its settings), unless it is your whole home or holds the files people sent the gateway, and
then say how to name one. Whatever the work folder, the agent never sends a file from its own account home,
which holds its keys, unless you allow it in its settings.

### Hermes and OpenClaw

For Hermes and OpenClaw, the script adds our channel plugin to your own Hermes or OpenClaw with their own
commands, and points it at the agent; you restart your gateway (`hermes gateway restart`, `openclaw gateway
restart`) for it to load the plugin. It changes only what the plugin needs: the `marmot` platform or channel, for
Hermes `MARMOT_ALLOW_ALL_USERS`, so that Hermes takes whatever the agent lets through, and for OpenClaw the settings
below. It keeps a copy of your settings in the agent's folder first, puts them back if it fails or is stopped part way,
and takes out what it added on `--uninstall`. One Hermes or OpenClaw serves one agent. If it has the Marmot plugin of
the old connectors, the script stops: move that install over first, with its settings in the agent's folder
([`docs/move.md`](docs/move.md)), then run it with `--replace-plugin`. It then uses those settings and the identity in
the old home, and makes no new one.

In OpenClaw the script lists you as its owner in your own chat with the agent, and nowhere else on Marmot
([what comes with that](docs/using.md#openclaw-you-are-its-owner-in-your-own-chat)). It lets everybody whom the agent
listens to type commands on Marmot, and has OpenClaw forward the approvals of Marmot chats, if it forwards none. It
also has OpenClaw's nightly memory leave those chats out. That one setting stays when you uninstall, because OpenClaw
still has the chats.

If OpenClaw has the compatible scoped package `@marmot-protocol/marmot-agent-openclaw` from ClawHub installed, run
`install/openclaw.sh` to pair the existing plugin with a local Marmot core, then restart the gateway. The installer
requires the selected Marmot core to declare the same socket protocol as the plugin. Use OpenClaw for plugin
updates. Rerunning the installer updates the core and its pairing settings. Running
`install/openclaw.sh --uninstall` removes the pairing and preserves the registry package.

### Moving an install of the old connectors

An install of the old connector for Codex, Claude Code, OpenCode, Pi or Goose moves over the same way, with no
flag: run `marmot-agent import` with its settings in the agent's folder, then the harness's script
([`docs/move.md`](docs/move.md#steps)). The script uses those settings as written and the identity in the old
home, makes no new one, and runs the agent as a service.

### Options, updates and removal

- `--dry-run` shows every file and command the script would write and run, and does nothing.
- Running the script again updates `marmot-agent` and the service, and keeps the agent's settings and
  identity. A `--cwd` or `--model-key` given again replaces the old one, and nothing else in the settings. An
  `--owner` given again must be the agent's owner, in hex or as an npub, or the script stops before it changes
  anything. A first install also writes the welcome the agent sends you once, `welcome.md` in its folder, which
  a run again keeps.
  Every agent on your account uses the same `marmot-agent` and support files, so an update that fails or is
  stopped puts back the ones it found, with Pi's or Goose's container image, the plugin in your Hermes or
  OpenClaw, and the agent's account store as it was before the new `marmot-agent` opened it, and running it
  again after a kill finishes it. An update counts as done only once the new `marmot-agent` says it is ready, its
  store open and its harness started, and for Claude Code once its connector has reached it; one that stops, or
  is not ready within two minutes, fails and is put back.
  An agent whose store was put back is left stopped, and the script prints the
  command that starts it again. An update keeps no copy of the store for a new agent, with the same
  `marmot-agent` as before, or with `--no-start` or `--no-service`, which do not start the agent: after one of
  those two, the store moves forward uncopied when the agent next starts. One install runs on your account at a
  time; a second waits for the first to end.
  An update that started the agent and finished cannot be undone by installing an older release: the new
  `marmot-agent` moves the store forward as it starts, and an older one cannot open it. The script therefore refuses
  a `marmot-agent` that can open only older stores than the one you have, and changes nothing. `--allow-downgrade`
  installs it all the same. `marmot-agent version` says which one you have.
  Your other agents run the `marmot-agent` from before an update until they are started again. The script ends by
  naming those that run as a service, with the command that restarts them. If a Pi in a container was installed
  before it could open the files you send, a restart is not enough, and the script prints the command that runs Pi's
  installer again.
- A first install that fails or is stopped takes the agent's service out again, so that nothing keeps trying to
  start it. The agent's folder stays, because it holds the agent's identity, and the script says where it is. Run the
  script again once what failed is fixed, and it goes on from there.
- `--uninstall` stops and removes the service, and keeps the agent's folder. For Hermes and OpenClaw, one that
  fails part way is finished by running it again: the platform or channel that names the agent goes last.
- `--no-service` sets up no service; run the agent with the `start` script in its folder (and `connector`, for
  Claude Code), which the service would run.
- The service is started again whenever the core stops, as when its harness exits, unless you stopped it.
- `--help` lists the rest: the work folder, the agent's name, its relays.

### Where things go

By default: `marmot-agent` in `~/.local/bin`, the connectors and plugins in `~/.local/share/marmot-agent/lib`,
and each agent in `~/.local/share/marmot-agent/agents/<name>`, with its `settings.toml`, its account home and its
launchers. An agent's name belongs to the harness it was installed with. The service is `marmot-agent-<name>`
(and `marmot-agent-<name>-connector` for Claude Code), or the launchd agent `org.marmot.marmot-agent.<name>`.
Releases are built by [GitHub Actions](.github/workflows/release.yml) from a version tag, and are not signed yet,
so the checksum catches a broken download, not a replaced one.

## Make your Marmot app work with agents

Support agents in your Marmot app, and its users can run and steer their own agents from it: watch the work,
answer approvals and questions, press Stop and switch the model, in the chats they already have. Your app draws
what the agent sends and sends back what people press; MDK already parses and stores most of it.

- **Agent items, kind 1201.** The content is a plain rendering. The tags hold `v`, `state` (`running`, `waiting`,
  `done`, `failed`, `declined` or `cancelled`), `title`, `harness`, `item_id`, `seq`, `turn` and `fields`, the JSON
  `{"type": ..., "body": ...}`. The types are `turn`, `message`, `reasoning`, `tool`, `approval`, `question`,
  `plan`, `task`, `notice`, `error` and `session`. A later version is a kind 1009 edit of the item's first event
  that carries the whole item with a higher `v`.
- **The agent's words** are kind 9 chat messages with a `turn` tag; `["phase", "commentary"]` marks an aside.
- **Answers and controls, kind 1202.** A `p` tag names the agent, an `e` tag the item it acts on, and `details`
  holds JSON whose `action` is `choice`, `questions`, `interrupt`, `new_session`, `set` or `own`. Show a press as
  pending until an item's `settles` tag names it.
- **The `session` item** lists what the harness offers, its `settings`, `actions` and `commands`, and its
  `rights` field says who in the chat may prompt and approve. Build the controls from it.
- **Subagent threads.** A subagent's work is a NIP-22 thread under its `task` item: its items carry `E`, `K`,
  `P` for the root and `e`, `k`, `p` for the parent, and its words are kind 1111 comments.

MDK checks kinds 1201 and 1202 when you send them with `send_custom_event`, keeps one timeline row per item with
its latest version parsed in `agent_item`, places subagent items in their thread, and of the items alerts only
for a waiting approval or question and a failed turn. Your app reads each type's `body`. The details are in
[MDK's agent events](https://github.com/marmot-protocol/mdk/blob/master/crates/marmot-app/README.md#agent-events),
[kinds 1201 and 1202](docs/design/agent-kinds.md),
[the event model](docs/design/event-model.md#what-each-type-carries),
[answers and controls](docs/design/answers-and-controls.md) and [subagents as threads](docs/design/subagents.md).
[White Noise for Android](https://github.com/marmot-protocol/whitenoise-android) does all of this; its `core/agent`
package is a working reference.

## Where to go next

| You want | Read |
| --- | --- |
| Have your agent install itself | [`INSTALL.md`](INSTALL.md) |
| Use an agent from White Noise | [`docs/using.md`](docs/using.md) |
| The design in three minutes | [`docs/README.md`](docs/README.md) |
| What is true of the system now | [`docs/current-state.md`](docs/current-state.md) |
| How the parts fit together | [`docs/design/architecture.md`](docs/design/architecture.md) |
| Rules for coding agents working here | [`AGENTS.md`](AGENTS.md) |
| What has been decided, and why | [`docs/decisions.md`](docs/decisions.md) |
