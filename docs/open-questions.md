# Open questions

These points are not decided. Each has the current thinking, which is a proposal and nothing more. When one is
settled, add it to [`decisions.md`](decisions.md) and remove it from this page.

The first three block the most other work.

## The event model

### Q-01 What exactly is in an agent event?

[`design/event-model.md`](design/event-model.md) is now a concrete draft: ten item types, the fields of each,
and eleven rules for drivers. A prototype applies it to 123 recorded sessions with Codex, Claude Code,
Hermes and OpenClaw, with nothing left over. It is still a proposal. To settle: whether these are the right types and fields, and the exact
tags. How an event is carried is decided ([D-022](decisions.md#d-022-the-agents-words-are-ordinary-chat-messages)
to [D-026](decisions.md#d-026-an-agent-item-is-at-most-64-kb)). A to-do list
that changes during a turn has not been seen in a recording.

An eleventh type, `session`, was added on 2026-11-18
([D-030](decisions.md#d-030-a-session-is-an-item-the-eleventh-type)). The prototype produces it. What it raised is decided
([D-043](decisions.md#d-043-a-setting-says-which-right-it-needs) to
[D-046](decisions.md#d-046-a-setting-change-is-an-edit-and-a-notice-only-when-nobody-asked-for-it)).

#### Where the page, the prototype and the decisions disagree

Found on 2026-11-19, when the item types were written in Rust
([`crates/marmot-agent-events`](../crates/marmot-agent-events)). The page is
[`design/event-model.md`](design/event-model.md) and the prototype is
[`tools/prototype/translate.py`](../tools/prototype/translate.py). Nothing in this section is decided. Until
the project owner answers, the crate does what its column says.

How it was measured: every event the prototype produces for the 123 recordings was collected, and the fields
of each item type were listed by harness. The events were then read into a first cut of the Rust types that
refused any field it did not know, after `v`, the native message and empty values had been taken out. Of
Codex's 274 events, 273 fitted; the other is the answer on a question. Of the other harnesses' 1,035, 585
fitted. That was a check of field names and shapes, not of the native message. The types have changed since:
they no longer refuse an unknown field, and a session now needs its version.

**Where the prototype goes against a decision.** These are not open. The prototype is the side to change,
when the driver for that harness is built:

| Decision | The prototype | The crate |
| --- | --- | --- |
| The answer to a secret question is never repeated ([D-041](decisions.md#d-041-a-secret-answer-is-accepted-only-in-a-two-person-chat), [D-056](decisions.md#d-056-a-secret-question-carries-a-native-message-only-while-it-is-waiting)) | Followed for Codex since 2026-11-19, tested with hand-written messages because no recording has a secret question. Before that it repeated the answer twice: in the item's `answer`, and in the native message, which is the client's reply to Codex's request | Cannot hold either. An answer to a secret question carries the question's id and nothing else, and a secret question that is no longer waiting cannot be built or read with a native message |
| A session item carries the session's id ([D-030](decisions.md#d-030-a-session-is-an-item-the-eleventh-type)) | Followed for Claude Code since 2026-11-21: the session item waits for the id. Before that, a session item with no id when the session was described before its first turn | Allows an event with no session, for any item type. See below |
| A request to confirm a command is a `question` ([D-048](decisions.md#d-048-a-request-to-confirm-a-command-is-a-question)) | For Hermes, an `approval` | Not applicable: the crate does not choose an item's type |
| A session item carries the harness's version ([D-030](decisions.md#d-030-a-session-is-an-item-the-eleventh-type)) | For Codex, Codex's `cliVersion`. For Claude Code since 2026-11-21, `claude_code_version` from its init message. For Hermes and OpenClaw, none. The page's table has none either | `harness_version`, always present |
| What an event carries ([D-059](decisions.md#d-059-eight-points-about-what-an-agent-event-carries)) | Followed for Codex, and for Claude Code since 2026-11-21: the answer names ids, the native message is the whole message the translator was handed, and a turn the driver opens itself carries none. For Hermes and OpenClaw, the answer on a question keeps each harness's own shape, and how much of the native message is kept was not changed | Holds D-059's shapes |
| A command always carries its name and hint ([D-045](decisions.md#d-045-a-session-items-commands-keep-their-names-and-lose-descriptions-first)) | Followed for Claude Code since 2026-11-21. A command its init message names, and nothing more, has an empty hint | `hint`, always present, empty when the command takes nothing |

**A session item with no session id.** Claude Code describes a session before its first turn and gives the
id only when that turn starts. D-030 says the item carries the id. Either the connector waits for the id, or
the rule gets an exception. The project owner chose on 2026-11-19 to leave this until the Claude Code connector
is designed. It is now being designed, and the prototype and its translator wait, which follows D-030 as it
stands: what the client learns before the first turn goes out in the session item that turn's start sends.
The types still allow an event with no session. Nothing built today produces one. Whether they should
refuse one is the project owner's to decide.

**What an event carries, for every harness.** Most of what was here is settled: the version number, how much
of the native message is kept, events the driver makes up, `seq`, the answer on a question and a plan as steps
([D-059](decisions.md#d-059-eight-points-about-what-an-agent-event-carries)), and the prompts a turn responds to
([D-058](decisions.md#d-058-the-driver-trait-and-the-capability-flags)). Each row left needs an answer:

| Point | The page | The prototype | The crate, for now |
| --- | --- | --- | --- |
| What a task's `usage` holds | "`usage` once known" | Left off since 2026-11-21, as the crate does. Before, Claude Code's three numbers: time, tools used, tokens, not the shape a turn's usage has. They stay in the native message | Leaves `usage` off a task |
| A field the types do not know | Does not say | Not applicable | Passed over when an event is read, so that an older core can still show a newer driver's item |

**Fields only the prototype has, that Codex produces.** The crate has them, because the recordings show a
use for each:

| Item | Field |
| --- | --- |
| `tool` | `changes[].change`: whether a file was added, changed or deleted. `error`. `path`, for a file that was read |
| `question` | `subject`. A `header` on each question. A `description` on each option |
| `notice` | `duration_ms` on a wait. `reason` on a change of model |
| `error` | `will_retry`. The page says "what was being attempted, and the harness's error code"; the prototype names them `request` and `code` |
| `turn` | What `usage` holds: `input_tokens` and `output_tokens` |

**Two shapes Codex can send that no recording holds**, a failed MCP call's error object and a phase such as
`partial_answer`, are settled by D-059 and tested with hand-written messages in
[`crates/marmot-agent-codex/tests/cases.rs`](../crates/marmot-agent-codex/tests/cases.rs).

**Fields only the prototype had, from Hermes and OpenClaw**, such as `model` on a turn, `native` on an
approval's choices or a `command` on a notice, are gone. OpenClaw was the last to send any, and stopped
([D-115](decisions.md#d-115-the-sockets-schema-is-made-from-the-cores-own-types-and-checks-this-repositorys-connectors)):
on 2026-11-23 every event in every `expected/` folder under [`fixtures/recordings`](../fixtures/recordings) is
what the socket's schema admits, and the connectors' tests allow no field it does not. The values are still in
the native message. A field one of them is to carry again comes back as a change to the item types.

A task's `kind` is the harness's own word in the prototype, `local_bash` or `subagent` for Claude Code. The
crate takes it as text, since the page names `kind` and does not list its values.

**On the page, and never produced by the prototype:** the notice kind `retry`, the tool kind `fetch`, and a
plan as steps. The crate has all three.

### Q-02 What happens to large output?

The limit is decided: an agent item is at most 64 KB ([D-026](decisions.md#d-026-an-agent-item-is-at-most-64-kb)),
and the core applies it ([D-057](decisions.md#d-057-the-core-applies-the-64-kb-limit)).
What is still open is how the full output is fetched when it was cut.

A tool result can be megabytes. Relays limit event size, and every durable event is stored on every member's
devices. Options are to cut output off with a marker, to send it as an encrypted attachment, or both.

### Q-03 Where are the event kinds specified?

The carrier page ([`design/event-carrier.md`](design/event-carrier.md)) lists what the Marmot specification
and MDK would each need. Kind 1201 carries every agent item ([D-023](decisions.md#d-023-one-kind-carries-every-agent-item)), and kind 1202
carries answers and controls ([D-027](decisions.md#d-027-answers-and-controls-are-one-kind-of-event-kind-1202)).

The kinds are Marmot events, so their definition probably belongs in the
[Marmot specification](https://github.com/marmot-protocol/marmot), with MDK exposing them to the apps. The
ownership, and how much is specification versus app convention, is not settled. The
[plan](plan.md) writes the specification here, from what the first end-to-end test shows, for MDK to build:
[kinds 1201 and 1202](design/agent-kinds.md) (D-076).

Settled on 2026-11-28, except for threads: the Marmot specification adopts the definition as one feature
document, `features/agents-in-chats.md`
([D-190](decisions.md#d-190-the-marmot-specification-adopts-agents-in-chats)). Still open: where the subagent
threads go, since the specification does not yet define threads; its section on them is not normative.

## The socket protocol

### Q-05 How is the agent administered?

Administration means setting up the account, publishing its profile and relay lists, choosing who may invite and
prompt it, and checking its health. In v2 any connected client can do all of this.

The core is the only process that can open the account, so even a command-line tool has to ask the running core.
Administration therefore needs messages on a socket. The question is who may send them.

The current thinking:

- **Standing settings live in a configuration file** that the core reads: who may prompt and approve
  ([D-010](decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)), who may invite, relays and
  profile.
- **Actions and status go through the core's own command line**, which talks to the running core using an
  administration section of v3.
- **Connectors cannot use that section.** A harness that could change who may prompt it could be talked into
  widening its own access.
- **Later, the owner can administer from the chat.**

Open within this: whether administration gets its own socket or a separate credential on the same one, and
whether an agent may ever change a group or the account itself: rename a chat, create a group, invite people.
It may not in the first version
([D-042](decisions.md#d-042-an-agent-may-act-in-its-own-chat-and-may-not-change-a-group-or-the-account)).
Raised in [issue 4](https://github.com/marmot-protocol/marmot-agents/issues/4).

The project owner agreed with this direction on 2026-11-17 and chose not to fix its shape yet. Standing settings
live in a configuration file ([D-073](decisions.md#d-073-standing-settings-live-in-a-configuration-file)). How the
owner administers from the chat is decided: owner-only settings the core owns on the session item, per chat or,
on the owner's two-person chat, for the whole agent, never changed by the agent
([D-203](decisions.md#d-203-the-owner-controls-the-core-from-the-chat-through-owner-only-settings-on-the-session-item)).
The owner sees the core's health in one status notice in their two-person chat
([D-199](decisions.md#d-199-the-core-reports-its-liveness-in-one-status-notice-in-the-owners-two-person-chat)).
The rest, an administration section on the socket and the account itself, waited for the swap. That is done
([D-238](decisions.md#d-238-the-swap-is-done-and-the-agents-in-use-count-as-its-test)), and nobody has
planned the rest yet.

### Q-32 What does the socket's chat section carry?

Hermes and OpenClaw give their agents message tools, so an agent can act in its chat on its own initiative:
send, edit and delete a message, react, and read history. What an agent may do there is decided
([D-042](decisions.md#d-042-an-agent-may-act-in-its-own-chat-and-may-not-change-a-group-or-the-account)), and
so is the channel plugins' contract without it
([D-118](decisions.md#d-118-the-channel-plugin-contract-is-accepted-as-written)). The requests that carry it are
not designed, except `send_file`, which is built: see [the chat section](design/socket-protocol.md#the-chat-section).
Until they are, OpenClaw's message tool can send a message, which needs none of them, and do nothing else
([D-219](decisions.md#d-219-what-openclaw-sends-without-being-asked-reaches-the-chat-outside-any-turn)).

## Conversation handling

### Q-07 How does a chat map to a harness session?

Decided: each chat with an agent has its own session, and a new session can be started in the same chat
([D-035](decisions.md#d-035-each-harness-install-is-its-own-identity-with-its-own-sessions)).

Still open:

- **Older sessions.** How a person lists the sessions a chat has had, and goes back to one.
- **Gateways that choose their own sessions.** Hermes keeps one session per sender, even in a group, so a
  group chat has several. OpenClaw puts every direct chat in one session unless its plugin arranges otherwise,
  so the plugin has to arrange one per chat. Whether the core should accept Hermes's split is still open; who
  may speak and approve in a gateway is settled
  ([D-084](decisions.md#d-084-the-core-decides-first-and-a-gateway-allows-what-the-core-lets-through)).
- **Threads.** Whether a thread people start inside a chat gets its own session. A subagent's thread does: its
  session names its `task` item
  ([D-121](decisions.md#d-121-a-subagent-is-a-thread-in-the-agents-own-group-with-nip-22s-tags-as-nip-22-defines-them)).

Raised in [issue 8](https://github.com/marmot-protocol/marmot-agents/issues/8).

### Q-08 How do several agent identities run together?

Decided: each harness install is its own Marmot identity, and so its own contact
([D-035](decisions.md#d-035-each-harness-install-is-its-own-identity-with-its-own-sessions)). What is open is
how several of them run on one machine and behave in one group. This needs much more product work.

The rough shape, not decided:

- **Who answers.** Decided: in a direct chat always, in a group only when mentioned or replied to
  ([D-075](decisions.md#d-075-in-a-group-the-agent-answers-when-mentioned-or-replied-to-in-a-direct-chat-always)),
  unless the owner sets that group to answer every message from those who may prompt there
  ([D-204](decisions.md#d-204-the-owner-can-set-a-group-to-answer-every-message-from-those-who-may-prompt)).
- **No loops.** Agents must not answer each other, and several must not answer at once.
- **Handing a chat over.** One agent having the floor in a group, and a handoff to another, as the connectors
  being replaced tried it: input, with what went wrong there, is in
  [issue 268](https://github.com/marmot-protocol/marmot-agents/issues/268).
- **The owner is not a required link.** Nothing forces an agent to state whose it is. An owner who wants to can
  say so in the agent's profile, for example "Max's Codex" in its name or description.

Still to work out:

- **One program or several.** Today each identity has its own process
  ([D-072](decisions.md#d-072-one-agent-identity-per-core-process-until-the-swap)), and that stays so until this is
  decided. One program on the machine could hold every identity instead, which is easier to run and
  to set up, provided each identity's keys and storage are kept apart. Or each identity could have its own
  program, as today. Leaning to one program.

  MDK supports both today ([`reference/mdk-multiple-identities.md`](reference/mdk-multiple-identities.md)). One
  process can run several accounts, each with its own encrypted databases, its own key and its own relay
  connections. But that separation is of files and data, not a security boundary: every running agent's key is
  in the same process memory, so a break-in to the program exposes all of them. With today's default store, each
  key is also a plain file beside the data it protects. So the choice is between easier running and stronger
  isolation, and where keys are kept matters more if one program holds them all.
- **How an agent knows another member is an agent.** Decided: a member that has sent a `session` item in the
  chat is one, and its messages are not prompts unless the owner lists it; nothing goes in the public profile
  ([D-175](decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts)).
  That mark proves nothing ([D-182](decisions.md#d-182-nothing-in-a-chat-proves-that-a-member-is-an-agent-or-whose-it-is));
  how an owner's app could know its own agents is [Q-33](#q-33-how-does-an-owners-app-know-an-agent-is-theirs).
  A limit on back-and-forth replies, for agents on today's connectors, which send no session item, is still open.
- **Every agent in a group reads everything.** A member receives every message, mentioned or not. Five agents
  in a group means five harness installs holding that chat.
- **Names.** The identity is per install, so Claude Code on a laptop and on a server are two contacts.
- **Setup.** Each identity has to be created, named and invited. It should take one step, not five.

### Q-33 How does an owner's app know an agent is theirs?

Nothing in a chat proves that a member is an agent, or whose it is: a session item is the agent's statement about
itself, and its `rights` are for display only
([D-182](decisions.md#d-182-nothing-in-a-chat-proves-that-a-member-is-an-agent-or-whose-it-is)). The owner's own
app could know, though, and that would let it mark the owner's agents, warn of a lookalike, and accept an invite
from one of them.

A proposal from [issue 4](https://github.com/marmot-protocol/marmot-agents/issues/4), not decided: the owner's app
pairs with each agent once, at setup, and keeps the agent's key in a private list synced only to the owner's own
devices. Nothing is published. The check is by key, never by name or picture. Open within it: how the pairing is
done, how the list is synced and kept private, what other members can learn of it (nothing, as proposed), and
whether the agent's side keeps a matching record of its owner's devices.

### Q-10 How are permissions changed from the chat?

D-010 wants this later. How a client learns who may prompt, so that it can show this before someone tries, is
decided: the chat's session item says
([D-176](decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve)). Coarse per-chat
overrides (`default`, `owner`, `everyone`) for `prompt` and `approve` are handled as core-owned settings on the
`session` item, changeable only by the owner via `kind 1202` `set`
([D-200](decisions.md#d-200-the-owner-can-override-who-may-prompt-and-approve-per-chat-with-default-owner-or-everyone),
accepted on 2026-12-11), following the pattern of
[D-203](decisions.md#d-203-the-owner-controls-the-core-from-the-chat-through-owner-only-settings-on-the-session-item).
Still open: per-person member pickers within a single chat (adding or removing individual members
without widening the whole chat to `everyone`).

### Q-25 Can something outside the chat and the harness start a turn?

The draft event model already records what started a turn: a person's message, the agent itself after
background work, or a control such as compaction. [Issue 6](https://github.com/marmot-protocol/marmot-agents/issues/6)
asks for one more: a tool on the owner's machine, such as a watcher for finished CI checks or a scheduled
check-in, that delivers a prompt into a chat's session.

It is not clear this is new. An agent that is building a feature can watch its own CI run as background work
and start a turn when it finishes, which the model already covers. The issue's author has been asked for a case
that the harness cannot handle itself.

If there is one, it is a new way in: whatever can submit a prompt gets the agent to act with the owner's
authority, without the checks on who may prompt
([D-010](decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)). It would have to be the owner's
alone, which makes it part of administration ([Q-05](#q-05-how-is-the-agent-administered)). Parked.

## Privacy and volume

### Q-11 What keeps sensitive output from spreading?

Settled for the pilot by
[D-136](decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group):
the agent's full activity goes only to the owner's two-person chat with it, and to the groups the owner lists in
the settings; every other chat is sent its words, its turns, what it asks, its errors and its session.

The owner sets a chat to one of these two levels from the chat, as a setting on its session item, and `default`
applies the rule above ([D-206](decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)). Still open: whether a chat gets more levels than these two, and
whether what a chat was not sent can be seen later.

### Q-12 How many events is too many?

A busy turn can produce hundreds of tool events. Each durable one is an encrypted group message. Whether some
activity should be combined, summarised, or sent as short-lived events is open.

Narrowed by
[D-136](decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group):
for the pilot a group is sent the full activity only when the owner lists it, so the question is now about the
owner's two-person chat and the groups listed. The owner can set any chat, their own included, to the reduced set
from the chat ([D-206](decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)), which sends less on a metered connection.
During a turn, the core holds back an edit of the session item that only changes how full the context window is,
until the fill moves by at least 5 percentage points
([D-198](decisions.md#d-198-the-session-item-carries-how-full-the-context-window-is-and-the-core-throttles-mid-turn-edits)).

One real number: in four days of one developer's use of Claude Code, a turn averaged about 12 tool calls,
7 reasoning blocks and 3.5 pieces of text, which is roughly 35 events if each tool call is sent twice. Those
were long, autonomous coding sessions; a short question would be far smaller.

### A proposal for Q-11 and Q-12, not decided

One filter could answer both: a setting the owner controls, per chat, for how much agent activity is sent.
[Issue 5](https://github.com/marmot-protocol/marmot-agents/issues/5) proposes three levels:

| Level | What is sent |
| --- | --- |
| Full | Everything. For the pilot, the owner's two-person chat and the groups the owner lists ([D-136](decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)) |
| Summary | Messages, approvals, questions, errors and turn results, plus one summary line per turn that is updated in place as the agent works |
| Final | Messages, approvals, questions and errors only |

The summary line is the strongest part. One item that keeps replacing itself ("ran 12 commands, edited 3 files")
would cut the volume a great deal, and it fits how items already replace their earlier state.

For the pilot, D-136 settled on two of these: every other chat is sent close to "Final", with the turn's start
and end and the session besides. [D-206](decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item) lets the owner pick either of the two for any chat. The
rest needs more product thinking before anything is decided. Points to work
out:

- **Can the detail be seen, or recovered later?** That matters to people. If a lower level means the detail is
  never sent, nobody can open it up afterwards, the owner included. The alternatives are to send it where only
  the owner sees it, which sits badly with
  [D-009](decisions.md#d-009-groups-are-first-class-and-every-member-sees-agent-activity), or to keep it on the
  agent's machine to be fetched on request.
- **Are three fixed levels the right shape?** It could equally be a choice per kind of item.
- **Gateways already have their own setting.** Hermes and OpenClaw each decide how much tool activity they send.
  A filter in the core would sit on top of theirs, and the two should not fight.
- **It depends on how events are carried**, which is not designed yet.

## The repository and the move from MDK

### Q-28 How does someone know a release is genuine?

MDK's old agent releases (`wn-agent-v*`, the last `wn-agent-v0.24.0-rc.1`) were published with a checksum file
beside each download. A checksum catches a broken download, not a replaced one: whoever can replace a release
file can replace its checksum too. The releases carry no signature or attestation. This repository's releases
are the same: each has a `SHA256SUMS` file and a `latest.json` manifest, and no signature on its files; only the
stable release tags must be signed
([D-166](decisions.md#d-166-per-track-releases-compatibility-manifests-and-protected-release-tags)). Signing this
repository's releases will be needed eventually, and it must come before any kind of automatic update. The update
check only reports newer releases and installs nothing
([D-210](decisions.md#d-210-the-owner-can-turn-on-a-daily-check-for-newer-releases-shown-in-the-status-notice)).
Not scheduled. Raised in [issue 12](https://github.com/marmot-protocol/marmot-agents/issues/12).

### Q-20 What do the apps need?

Rich rendering needs work in the White Noise apps. White Noise Android builds its own side and has said what it
wants first (issue #45), in this order:

1. Each chat's turn state in the chat list: working, waiting for an answer, failed, or finished since last looked.
2. Approval and question cards that send kind 1202 answers, with their alerts.
3. The session item: settings, actions, slash commands and the shared controls, with the title, the rights and
   the first item on joining ([D-175](decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts),
   [D-176](decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve),
   [D-177](decisions.md#d-177-the-session-item-carries-the-sessions-title-its-project-comes-later-to-full-activity-chats-only)).
4. Tools, reasoning and plans, folded under the turn's line.
5. Subagent threads.

It moves to the new shape of kind 1202 when MDK does, with no period of both. What White Noise iOS needs first,
and when each app ships it, is open.
