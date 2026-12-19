# marmot-agents

Talk to the coding agent on your own computer from your phone, in an end-to-end encrypted chat.

You already run an agent harness: Claude Code, Codex, OpenCode, Goose, Pi, Hermes, OpenClaw, Cursor or
Antigravity. This project connects it to an end-to-end encrypted
[Marmot](https://github.com/marmot-protocol/marmot) group, so you, and the people you choose, can give it work
from White Noise on your phone, see what it is doing, answer what it asks, stop it, and change the settings its
harness offers, such as its model or mode.

> **Status: every harness is driven; building towards the swap.** The core, `marmot-agent`, and a connector or
> plugin for each harness below are released: the newest stable release is
> [v0.1.0](https://github.com/marmot-protocol/marmot-agents/releases/tag/v0.1.0), and a release candidate is cut
> from `master` after each nightly run that passes. This project is what White Noise's setup prompt installs.
> The old connectors' code has been removed from [MDK](https://github.com/marmot-protocol/mdk); an install of
> them keeps running and moves over with [`docs/move.md`](docs/move.md). What is left before the swap is in
> [`docs/plan.md`](docs/plan.md).

## What you get

- **Encrypted from your phone to your machine.** Each chat with your agent is a Marmot group: end-to-end
  encrypted with MLS and carried by Nostr relays. The relays cannot read it; they see delivery metadata, such as
  when messages pass and roughly how big they are. Your model provider still sees what the agent sees, as it
  does now.
- **The work, not only the answer.** The agent sends its reasoning, tool calls, plans and notices to the chat as
  it works, each an item edited as it changes
  ([D-008](docs/decisions.md#d-008-pass-everything-through)). Your two-person chat with it is sent all of it. A
  group is sent its words, its turns, what it asks and its errors, unless you choose to send it more
  ([D-136](docs/decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group),
  [D-206](docs/decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)).
- **Approvals on your phone.** When your harness asks before it acts, the request comes to the chat with its
  choices, and you allow or deny it there. Pi never asks, and Goose asks only in its approve mode
  (`--goose-mode approve`).
- **Only you, until you say otherwise.** Only you, its owner, may give it work or approve what it does, until you
  change its settings ([D-010](docs/decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)).
- **Your harness, your sign-in, your machine.** The install script connects the harness you already have, with
  your own model and sign-in, and never installs one
  ([D-102](docs/decisions.md#d-102-the-installers-connect-to-the-harness-the-person-already-has)). The agent runs
  as a service of your own account.
- **One script per harness, with a checked download.** Each script fetches the core from the latest release and
  checks it against the release's `SHA256SUMS`, which catches a broken download, not a replaced one: releases
  are not signed yet ([Q-28](docs/open-questions.md#q-28-how-does-someone-know-a-release-is-genuine)). `--dry-run` shows every file
  and command first.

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

The script prints the agent's public key. Invite that key to a chat from White Noise and send it a message; it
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

A script never installs the harness: it uses the one you already have, set up with your own model and sign-in
([D-102](docs/decisions.md#d-102-the-installers-connect-to-the-harness-the-person-already-has)). Codex, Claude
Code, OpenCode, Cursor, Antigravity (tested with `agy` 1.5.18, signed in with `agy acp --login` or `agy`), Goose and
Pi must be on your `PATH`; Hermes and OpenClaw installed, as `hermes` and `openclaw`. If one is missing, the
script says how to get it and stops. Claude Code must be signed in on your account (run `claude`, then
`/login`): an `ANTHROPIC_API_KEY` in your shell does not reach the service, and the script refuses to rely on
one.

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

The first build takes a while. To test what comes next, give `--channel staging` (from a checkout; the scripts
in the v0.1.0 release do not take it): the script then takes the
newest release, stable or release candidate, where a release candidate is cut from `master` after each nightly
run that passes, on MDK's newest release candidate. Every install on the machine stays on staging until one is
given `--channel stable`
([D-202](docs/decisions.md#d-202-one-trunk-daily-release-candidates-and-stable-releases-from-a-release-branch)).
An account home a release candidate has opened cannot be opened by an older release.

The script makes the agent's identity and prints its public key, for you to invite it from White Noise, and runs
it as a service of your account: systemd `--user` on Linux, launchd on macOS.

### Who may use it, and what each chat sees

Only you may prompt it or approve what it does until you change its settings. Each chat's session item, sent as
soon as the agent joins, says who there may, and in its settings `label = "laptop"` names the install there and
`show_owner = true` names you, by key
([D-175](docs/decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts),
[D-176](docs/decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve)).

Its reasoning, tools, plans and notices go only to your two-person chat with it: a group is sent its words, its
turns, what it asks and its errors, unless you list the group's id as `full_activity` in its settings, or set
`full_activity = "all"`
([D-136](docs/decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)).
From the release candidates on (`--channel staging`), you can also set any chat, your two-person chat included,
to everything or to the words alone from the "Activity sent" setting on its session item
([D-206](docs/decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)).
To find a group's id, stop the agent and run `marmot-agent groups` on its settings,
`~/.local/share/marmot-agent/agents/<harness>/settings.toml`: it prints, to the terminal only, each group the
agent is in, with its id, its name, whether it is your two-person chat and whether `full_activity` lists it.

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
which holds its keys, unless you allow it in its settings
([D-099](docs/decisions.md#d-099-files-from-the-agents-own-home-are-refused-by-default-and-the-owner-may-allow-them)).

### Hermes and OpenClaw

For Hermes and OpenClaw, the script adds our channel plugin to your own Hermes or OpenClaw with their own
commands, and points it at the agent; you restart your gateway (`hermes gateway restart`, `openclaw gateway
restart`) for it to load the plugin. It changes only what the plugin needs (the `marmot` platform or channel,
and for Hermes `MARMOT_ALLOW_ALL_USERS`, so that Hermes takes whatever the agent lets through; for OpenClaw, if
it forwards no approvals, those of Marmot chats), keeps a copy of your settings in the agent's folder first,
puts them back if it fails or is stopped part way, and takes out what it added on `--uninstall`. One Hermes or
OpenClaw serves one agent. If it has the Marmot plugin of the old connectors, the script stops: move that
install over first, with its settings in the agent's folder ([`docs/move.md`](docs/move.md)), then run it with
`--replace-plugin`. It then uses those settings and the identity in the old home, and makes no new one.

### Moving an install of the old connectors

An install of the old connector for Codex, Claude Code, OpenCode, Pi or Goose moves over the same way, with no
flag: run `marmot-agent import` with its settings in the agent's folder, then the harness's script
([`docs/move.md`](docs/move.md#steps)). The script uses those settings as written and the identity in the old
home, makes no new one, and runs the agent as a service
([D-160](docs/decisions.md#d-160-the-coding-installers-take-an-install-moved-over-and-run-it-as-a-service)).

### Options, updates and removal

- `--dry-run` shows every file and command the script would write and run, and does nothing.
- Running the script again updates `marmot-agent` and the service, and keeps the agent's settings and
  identity. A `--cwd` or `--model-key` given again replaces the old one, and nothing else in the settings. An
  `--owner` given again must be the agent's owner, in hex or as an npub, or the script stops before it changes
  anything
  ([D-191](docs/decisions.md#d-191-one-install-guide-for-agents-and-apps-point-a-single-prompt-at-it)).
  A first install also writes the welcome the agent sends you once, `welcome.md` in its folder, which a run
  again keeps ([D-192](docs/decisions.md#d-192-the-agent-welcomes-its-owner-once-in-their-two-person-chat)).
  Every agent on your account uses the same `marmot-agent` and support files, so an update that fails or is
  stopped puts back the ones it found, with Pi's or Goose's container image, the plugin in your Hermes or
  OpenClaw, and the agent's account store as it was before the new `marmot-agent` opened it, and running it
  again after a kill finishes it. An update counts as done only once the new `marmot-agent` says it is ready, its
  store open and its harness started, and for Claude Code once its connector has reached it; one that stops, or
  is not ready within two minutes, fails and is put back
  ([D-178](docs/decisions.md#d-178-an-install-counts-a-start-as-done-once-the-core-and-claude-codes-connector-say-they-are-ready)).
  An agent whose store was put back is left stopped, and the script prints the
  command that starts it again. An update keeps no copy of the store for a new agent, with the same
  `marmot-agent` as before, or with `--no-start` or `--no-service`, which do not start the agent: after one of
  those two, the store moves forward uncopied when the agent next starts. One install runs on your account at a
  time; a second waits for the first to end
  ([D-134](docs/decisions.md#d-134-an-upgrade-of-the-core-and-its-support-files-is-put-back-on-failure-and-finished-by-a-re-run-after-a-kill),
  [D-159](docs/decisions.md#d-159-an-upgrade-keeps-a-copy-of-the-agents-account-store-and-puts-it-back-with-the-old-core)).
  An update that started the agent and finished cannot be undone by installing an older release: the new
  `marmot-agent` moves the store forward as it starts, and an older one cannot open it.
- `--uninstall` stops and removes the service, and keeps the agent's folder. For Hermes and OpenClaw, one that
  fails part way is finished by running it again: the platform or channel that names the agent goes last.
- `--no-service` sets up no service; run the agent with the `start` script in its folder (and `connector`, for
  Claude Code), which the service would run.
- The service is started again whenever the core stops, as when its harness exits, unless you stopped it.
- `--help` lists the rest: the work folder, the agent's name, its relays.

### Where things go

By default ([D-100](docs/decisions.md#d-100-the-installers-defaults)): `marmot-agent` in `~/.local/bin`,
the connectors and plugins in `~/.local/share/marmot-agent/lib`, and each agent in
`~/.local/share/marmot-agent/agents/<name>`, with its `settings.toml`, its account home and its launchers. An
agent's name belongs to the harness it was installed with. The service is `marmot-agent-<name>` (and
`marmot-agent-<name>-connector` for Claude Code), or the launchd agent `org.marmot.marmot-agent.<name>`. Releases
are built by [GitHub Actions](.github/workflows/release.yml) from a version tag, and are not signed yet
([Q-28](docs/open-questions.md#q-28-how-does-someone-know-a-release-is-genuine)).

## Where to go next

| You want | Read |
| --- | --- |
| Have your agent install itself | [`INSTALL.md`](INSTALL.md) |
| Use an agent from White Noise | [`docs/using.md`](docs/using.md) |
| The design in three minutes | [`docs/README.md`](docs/README.md) |
| What is true of the system now | [`docs/current-state.md`](docs/current-state.md) |
| What has been decided, and why | [`docs/decisions.md`](docs/decisions.md) |
| What is still open | [`docs/open-questions.md`](docs/open-questions.md) |
| How the parts fit together | [`docs/design/architecture.md`](docs/design/architecture.md) |
| Rules for coding agents working here | [`AGENTS.md`](AGENTS.md) |
