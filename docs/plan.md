# The plan

Status: the working plan from 2026-11-21
([D-068](decisions.md#d-068-work-follows-the-plan-and-the-builder-decides-what-is-internal)). The goal, the
milestones and their order are decided. What is inside each milestone is the current best guess, and changes
as the work shows what it needs. All four milestones are done
([D-238](decisions.md#d-238-the-swap-is-done-and-the-agents-in-use-count-as-its-test)). Under way now are the fixes
from the code audit of 2026-12-24, in the order of
[its tracking issue](https://github.com/marmot-protocol/marmot-agents/issues/519).

## The goal

Replace the agent connectors in MDK with what this repository builds, as soon as possible, with the shortest
time in which both run side by side. Prove on the way that the new model works better than today's: one core,
a driver per harness, and agent activity as durable items that are edited as they change.

## What had to be true for the swap

- **Every harness MDK connects today has a replacement here**: Claude Code, Codex, OpenCode, Pi, Goose, Hermes
  and OpenClaw. Cursor and Antigravity are new
  ([D-170](decisions.md#d-170-google-antigravity-cli-is-driven-through-acp)).
- **Nothing that works today is lost**: a separate identity per connector, the invite allow-list, outbound
  media read only from allowed folders, sends that are not repeated after a crash, catching up on messages
  missed while offline, installers, and an agent sending a file to the chat
  ([what must not be lost](reference/current-connectors.md#things-the-new-design-must-not-lose)).
- **An existing install moves over** keeping its identity, its keys, its encryption state and its groups
  ([D-089](decisions.md#d-089-an-install-moves-over-by-importing-its-account-home-in-place)).
- **MDK carries the new shape of kinds 1201 and 1202**, and its old connector code is deleted. The first half is
  done: MDK carries it since 2026-11-22, and the core sends it ([D-112](decisions.md#d-112-the-core-sends-kinds-1201-1202-and-edits-and-a-turns-message-is-started_by)).
  The second is done too: the old connectors' code was removed from MDK in
  [mdk#4329](https://github.com/marmot-protocol/mdk/pull/4329), on 2026-12-14; existing installs keep running and
  move over with [`move.md`](move.md), and the old source survives at MDK's `wn-agent-v*` tags.

## Milestones

```mermaid
flowchart LR
    M1["M1 Codex end to end,<br/>on the command line"] --> M2["M2 The socket,<br/>and Claude Code"]
    M2 --> M3["M3 Every other harness,<br/>in parallel"]
    M3 --> M4["M4 Ready to swap"]
    M1 -.->|"the shape, tested"| MDK["MDK: the new shape<br/>of 1201 and 1202"]
    MDK -.-> M4
```

### M1: Codex end to end, on the command line

Done on 2026-11-21: the scenario passes against a real Codex, and a trial by hand with the test client worked.

The core runs for real: a person in a Marmot group on a local relay talks to Codex through it, from a terminal.
No app is involved, and MDK is used as it is today.

- **The core, `marmot-agent`.** One agent identity per process
  ([D-072](decisions.md#d-072-one-agent-identity-per-core-process-until-the-swap)), set up by a configuration
  file ([D-073](decisions.md#d-073-standing-settings-live-in-a-configuration-file)). It holds the account through
  MDK, joins a group only when the inviter is allowed, turns a chat message into a prompt when the sender may
  prompt (in a group, only when the agent is mentioned or replied to,
  [D-075](decisions.md#d-075-in-a-group-the-agent-answers-when-mentioned-or-replied-to-in-a-direct-chat-always)), and an answer or control into a request when the sender has the right. It keeps each chat's session
  and the items still open across restarts, applies the 64 KB limit, and settles each request once.
- **The carrier, for now.** MDK refuses kinds 1201 and 1202 from programs, and applies an edit only to a chat
  message or a comment. So until MDK takes the new shape, an agent item travels under a temporary kind, and an
  update travels as a new event with the item's id and a higher version
  ([D-069](decisions.md#d-069-until-mdk-takes-the-new-shape-agent-items-travel-under-a-temporary-kind)). The
  agent's words are chat messages, as decided. Switching to 1201, 1202 and edits is one change in one place.
  Made on 2026-11-22 ([D-112](decisions.md#d-112-the-core-sends-kinds-1201-1202-and-edits-and-a-turns-message-is-started_by)).
- **A test client, `marmot-agent-chat`.** A terminal program that plays the person: it makes an account and a
  group, invites the agent, sends messages, shows each item as it changes, answers approvals and questions, and
  sends controls. How it shows each item type is a reference for the apps.
- **One scenario, scripted.** On a local relay, with a real Codex: invite the agent, prompt it, watch its
  commands and edits arrive, approve one, interrupt a turn, start a new session, restart the core mid-turn and
  carry on, with nothing run twice
  ([D-070](decisions.md#d-070-a-restart-closes-the-turn-as-interrupted),
  [D-074](decisions.md#d-074-every-driver-is-tested-by-replay-and-by-one-end-to-end-scenario)).

**Done when** the scenario passes, and the project owner has tried it by hand in the test client. What M1 shows
about the shape is written up as the specification of the new 1201 and 1202, for MDK to build.

### M2: The socket, and Claude Code

Done on 2026-11-21: the same scenario passes against a real Claude Code, through the socket.

The local socket, with the fields of each message fixed from what Claude Code needs, and the Claude Code driver
in TypeScript on the official SDK. **Done when** the same scenario passes with Claude Code.

### M3: Every other harness, in parallel

Pi (built in, Rust), the ACP driver for Goose, OpenCode and Cursor (built in, Rust,
[D-080](decisions.md#d-080-cursor-is-driven-through-acp)), and the
Hermes (Python) and OpenClaw (TypeScript) plugins. Each follows the Codex pattern: record scripted sessions,
write the translation against the recordings, then the part that runs the harness, then the scenario. They are
independent, so separate agents build them at the same time. Whose rules govern Hermes and OpenClaw is
decided: the core decides first ([D-084](decisions.md#d-084-the-core-decides-first-and-a-gateway-allows-what-the-core-lets-through)).
**Done when** the scenario passes for each.

Done on 2026-11-21: the scenario passes against a real Pi, OpenCode, Goose, Cursor, OpenClaw and Hermes. Pi,
Goose, OpenClaw and Hermes ran in throwaway containers on free models; OpenCode and Cursor on this machine. Cursor
goes through the ACP driver ([D-080](decisions.md#d-080-cursor-is-driven-through-acp)), and Pi's driver reads
Pi's messages itself ([D-086](decisions.md#d-086-the-pi-driver-reads-pis-rpc-messages-with-types-of-its-own)).
Known gaps are issues #63, #64 and #68.

### M4: Ready to swap

Done on 2026-12-27: many agents have moved to the new core, and the project owner counts them as the test on a
test machine ([D-238](decisions.md#d-238-the-swap-is-done-and-the-agents-in-use-count-as-its-test)).

Everything on the list above that M1 to M3 did not already do: moving installs over (`marmot-agent import`,
built: [how](move.md)), installers and releases,
an agent sending a file ([D-090](decisions.md#d-090-an-agent-sends-a-file-as-an-encrypted-attachment-from-an-allowed-folder)), sends that
survive a crash, catching up after being offline, and the switch to MDK's 1201 and 1202 once MDK has them (done
on 2026-11-22: [D-112](decisions.md#d-112-the-core-sends-kinds-1201-1202-and-edits-and-a-turns-message-is-started_by)).
Also before the swap: a chat can move a coding harness to another folder
([D-101](decisions.md#d-101-a-chat-can-move-a-coding-harness-to-another-folder)), and the installers connect to the
harness the person already has, on Linux and macOS
([D-102](decisions.md#d-102-the-installers-connect-to-the-harness-the-person-already-has)), and subagents are
shown as threads ([D-121](decisions.md#d-121-a-subagent-is-a-thread-in-the-agents-own-group-with-nip-22s-tags-as-nip-22-defines-them)
to D-126, moved into M4 by [D-141](decisions.md#d-141-subagent-threads-are-built-before-the-swap)).
**Done when** an install of each of today's connectors has moved over, on a test machine, without being
invited again, and every harness that allows it can send a file.

What was built for it, provisional until the owner accepts what others can see:

- **Moving the coding connectors over.** A test (`crates/marmot-agent/tests/import.rs` and `import_coding.rs`)
  moves an install of each of today's coding connectors over: Codex, Claude Code, OpenCode, Pi and Goose. It
  makes a stand-in for `wn-agent`'s home with MDK's library, with `wn-agent`'s allow-list and installer files,
  laid out as MDK's installer lays it out, lets a person invite it and write to it, stops it as systemd does,
  and imports the home. Then the core
  answers the person's next message in the same chat, from the same key, and reads nothing from before as a
  prompt. It runs on MDK's test relay and on stand-ins for the harnesses: for
  OpenCode, Goose and Pi the core is `marmot-agent run` on the imported settings with its own driver; for
  Claude Code, a stand-in for its driver connects to the socket; for Codex, a stand-in driver runs in the
  test. See [what is proven](move.md#what-is-proven). The import ends by printing the steps that are left, which the
  tests then do as they stand. The last is the harness's installer, which takes the imported settings and runs the
  agent as a service, as the gateways' do
  ([D-160](decisions.md#d-160-the-coding-installers-take-an-install-moved-over-and-run-it-as-a-service)).
- **Moving the gateway plugins over.** A second test (`crates/marmot-agent/tests/import_gateways.rs`) does the
  same for Hermes and OpenClaw against the real gateways in containers, with a stand-in for today's plugin in
  them, through `install/hermes.sh` and `install/openclaw.sh` with `--replace-plugin`. It needs Docker and runs
  in the full gate (hourly `canary`, and `ci:full` pull requests); the gateways' model is a scripted one the
  test serves.
- **An agent that installs itself.** [`INSTALL.md`](../INSTALL.md) is the guide an agent follows when its user
  asks it, from a prompt the app gives, to connect itself to White Noise
  ([D-191](decisions.md#d-191-one-install-guide-for-agents-and-apps-point-a-single-prompt-at-it)), and the agent
  welcomes its owner once in their two-person chat
  ([D-192](decisions.md#d-192-the-agent-welcomes-its-owner-once-in-their-two-person-chat)). Built.
- **Staging and stable releases.** `master` is the staging line on MDK's newest release candidate, with a daily
  pull request that moves it to the next one, a release candidate after each nightly run whose checks of the code pass,
  stable releases from a `release/vX.Y` branch on production MDK, and an installer channel for release candidates
  ([D-202](decisions.md#d-202-one-trunk-daily-release-candidates-and-stable-releases-from-a-release-branch)).
  Built on 2026-12-11. `release/v0.2` is the first such branch, and 0.2.0 of 2026-12-28 the first stable release from
  one. Since then the release candidates cut from `master` are of 0.3.0.
- **An agent sending a file.** A driver asks the core to send a file, and the core sends it from an allowed
  folder as an encrypted attachment tagged with its turn. Codex, Claude Code, Pi and the ACP agents (OpenCode,
  Goose, Cursor and Antigravity, through an MCP server the ACP driver serves on the loopback address,
  [D-110](decisions.md#d-110-an-acp-agent-gets-the-file-tool-from-a-loopback-mcp-server-on-by-default))
  each get a `send_file` tool (Pi's from an extension the driver ships); connectors on the socket send a
  `send_file` request. See [sending a file](design/drivers.md#sending-a-file) and
  [the socket's `send_file`](design/socket-protocol.md#the-messages-as-built). The Hermes and OpenClaw plugins
  turn the files their gateway hands the platform into `send_file` requests, and their installers list the
  gateway's work folder in `files_from`. So every harness that allows it can send a file, as the swap needs
  ([D-107](decisions.md#d-107-every-harness-that-lets-an-agent-send-a-file-gets-file-sending-before-the-swap)).
- **The owner's controls in the chat.** Settings the core owns on the session item, changed by the owner alone
  ([D-203](decisions.md#d-203-the-owner-controls-the-core-from-the-chat-through-owner-only-settings-on-the-session-item)):
  who may prompt and approve in a chat, built
  ([D-200](decisions.md#d-200-the-owner-can-override-who-may-prompt-and-approve-per-chat-with-default-owner-or-everyone));
  whether the agent answers every message in a group, built
  ([D-204](decisions.md#d-204-the-owner-can-set-a-group-to-answer-every-message-from-those-who-may-prompt));
  how much of its activity a chat is sent, built
  ([D-206](decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item));
  and, for the whole agent, whether it checks for newer releases, built
  ([D-210](decisions.md#d-210-the-owner-can-turn-on-a-daily-check-for-newer-releases-shown-in-the-status-notice)).
- **Sends that survive a crash.** On MDK 0.19.0, every send in the core's outbox (the agent's words and their
  edits, items and their later versions, notices, and what stands in for a dropped send) is handed to MDK under
  a token saved with it, and a send tried again under it, after a lost answer or a restart, gives back the same
  event and sends nothing. A file the agent sends keeps no token: MDK's token form for files carries no tags. Nor
  does a later version of a subagent's words in its thread: MDK keeps no edit of a thread message under a token,
  so it is MDK's plain edit, which shows the same words again if tried after a lost answer
  ([D-142](decisions.md#d-142-how-subagent-threads-are-built), point 4). See
  [sends that give up](design/verification.md#first-fix-what-is-known).
- **Subagents as threads.** On MDK with pull requests 3622, 3630 and 3640, which place agent items in threads
  (first in `bea7b400`), a driver names the subagent each event belongs to, and the core puts it in that
  subagent's thread with NIP-22's tags; edits repeat the root's, and the subagent's words are thread messages.
  Codex's driver says its harness tells subagents apart; the others do not, and are unchanged. A Stop in a
  subagent's thread stops that subagent alone where the driver can, which only Codex's does
  ([D-149](decisions.md#d-149-stop-in-a-subagents-thread-stops-that-subagent-alone)). Not built yet: writing to
  a running subagent, which no driver allows ([D-142](decisions.md#d-142-how-subagent-threads-are-built)).
- **Catching up after being offline.** On MDK master after 0.19.0 (`7f7dcc6ca`, which holds MDK's fixes for
  #3602 and #3603), the core reads each chat from its saved mark, a page at a time in the order MDK stored the
  messages, and moves the mark as it handles each. MDK's live notice of a message only wakes that chat's reader,
  and the core's tick reads every chat from its mark, so a message MDK announces late, out of order, again, or not
  at all is read once, in its place. See
  [a live notice could move the mark past a message](design/verification.md#first-fix-what-is-known).

### Verification, alongside M4

The layers of [the verification page](design/verification.md)
([D-093](decisions.md#d-093-the-core-and-the-drivers-are-verified-in-layers-with-tla-models-at-the-top)), in its
order: fix the known gaps, each with a failing test; the simulator and the `CoreLifecycle` model; the driver
conformance suite; property tests, Kani proofs and fuzzing; trace validation, mutation testing and the nightly
lanes. Pull-request CI stays under 15 minutes
([D-094](decisions.md#d-094-ci-on-a-pull-request-stays-under-15-minutes-and-the-rest-runs-nightly)). **Done when**
every property on that page has an owner that runs in CI, and each model's unfair configuration finds its
counterexample.

## Outside this repository

These are the project owner's to arrange. This repository does not change MDK.

| When | What | Where |
| --- | --- | --- |
| Now | Remove the QUIC preview stack ([D-067](decisions.md#d-067-the-quic-preview-stack-is-removed)) | MDK, the Marmot specification, the apps |
| After M1 | Kinds 1201 and 1202 in the new shape: items with versioned edits, answers and controls, who is alerted. The specification comes from here. Done in MDK on 2026-11-22 (MDK pull request 3613), and in the specification on 2026-11-28 ([D-190](decisions.md#d-190-the-marmot-specification-adopts-agents-in-chats)) | MDK, the Marmot specification |
| After that | White Noise shows agent items ([Q-20](open-questions.md#q-20-what-do-the-apps-need)) | The apps |
| At the swap | Delete the old connectors, their installers and their release workflows. Done in MDK on 2026-12-14 (MDK pull request 4329) | MDK |

## After the swap

Each of these is wanted, and none was needed to replace what ran before. None has a milestone yet: the project
owner says which comes when. More detail levels than two, or a
summary line ([Q-11, Q-12](open-questions.md#q-11-what-keeps-sensitive-output-from-spreading)), going back to an
older session, choosing single people's rights from the chat
([Q-10](open-questions.md#q-10-how-are-permissions-changed-from-the-chat)), several identities in one program
([Q-08](open-questions.md#q-08-how-do-several-agent-identities-run-together)), fetching output that was cut
([Q-02](open-questions.md#q-02-what-happens-to-large-output)), turns started by local tools
([Q-25](open-questions.md#q-25-can-something-outside-the-chat-and-the-harness-start-a-turn)), and signed
releases with automatic updates ([Q-28](open-questions.md#q-28-how-does-someone-know-a-release-is-genuine)).

## How the work runs

Set out in [D-068](decisions.md#d-068-work-follows-the-plan-and-the-builder-decides-what-is-internal). In
short: this plan is the go-ahead, so work moves from one milestone to the next without asking at each step. The
builder decides what is internal and can be changed later. What other programs, apps or people see, privacy and
security, who may do what, and any change to a decision go to the project owner, together, once per milestone,
each with a recommendation. Meanwhile the work carries on with the recommendation, marked as provisional.
