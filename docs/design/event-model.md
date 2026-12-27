# The event model

Status: draft 0. The principles are decided
([D-007](../decisions.md#d-007-one-shared-event-vocabulary),
[D-008](../decisions.md#d-008-pass-everything-through)), and so is which chats are sent which types for the pilot
([D-136](../decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group), [D-206](../decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)). Everything else on this page is a proposal: the item
types, the fields and the rules. It is no longer a guess, though. The drivers apply it to 192 recorded sessions
from every harness, and every native message either becomes an agent event or is deliberately not sent.
See [Checked against real sessions](#checked-against-real-sessions). The open points are
[here](../open-questions.md#the-event-model).

This is the most important design in the project. Every driver produces these events and every client draws
them.

## The idea

A harness emits its own events in its own format. A driver turns each one into a **Marmot agent event** with
three parts.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/event-dark.svg">
  <img alt="A native harness event becomes one Marmot agent event with three parts: an item type from the shared vocabulary, a plain rendering any client can show, and the untouched native payload." src="../images/event-light.svg">
</picture>

| Part | What it is | Who uses it |
| --- | --- | --- |
| Item type | One of a small shared list | Clients, to choose how to draw it |
| Plain rendering | A title and some text | Any client, including one that does not know the item type |
| Native payload | The harness's own event, unchanged | Clients that want to show more for a harness they know |

Marmot chat already works this way for ordinary messages: people send unsigned Nostr-shaped events of kinds that
clients know how to render. Agent events extend that set.

## The eleven item types

| Type | What it shows |
| --- | --- |
| `turn` | A turn started or ended, who or what started it, how it ended, and what it used |
| `message` | Text the agent says to the people in the chat |
| `reasoning` | The agent's thinking, when the harness provides it |
| `tool` | A tool the agent used. Its `kind` says which sort: `command`, `edit`, `read`, `search`, `fetch`, `mcp`, `subagent` or `other` |
| `approval` | The agent wants permission for one action, with the choices offered |
| `question` | The agent asks the person something |
| `plan` | The agent's plan or to-do list |
| `task` | Work that runs beside a turn or outlives it: a subagent, a background job |
| `notice` | Compaction, the agent waiting, a retry, a warning, a model change, the output of a command |
| `error` | Something failed outside any one item |
| `session` | A session with the harness: what it is, and the settings, actions and slash commands it offers |

`session` is the newest, added on 2026-11-18 ([D-030](../decisions.md#d-030-a-session-is-an-item-the-eleventh-type)).
Every driver produces it. What the recordings showed about it is in
[answers and controls](answers-and-controls.md#checked-against-the-recordings).

A command, a file edit and a web search are all the `tool` type, told apart by `kind`. One harness reports them
as separate things and the other as one generic tool call; a single type with a kind fits both.

**Not every chat is sent every type.** For the pilot, the owner's two-person chat with the agent, and the groups
the owner lists, are sent everything. Every other chat is sent `turn`, the agent's own `message`, `approval`,
`question`, `error`, `session` and a harness's `notice` that settles a request; not `reasoning`, `tool`, `plan`,
`task`, another `notice`, nor a subagent's `message`, and each item without its `native` payload. The core
decides, not the driver, which produces every event as before
([D-136](../decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)). The owner
can set any chat, their own two-person chat included, to either set from the `activity` setting on its session item
([D-206](../decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)).

## An agent event

| Field | Meaning |
| --- | --- |
| `harness` | Which harness produced it |
| `session` | The harness's session |
| `turn` | The turn it belongs to |
| `subagent` | For a subagent's work: its `task` item, in the same session. The core puts the event in that subagent's thread ([D-142](../decisions.md#d-142-how-subagent-threads-are-built); provisional) |
| `item` | The item's id. It stays the same for the life of the item |
| `seq` | Order within the session |
| `type` | One of the item types |
| `state` | `running`, `waiting`, `done`, `failed`, `declined` or `cancelled` |
| `title` | A few words: "Running a command", "Allow this command?" |
| `text` | The plain rendering, readable on its own |
| `body` | Fields that depend on the item type |
| `native` | The harness's own message: its kind and its payload |

**An item changes by being sent again.** A tool call is sent when it starts, with state `running`, and again when
it finishes, with state `done` and its output. The second event has the same `item` and replaces the first. A
client always draws the latest one.

**`waiting` means a person is needed.** An approval or a question is `waiting` until someone answers.

## One turn, as events

This is a real recording, [`codex/approval_allowed`](../../fixtures/recordings/codex/approval_allowed.jsonl),
translated by the Codex driver. Sixty-one native messages become twelve events. The four `session` events, the
session item and its edits, are left out here, and so are ids, native payloads, repeated fields and the shell
wrapper around the command.

| # | Type | State | Title | Text |
| --- | --- | --- | --- | --- |
| 1 | `turn` | `running` | Working | |
| 2 | `message` | `done` | Message | I'll run `python3 greet.py` and report its output. |
| 3 | `tool` | `running` | Running a command | `python3 greet.py` |
| 4 | `approval` | `waiting` | Allow this command? | `python3 greet.py` |
| 5 | `approval` | `done` | Allow this command? | Answered: Allow once |
| 6 | `tool` | `done` | Ran a command | `python3 greet.py` |
| 7 | `message` | `done` | Message | It printed: Hello, world |
| 8 | `turn` | `done` | Finished | |

Events 4 and 5 are the same item, and so are 3 and 6. A chat therefore shows six things for this turn, two of
which changed while the person watched.

To see any recording this way, read the events that are kept beside it:

```sh
jq -r '[.type, .state, .title, .text] | @tsv' fixtures/recordings/claude/expected/question.jsonl
```

## What each type carries

Only the fields in `body` differ.

| Type | Body |
| --- | --- |
| `turn` | `started_by`: `user`, `agent` or `control`. On ending: `duration_ms`, `usage`. Whether there is a fourth source, something on the owner's machine outside the harness, is [Q-25](../open-questions.md#q-25-can-something-outside-the-chat-and-the-harness-start-a-turn) |
| `message` | `phase`: `commentary` or `final`, when the harness says. `parent`, for a subagent's message |
| `reasoning` | Nothing beyond the text |
| `tool` | `kind`, `name`. For a command: `command`, `cwd`, then `exit_code`, `duration_ms`, `output`. For an edit: `changes`, each with a path and a diff. For a search: `query`. For a file read, such as an image: `path`. Otherwise `input` and `output`. When it failed: `error`, when the harness says why |
| `approval` | `subject`: the item awaiting permission. `choices`: each with an `id`, a `label` and an `effect` of `allow` or `deny`. Once answered: `answer` |
| `question` | `answer_via`: `request` or `message`. `questions`: each with an `id`, the `text`, `options`, whether `multiple` selections are allowed, whether free text is allowed, and whether the answer is `secret`. Once answered: `answer` |
| `plan` | `text`, or `entries` each with a text and a state |
| `task` | `kind`, `description`, `subject`. A `usage` once known, and whether a person can write to the subagent ([D-123](../decisions.md#d-123-stop-and-writing-in-a-subagents-thread)), are not built |
| `notice` | `kind`: `compaction`, `waiting`, `retry`, `warning`, `model_changed`, `command_output`, `refused` ([D-077](../decisions.md#d-077-a-refused-notice-says-why-something-was-not-acted-on)), and `status`, which the core sends in the owner's two-person chat alone ([D-199](../decisions.md#d-199-the-core-reports-its-liveness-in-one-status-notice-in-the-owners-two-person-chat), provisional). For `waiting`, `duration_ms`: how long. For `refused` and `model_changed`, a `reason`. For `status`, `liveness`: `status` (`running` or `stopped`), `updated_at` (Unix seconds) and `heartbeat_secs`, and `updates`, what has a newer stable release, when the owner turned the update check on ([D-210](../decisions.md#d-210-the-owner-can-turn-on-a-daily-check-for-newer-releases-shown-in-the-status-notice), provisional) |
| `error` | What was being attempted (`request`), the harness's error `code`, and `will_retry`, whether the harness will try again itself, when it says |
| `session` | `harness_version`. `settings`: each with an `id`, a `label`, its `value`, the `options` it accepts when the harness says, display labels for them in `option_labels` ([D-201](../decisions.md#d-201-session-settings-carry-optional-display-labels-alongside-raw-wire-option-values)), whether changing it needs the right to approve, and `owner_only` on the core's own settings, which an app offers to the owner alone ([D-207](../decisions.md#d-207-a-session-items-setting-says-when-only-the-owner-may-change-it)). `actions`: each with an `id`, a `label` and a `description`. `commands`: each with a `name`, a `description` and a `hint`. `rights`: who in the chat may `prompt` and who may `approve`, each `everyone` or members' keys ([D-176](../decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve)). `title`, when the harness gives one ([D-177](../decisions.md#d-177-the-session-item-carries-the-sessions-title-its-project-comes-later-to-full-activity-chats-only)). The owner's optional `label`, and the `owner`'s key when the owner chooses ([D-175](../decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts), [D-179](../decisions.md#d-179-the-owner-shown-in-a-session-item-is-a-field-of-the-item-not-a-p-tag)). `capabilities`: optional object with `interrupt`, `mid_turn` (`fold`, `restart` or `queue`) and `files_in` (`none`, `images` or `any`), filled in by the core from the driver's capabilities ([D-196](../decisions.md#d-196-the-session-item-carries-whether-the-agent-can-stop-what-a-message-during-a-turn-does-and-which-files-it-reads), provisional). `context`: optional object with `used` and `size` in tokens, filled in by Codex, ACP and Claude Code drivers when their harness reports both numbers and throttled mid-turn by the core ([D-198](../decisions.md#d-198-the-session-item-carries-how-full-the-context-window-is-and-the-core-throttles-mid-turn-edits), provisional). The first one in a chat is the core's, sent when the agent joins, `done` and naming no session |

## Answers and controls

People act on the agent in two ways.

**Answers** respond to something the agent asked: an `approval` or a `question`. An answer names the item it
answers and the choice or choices made, by id.

**Controls** are things a person does unprompted: interrupt, start a new session, change a setting such as the
model.

How they are carried, what the rules are and who may send which is decided:
[`answers-and-controls.md`](answers-and-controls.md). The `session` item tells an app what a harness lets it
set and do.

## What a driver has to do

The recordings turned several vague intentions into rules. A driver that skips one of these produces events that
look right and are wrong.

1. **Give every choice its own id, and keep the harness's value.** A Codex decision can be an object. The id on
   the wire is never the native value.
2. **Offer the choices the harness accepts, not only the ones it lists.** Codex accepts "decline" without
   listing it, and lists nothing at all for a file change.
3. **Close open items when a turn ends, and close the turn when the harness stops.** An interrupted Codex
   command never reports that it stopped, and a harness that is killed mid-turn sends nothing at all.
4. **Recognise questions and plans that arrive as tool calls, or twice.** Claude Code asks questions and proposes
   plans through tools. Hermes sends a question in a structured form and again as text. Each becomes one
   `question` or `plan`, not two things.
5. **Decide the kind of a tool call.** Claude Code gives only a tool name.
6. **Say what started a turn.** A turn can follow a person's message, the agent's own background work, or a
   control such as compaction.
7. **Read failure from the right place.** Claude Code reports a failed turn with a subtype of `success` and an
   error flag.
8. **Ask for reasoning.** Claude Code sends empty thinking blocks unless summarised thinking is switched on.
   Codex sent none in any recording.
9. **Never show a secret answer to the group.** A Codex question can be marked secret. It can be answered from
   the chat only in a two-person chat
   ([D-041](../decisions.md#d-041-a-secret-answer-is-accepted-only-in-a-two-person-chat)). Once such a
   question is no longer waiting, its events carry no native message, because the message that records the
   answer, the client's reply to Codex's request, holds it. If it was answered, they say so, and never what
   the answer was ([D-056](../decisions.md#d-056-a-secret-question-carries-a-native-message-only-while-it-is-waiting)).
10. **Send the permission settings again when resuming a session.** A Codex thread resumed without them came
    back with a wider sandbox than it started with.
11. **State what is never sent.** About half of all native traffic is partial text, and a quarter more is
    bookkeeping. Each driver lists the native messages it drops.

## Checked against real sessions

This was checked with a prototype, a translator for every harness in Python, before the drivers were written and
beside them until 2026-12-27. The drivers now give the same events without it
([D-242](../decisions.md#d-242-each-drivers-replay-test-writes-its-expected-events-and-the-python-prototype-is-gone)).
Commit `24fdcab4` still holds it. What it gave at the end:

| | |
| --- | --- |
| Recordings | 125: 29 Codex, 30 Claude Code, 27 Hermes, 39 OpenClaw |
| Native messages | 15,942 |
| Agent events produced | 1,458 |
| Native messages with no rule | 0 |
| Items left open at the end of a recording | 0 |

The events by type: 429 `turn`, 328 `session`, 222 `message`, 211 `tool`, 159 `notice`, 74 `approval`,
13 `question`, 12 `task`, 6 `error`, 2 `plan`, 2 `reasoning`.

The 67 recordings of Pi and of the ACP agents (OpenCode, Goose, Cursor and Antigravity) are not in these figures.
None of their native messages is left without a rule either.

The `session` type was added on 2026-11-18, with 33 more recordings to test it and the controls. Its 328
events are 130 sessions and 198 edits. The paragraphs below describe the first 90 recordings. See
[answers and controls](answers-and-controls.md#checked-against-the-recordings).

**A gateway fits, with less to say.** Hermes was added after the two coding harnesses, as a check that the ten
types are not shaped around them. Its 2,618 native calls became 120 events with no new type needed. But it uses
only five of the ten: `turn`, `message`, `notice`, `approval` and `question`. It produces no `tool` items at all,
because Hermes gives a platform a formatted line of text about a tool, not the tool call. Those lines can only
become notices, and 51 of its 120 events are notices. See
[`../reference/hermes-messages.md`](../reference/hermes-messages.md).

**A second gateway fits, and four things sat badly.** OpenClaw was added last. Its 3,655 recorded lines became
150 events, with no new type and no new state. It uses eight of the ten types; no `plan` and no `task` was
seen. Unlike Hermes it reports a tool call as a tool call, so 34 of its events are `tool` and none of its tool
activity had to become a notice. The translator goes by fields and by the order of calls, never by OpenClaw's
wording. What sat badly:

| Seen in OpenClaw | What the prototype did |
| --- | --- |
| The agent reacts to a message, or deletes one it sent, through its message tool | Left both as `tool` items of kind `other`. No item type says the agent acted on the chat, and nothing says an earlier item is gone |
| OpenClaw answers a slash command itself, with no run | A `notice` with an empty `turn`. Five of the six notices belong to no turn |
| A run ends with one word, `completed` or `failed` | A `turn` with no duration and no usage. One run failed before it was reported as started, so its turn is `failed` and was never `running` |
| A denied command is reported as failed, and as denied one call later | The `tool` item is sent as `failed`, then again as `declined`, in two recordings of three |

A question that nobody answered in time closes as `cancelled`; there is no state for "expired". Detail and
counts: [`../reference/openclaw-messages.md`](../reference/openclaw-messages.md#through-the-prototype-translator).

**What changed since the first proposal**

| Finding | Change |
| --- | --- |
| Commands, edits and searches are separate items in one harness and one generic tool call in the other | One `tool` type with a `kind` |
| Background tasks are common in real use and had no item | The `task` type, which also covers subagents |
| Codex offers an object as a decision, and accepts decisions it did not list | Driver-assigned choice ids, and rule 2 above |
| A Codex question can be a field on an ordinary message | `answer_via` on a question |
| A question can hold several questions, allow several selections, or be secret | `questions` is a list; `multiple` and `secret` on each |
| Compaction is a turn of its own in Codex; background work starts a turn in Claude Code | `started_by` on a turn |
| Steering stays in the turn for Codex and ends it for Claude Code (since [D-212](../decisions.md#d-212-claude-code-folds-a-message-sent-during-a-turn-into-it), Claude Code folds it too) | A message sent during a turn goes to the harness as it is; the driver reports what happened to the turn |

Detail and evidence for each: [`../reference/harness-messages.md`](../reference/harness-messages.md).

**What is still unchecked**

- A to-do list from any harness but Cursor. Its `plan` recording has one of three steps that changes during the turn, so
  `plan` with `entries` is checked on that. The drivers read the lists of Codex, Claude Code and ACP too, but no
  recording has one.
- Reasoning, beyond two recordings.
- Failures other than a bad model: a rate limit, an expired sign-in, a crash.
- Volume. In one developer's real use a turn averaged about 12 tool calls, 7 reasoning blocks and 3.5 pieces of
  text. With each tool call sent twice that is roughly 35 events per turn
  ([Q-12](../open-questions.md#q-12-how-many-events-is-too-many)).

## What is deliberately not in the model

- **The meaning of a choice.** "Allow once" and "Allow for this session" are the harness's concepts. A choice
  carries a label and whether it allows or denies; nothing more.
- **Guarantees about what the harness did.** An answer was delivered to the harness. What happened next arrives
  as the harness's own later events.
- **Layout.** There are no cards, columns or styling instructions. Clients decide how each item looks.

## Not designed yet

- **A file as part of the agent's work.** A file the agent sends goes to the chat as an ordinary attachment,
  tagged with its turn, and has no item
  ([D-090](../decisions.md#d-090-an-agent-sends-a-file-as-an-encrypted-attachment-from-an-allowed-folder)).
  The tool call that sent it shows as a `tool` item. An item that shows the file within the agent's work is
  not designed.
- **How an event is carried, and size limits.** Decided; see [`event-carrier.md`](event-carrier.md). The
  exact tags are not fixed.
- **The exact tags of an answer and of each control.** Their shape is decided; see
  [`answers-and-controls.md`](answers-and-controls.md).
