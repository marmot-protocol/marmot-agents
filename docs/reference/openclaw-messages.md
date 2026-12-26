# Reference: what OpenClaw hands a channel plugin

This page is detailed on purpose. It records what the OpenClaw agent runtime gives a channel plugin, taken from
real sessions, and what that means for the OpenClaw connector and the socket protocol.

OpenClaw is a gateway, like Hermes: an agent runtime with its own chats, users and sessions, where a channel
plugin is how a chat network plugs in. Hermes is covered in [`hermes-messages.md`](hermes-messages.md), and
the coding harnesses in [`harness-messages.md`](harness-messages.md).

## Sources

| Source | What it is |
| --- | --- |
| [`fixtures/recordings/openclaw`](../../fixtures/recordings/README.md#openclaw) | 26 scripted sessions, recorded on 2026-11-17. 13 more, recorded on 2026-11-18, are covered in [Controls and sessions](#controls-and-sessions) only |
| OpenClaw | Release 2026.11.5 (build `e13cf15`), the newest stable release on that day |
| Model | `z-ai/glm-5.3-flash:free` through an OpenAI-compatible endpoint |
| Recorder | [`tools/record/openclaw`](../../tools/record/README.md#openclaw): a channel plugin that plays a scripted chat and records every call in both directions |

Limits of this evidence:

- One OpenClaw version, one model, one run of each scenario. Treat each finding as a lead to confirm, not a law.
- **The recorder asks for everything.** It registers every progress callback OpenClaw offers, and its container
  switches on tool summaries, reasoning and block streaming, which a fresh OpenClaw leaves off. One scenario,
  `tool_call_plain`, records the opposite: no callbacks and the defaults.
- **In OpenClaw the plugin drives the receive path.** The recorder is one way to write it. Where a finding
  depends on a choice the recorder made, this page says so.
- The model is the free route of the model used for Hermes. The plain model id began refusing every request
  part-way through the work. `model_refused` records that refusal on purpose.
- Not exercised: media, polls, threads, reactions from users, scheduled jobs and heartbeats, subagents,
  compaction, plans, plugin approvals, approval expiry, several accounts, the pairing code exchange, native
  command menus and live draft previews. Scheduled jobs, subagents and sent media were tried later, without a
  recording: see
  [What OpenClaw sends that is not a reply](#what-openclaw-sends-that-is-not-a-reply).

## How a channel plugs in

A plugin is a package with a manifest. It registers a channel: a bundle of optional parts called adapters, for
configuration, sending, message actions, approvals, prompt hints, and starting an account.

OpenClaw starts an account by calling `gateway.startAccount`. The call carries a **channel runtime**: the
plugin's handle on OpenClaw. From then on the plugin does the receiving. For each chat message the recorder
made four calls:

| Call | What comes back |
| --- | --- |
| `routing.resolveAgentRoute` | Which agent and which session this chat belongs to |
| `inbound.ingress.resolveStable` | Whether this sender may run the agent here, with a reason |
| `inbound.buildContext` | The message as OpenClaw will see it: text, sender, chat, reply, command rights |
| `inbound.run` | Runs the turn. It finishes when the turn does |

This is the first difference from Hermes. Hermes takes one event and decides everything inside. OpenClaw makes
the decisions, but **the plugin asks for each one and acts on it**.

Everything comes back two ways: as callbacks handed to `inbound.run`, and as calls on the plugin's adapters.

## What OpenClaw called

1,655 calls in 26 sessions. The plugin made 162 calls of its own for 41 scripted messages and 4 presses.

| Call | Count | What it is |
| --- | --- | --- |
| `inbound.log` | 304 | Progress of the receive path: ingest, assemble, record, dispatch, finalize |
| `dispatcher.onReplyStart` | 225 | "The agent is working", repeated every six seconds |
| `messaging.normalizeTarget`, other `messaging.*` | 177 | Asks the plugin to tidy or check a chat address |
| `deliver` | 86 | A message to post in the chat. See below |
| `dispatcher.onDeliverySettled`, `onIdle`, `onSettled`, `onCleanup` | 232 | Delivery bookkeeping |
| `onPartialReply` | 54 | The reply so far, while the model is still writing |
| `onItemEvent` | 53 | A tool started, changed or ended |
| `onToolResult` | 51 | A formatted line about a tool |
| `onAssistantMessageStart` | 48 | The model began a message |
| `onModelSelected` | 35 | The provider, model and thinking level for the turn |
| `groups.resolveRequireMention` | 34 | Asks whether this group needs a mention |
| `actions.describeMessageTool`, `agentPrompt.messageToolHints` | 64 | Asks what the channel can do, to tell the agent |
| `onTypingController` | 33 | Hands over an object for controlling the typing signal |
| `onPreparedAgentRunStart` | 30 | A run began, with its run id and session |
| `onAgentRunTerminalOutcome` | 29 | A run ended: `completed` or `failed` |
| `onToolStart` | 27 | A tool call, with its name and arguments |
| `onObservedReplyDelivery`, `onBlockReplyQueued` | 53 | Delivery bookkeeping |
| `gateway.startAccount`, `gateway.abort` | 26 each | The account started; OpenClaw asked it to stop |
| `onCommandOutput` | 18 | Output, exit code and duration of a command |
| `onReasoningEnd` | 12 | The model finished thinking |
| `message.send.payload` | 10 | A message OpenClaw sends on its own, outside a turn |
| `actions.supportsAction`, `actions.handleAction` | 11 | The agent used the message tool |
| `approvalCapability.*` | 8 | Approval hooks, when the plugin claims them |
| `onReasoningStream` | 5 | The model's thinking so far |
| `onApprovalEvent` | 4 | An approval was denied or failed |

Registered and never called: `onAgentRunStart`, `onFollowupQueueDisposition`, `onVisibleWorkSessions`,
`onReplyStart`, `onTypingCleanup`, `onReasoningProgress`, `onNarrationUpdate`, `onPlanUpdate`, `onPatchSummary`,
`onCompactionStart`, `onCompactionEnd`, `onQueuedFollowupAdmitted`, `onQueuedFollowupSettled`, the dispatcher's
`onError` and `onSkip`, the three typing callbacks, `message.send.text`, `message.send.media`, the heartbeat
typing calls, the pairing notice and the security lookups. OpenClaw does call `message.send.text` and
`message.send.media`, only in no recorded scenario: see
[What OpenClaw sends that is not a reply](#what-openclaw-sends-that-is-not-a-reply).

## Replies arrive through one callback, in three kinds

`deliver(payload, info)` is the one callback a plugin must supply. `info.kind` says what the payload is.

| Kind | Count | What it carried |
| --- | --- | --- |
| `tool` | 51 | 25 lines for a tool starting, 24 for a tool ending with its output, 2 questions |
| `block` | 26 | A finished block of the agent's reply. Every agent answer but one arrived this way |
| `final` | 9 | 3 acknowledgements of `/approve`, 2 command outputs, 2 errors, 1 stop notice, and 1 agent answer |

**With block streaming on, the agent's answer never arrives as `final`.** The one `final` that is an agent
answer comes from `tool_call_plain`, which switches block streaming off. The Marmot plugin in MDK passes on
`final` only and disables block streaming (read in its source), which is consistent with this.

The payload is an object, not a string. Fields seen:

| Field | Seen on |
| --- | --- |
| `text` | Every delivery |
| `isError` | The two model errors |
| `presentation` | The two questions and the `/status` output: blocks of text, buttons and a table |
| `presentationTextMode` | With `presentation`; the value was `fallback`, meaning `text` holds the same content as plain text |
| `channelData` | The two questions: the question id and the option values |
| `audioAsVoice`, `replyToTag`, `replyToCurrent` | Set to false on replies |

For a `block`, and for the one `final` that is an agent answer in the 2026.11.5 recordings, `info` also carries
`assistantMessageIndex`, the position of the model message it came from. None of the eight `final` deliveries that
OpenClaw wrote itself carries it. (Observed on 2026-12-18 against OpenClaw 2026.12.18-beta.1: OpenClaw can also
deliver a final assistant reply with `kind: "final"` and no `assistantMessageIndex`, so the plugin falls back to
treating an unindexed, non-status-notice `final` with content as an assistant message when no command is pending for
that run.)

## Tool activity is structured

This is the largest difference from Hermes, which gives a platform formatted lines and nothing else. In
`tool_call` the agent ran one command. The plugin was told, in order:

```text
onItemEvent     kind tool, name exec, phase start, status running, title "Exec print text", toolCallId …
onToolStart     name exec, phase start, args {"command": "echo recorder-demo"}, toolCallId …
deliver (tool)  `print text`
onCommandOutput phase delta, output "recorder-demo", status running
onItemEvent     phase end, status completed
onCommandOutput phase end, output "recorder-demo", status completed, exitCode 0, durationMs 410, cwd …
deliver (tool)  `print text` followed by the output in a code block
```

| Callback | Fields |
| --- | --- |
| `onToolStart` | `toolCallId`, `name`, `phase` (`start`, `update`), `args`: the arguments the model gave |
| `onItemEvent` | `itemId`, `toolCallId`, `kind`, `name`, `title`, `meta`, `phase` (`start`, `update`, `end`), `status` (`running`, `completed`, `failed`, `blocked`), `commandBearing` |
| `onCommandOutput` | `toolCallId`, `name`, `phase` (`delta`, `end`), `status`, `output`, `exitCode`, `durationMs`, `cwd` |
| `onToolResult` | A payload like those of `deliver`: the same formatted line |
| `onApprovalEvent` | `phase` (`resolved`), `kind` (`exec`), `status` (`denied`, `failed`), `toolCallId`, `message` |

Tools seen through `onToolStart`: `exec` 11 times, `message` 5, `ask_user` 4, `dispatch_action` 4, `edit` 2 and
`write` 1. `dispatch_action` is a wrapper: in the question scenarios each `ask_user` call arrived twice, once as
`dispatch_action` with the real tool inside its arguments and once as `ask_user`.

For tools that are not commands there is no result callback with fields. The result arrives only as text, in
`onToolResult` and in the `tool` delivery. In `reply` the agent wrote a file: `onToolStart` carried the path
and the content, and the outcome came as the line `Successfully wrote 48 bytes to …`.

**The same activity arrives three times**: as structured callbacks, as `onToolResult`, and as `tool`
deliveries. A plugin must pick one.

**None of this arrives unless the plugin asks.** `tool_call_plain` makes the same request with no callbacks
registered and OpenClaw's defaults. The plugin received exactly one call that mattered: `deliver` with the
answer, kind `final`.

## Text while it is being written, and thinking

- `onPartialReply` carries the reply so far, growing: `R`, then `Ran it — the output was: recorder-demo`.
  54 calls in 19 recordings.
- `onReasoningStream` carries the model's thinking so far, in the same way. It was called only in `reasoning`,
  which sets reasoning to `stream`. With reasoning set to `on`, as in every other scenario, the plugin got
  `onReasoningEnd` and no thinking text. Why `on` produced none is not established.

## Sessions: one for each group, and one for all direct chats

OpenClaw names the session when the plugin asks for a route. Two names were seen:

```text
agent:main:recorder:group:family     37 times, for every message in the group
agent:main:main                       4 times, for every direct message
```

- **A group is one session, whoever writes.** In `two_senders` Alice told the agent her favourite animal and
  Bob asked what it was. The answer came in four seconds. Hermes, with a session for each sender, took six
  minutes.
- **All direct chats share one session by default.** The route result says `dmScope: "main"`. In
  `two_direct_messages` Alice and Bob wrote from separate direct chats. Both were routed to `agent:main:main`,
  with the same session id, and Bob's turn started at sequence 7 of the same transcript. Asked what the last
  person had said, the agent refused: "I can't share what someone else told me in their own conversation".
  That refusal was the model's choice, not a barrier in OpenClaw.

The plugin chooses what it reports as a direct chat. The Marmot plugin in MDK reports every conversation as a
group, so each gets its own session (read in its source, not recorded here).

## Who sent it, and where

OpenClaw knows only what the plugin puts in the context. The recorder supplied the sender's id and name, the
chat's id, kind and label, the message id, and the id of the message replied to. `inbound.buildContext`
turned that into the fields OpenClaw uses: `SenderId`, `SenderName`, `From`, `To`, `ChatType`, `ChatId`,
`ConversationLabel`, `GroupSubject`, `MessageSid`, `ReplyToId`, `WasMentioned`, `CommandAuthorized`.

One detail found while building the recorder, not in a committed recording: for a group, `from` must name the
group, in the form `<channel>:group:<id>`. When the recorder passed the sender there, OpenClaw asked the
plugin about a group named after the sender.

## A reply works from the id alone

In `reply` Alice sent three messages, each with a code. Bob replied to the middle one and asked which code it
held. The plugin supplied only the id of the message replied to. The agent answered with the right code.
The recording cannot show how OpenClaw told the model which message was meant; that it puts message ids in
the prompt is inferred.

In `reply_quoted` the plugin also supplied the quoted text and its author, in a chat with no history. The
context then carried `ReplyToBody`, `ReplyToSender` and `ReplyToIsQuote`, and the agent answered from the
quote.

Hermes needed the quote; with the id alone it had to search past sessions.

## OpenClaw decides who may speak, and the plugin acts on it

The plugin hands the resolver the sender, the chat, and the channel's settings: a policy for direct chats, a
policy for groups, and the allow-lists. The result has an `admission`, a `decision`, a `reasonCode` and the
gate that decided.

| Scenario | Admission | Decision | Reason |
| --- | --- | --- | --- |
| 38 messages that ran | `dispatch` | `allow` | `activation_allowed` |
| `not_allowed`: Mallory, with only Alice on the group's list | `drop` | `block` | `group_policy_not_allowlisted` |
| `pairing`: Mallory in a direct chat, under the pairing policy | `pairing-required` | `pairing` | `dm_policy_pairing_required` |
| `not_mentioned`: Alice, in a group that requires a mention | `skip` | `allow` | `activation_skipped` |

In the three cases that did not run, OpenClaw did nothing further. No reply, no notice, no call on the plugin.
What happens next is the plugin's choice, and the recorder chose to do nothing. Alice's next message in
`not_allowed` and `not_mentioned` was answered normally.

So a disallowed sender is silent here as with Hermes, but for a different reason. Hermes drops the message
inside itself. OpenClaw returns a verdict with a reason, and the plugin could tell the person.

The same result says whether the sender may use commands (`commandAccess.authorized`). The plugin passes that
on as `CommandAuthorized`.

## Approvals

OpenClaw can ask before running a command. The scenarios set its command mode to `ask`, which asks about any
command not on its allow-list.

**By default nothing reaches the chat.** In `approval_not_forwarded` the command waited. The plugin was told
the tool had started and then nothing: no prompt, no approval call. The command was still waiting when the
recording ended 60 seconds later; it then failed with `approval-request-failed`.

**With forwarding switched on, the prompt arrives as a message.** The owner sets `approvals.exec` in
OpenClaw's configuration to forward approvals to the chat they came from. The plugin then receives
`message.send.payload` with the prompt as text and this beside it:

| Field of `channelData.execApproval` | Value in the recording |
| --- | --- |
| `approvalId` | An id for this one approval |
| `approvalSlug` | Its first eight characters |
| `approvalKind` | `exec` |
| `agentId`, `sessionKey` | The agent and session it belongs to |
| `allowedDecisions` | `allow-once`, `allow-always`, `deny` |
| `state` | `pending`, and later `resolved` |

The text says `Reply with: /approve <id> allow-once|allow-always|deny`, and that it expires in 30 minutes.

**It can be answered as a chat message.** In `approval_allowed` and `approval_denied` Alice sent
`/approve <id> allow-once` or `deny`. Within a tenth of a second OpenClaw sent `✅ Exec approval allowed once.
Resolved by Chat approval (recorder:alice).` Its reply to the command itself, `✅ Approval allow-once submitted
for <id>.`, came last: 12 to 13 ms after the waiting turn had ended, in all three recordings that use
`/approve`.

**Or by a press, if the plugin claims an approval capability.** In `approval_cards_allowed` and
`approval_cards_denied` the plugin claims one. OpenClaw then:

1. Calls `approvalCapability.render.exec.buildPendingPayload` with the whole request, so the plugin can draw
   its own card: `id`, `createdAtMs`, `expiresAtMs`, and a `request` with `command`, `cwd`, `host`, `security`,
   `ask`, `resolvedPath`, `commandAnalysis`, `allowedDecisions`, `agentId`, `sessionKey`, `runId`,
   `toolCallId`, and where the turn came from (`turnSourceChannel`, `turnSourceTo`, `turnSourceAccountId`).
2. On a press, calls `approvalCapability.authorizeActorAction` with the account, the sender's id and the kind
   of approval. **OpenClaw asks the plugin whether this person may approve.** The recorder said yes.
3. Returns the outcome to the plugin: `applied`, and the approval with its `status`, `decision` and `resolver`.
4. Calls `buildResolvedPayload`, and sends the "resolved" message.

Without the capability a press is refused. In `approval_press_unclaimed` the same press returned
`approval not found`. The `/approve` message sent afterwards worked.

In every form the agent is told the outcome and carries on. After a denial the tool result reads `Exec denied
(… user-denied) … an operator declined this execution approval`, `onApprovalEvent` reports `denied`, and the
agent said the command had not run. No `onApprovalEvent` was seen for an approval that was allowed, or when
one was requested.

## A question is structured, and must be answered through its own call

The agent has an `ask_user` tool only when the plugin declares that it supports question buttons. Both
question scenarios declare it.

The question arrives as a `tool` delivery with three forms of the same thing:

```text
text          Question for you: … 1. Hello  2. Hi … Reply with the number, the option text, or your own answer.
presentation  blocks of text, and buttons: Hello, Hi, Other…
              each button has an action: {type: "question", questionId, optionValue}
channelData   askUser: {questionId, optionValues: ["Hello", "Hi"]}
```

- **Answered by a press** (`question`): the plugin called `questionGatewayRuntime.resolveOption` with the
  question id, the option and the sender. It returned `answered`. The tool result reached the agent at once
  and it replied `Hello`.
- **Answered by a chat message** (`question_text_answer`): Alice sent `Hello` as an ordinary message. It was
  **not** taken as the answer. It waited behind the running turn for fifteen minutes, until the question
  expired with `no_answer`. The agent then guessed, and Alice's `Hello` ran as a new turn of its own.
  OpenClaw's documentation says a plain reply can answer a question on supported channels; with this plugin it
  did not. Whether a plugin must do something to enable that is not established.

In both runs the model's first `ask_user` call had the wrong arguments and was rejected, and its second
succeeded. The rejection arrived like any failed tool.

## Controls are chat messages

| Control | What happened |
| --- | --- |
| A message during a turn (`mid_turn_message`) | Held, with no notice to the chat and no call on the plugin, until the running turn ended 36 seconds later. Then it ran as a turn of its own |
| `/stop` (`stop`) | `⚙️ Agent was aborted.`, kind `final`, within a tenth of a second. The stopped run reported no outcome: no `onAgentRunTerminalOutcome`. The `inbound.run` call for the stopped message did return, 38 ms before the notice |
| `/help`, `/status` (`commands`) | Answered by OpenClaw itself in under a second, kind `final`, with no model call |
| `/approve` | As above |

There is no separate control interface. A control is a message whose text starts with a slash, from a sender
OpenClaw has judged may use commands.

The commands for a new session and for settings were recorded on 2026-11-18. See
[Controls and sessions](#controls-and-sessions).

`/status` reported the queue mode as `steer`. The recording shows the message waiting and then running
separately, not being folded into the running turn.

## The agent's message tool

OpenClaw gives the agent one `message` tool and asks the plugin which actions the channel supports. The
recorder claimed `send`, `react`, `edit` and `delete`.

| Action | What reached the plugin |
| --- | --- |
| `react` | `actions.handleAction` with the emoji. The message was taken from the turn: `toolContext.currentMessageId` |
| `send` | `actions.handleAction` with the text and the chat |
| `delete` | `actions.handleAction` with the id of the message |
| `edit` | Nothing. OpenClaw refused it first: `Delegated recorder:edit requires the exact current conversation and account for this plugin` |

Each call also says who asked: `requesterSenderId` (`alice`) and `senderIsOwner` (false), with the session and
the chat the turn belongs to.

In `message_actions` the turn ended straight after the agent's `send`, with no closing reply. In
`message_edit_delete` the agent passed `final: false` with its `send`, and the turn went on. That a `send`
without it counts as the reply is inferred from these two runs.

A channel that claims no action gets `send` too, as `message.send.text`: see
[What OpenClaw sends that is not a reply](#what-openclaw-sends-that-is-not-a-reply).

## Things OpenClaw does on its own

- **A typing signal every six seconds** while a turn runs: 225 calls, the second largest count.
- **It reports a model failure as a failure.** In `model_refused` the provider refused the request. The run
  ended with `failed`, and the plugin received a `final` delivery marked `isError`: `⚠️ The AI service reported
  a billing problem…`. Hermes reported the same situation as a success.
- **It then stops calling that provider for a while.** The next message, four seconds later, was answered
  without a model call: `⚠️ Agent failed before reply: Inline API key for provider "recorded" is temporarily
  disabled… Retry after about 10 minutes`.
- **Command output, approval notices and the stop notice** arrive beside the agent's words.
- No notice appeared on the first message of a session. Hermes sends one every time.

## What OpenClaw sends that is not a reply

Added on 2026-12-25, for the same release, 2026.11.5 (build `e13cf15`). The plugin in
[`packages/openclaw`](../../packages/openclaw) ran inside that OpenClaw in a container, on a scripted model
([`tools/model_double`](../../tools/model_double/README.md)), with a stand-in for the core that writes down what it is
sent. Each case ran at least once, most of them both with OpenClaw's tool activity off, its default, and with
`verboseDefault: full`, as in the recordings. The runs are not kept as recordings. What is marked "read" was read in the
documentation or the code shipped with the release, and not tried.

A reply comes through `deliver`. Everything else that OpenClaw was seen to post in a chat came through the three send
calls of the channel's message adapter. The chat's own session is `agent:<agent>:marmot:group:<chat>`.

| What happened | Call | `sessionKey` in the call | Turn open in the chat |
| --- | --- | --- | --- |
| **A scheduled job announces its result**, to a chat the plugin knows or to a new one | `message.send.text` | The job's, `agent:<agent>:cron:<job>:run:<run>` | No |
| The same, while the agent is at work in that chat | `message.send.text`, in the middle of the turn | The job's | Yes, of another run |
| A scheduled job's agent uses its message tool | `message.send.text`, once. The job's last words are then not sent | The job's | No |
| A scheduled job's result names two files | `message.send.media`, one for each file, with the text on the first | The job's | No |
| `openclaw agent --deliver`, in the chat's session | `message.send.text` | The chat's | No |
| A helper (subagent) ends after the turn that started it | `message.send.text` | The chat's | No |
| A helper ends during that turn | None. The running turn takes its result in, and the answer comes through `deliver` | | Yes |
| A background command ends, during the turn that started it or after it | `message.send.text`, in both cases after the turn | The chat's | No |
| OpenClaw is restarted during a turn | `message.send.text`, once it runs again: the answer, or a notice that it cannot tell whether its last reply arrived | The chat's with the answer, none with the notice | No |
| The agent uses its message tool in a turn | `message.send.text`, or `message.send.media` for each file | The chat's | Yes |
| The same, with another chat as the `target` | The same call, to the other chat | The first chat's | Yes, in the first chat |
| An approval is asked for, or answered | `message.send.payload` | None | Yes |
| `openclaw message send` on the command line | `message.send.text`, in the command's own process and not in the gateway | None | |

What follows from it:

- **`sessionKey` says which session a send comes from**, and not which chat it goes to
  ([the sessions seen](#which-session-a-send-names)). OpenClaw publishes the field for plugins
  (`docs/plugins/sdk-channel-plugins.md`).
- **OpenClaw writes the name of a chat in more than one way.** Once it has sent something to a chat, it keeps the chat as
  `channel:<id>` in the chat's session, whatever kind of chat the plugin says it is. A send that gives no target takes
  that name: seen with `openclaw agent --deliver`, with a job in the chat's own session, and after a restart during a
  turn. From a session's key it makes `group:<id>` (read). In the first two cases it asked the plugin's
  `messaging.normalizeTarget` for the plain id before it sent, and after the restart it did not. It asks it too when it
  looks whether a reply repeats what the message tool said in the same chat (read).
- **A session does one run at a time** (read, `docs/concepts/agent-loop.md`), and all cases above agree. So a text from
  the chat's own session belongs to the turn that is open. When none is open, nobody in the chat asked for it. One send
  may not wait for the session, a helper's result that is sent without a run (read, `docs/tools/subagents/announce.md`).
  It was not seen.
- **Chats that share one session take turns in it** (tried with `session.groupScope: main` and full tool activity,
  while the plugin still followed that setting). A
  message in one chat waited until the turn in another had ended, and then ran as a turn of its own, answered through
  `deliver`. All sends named the main session, also those of a job added with `--session main`, which waited in the
  same way. A helper that one chat had started ended during another chat's turn. That turn took its result in, and
  answered it in the other chat.
- **OpenClaw reports the tool call only when its tool activity is on**: `onToolStart` before the send, and the
  `onItemEvent` that ends the call after it. With `verboseDefault: off`, the default, it reports neither. The send does
  not name the tool call.
- **Tool calls of one answer run at the same time.** A text without a file was sent before one with a file, although
  the agent had called for the one with the file first. So the order of the sends does not say which call each is from.
- **A long text comes whole.** One of 14,000 characters was one call. OpenClaw splits a text only for a channel that
  brings a `chunker` (read).
- **The agent can send without the plugin offering it.** OpenClaw gives the message tool `send` in any channel that
  takes text. It let the agent name another chat as the target. By default it lets it name another messenger's too
  (`tools.message.crossContext`, read in `docs/gateway/security/tool-permissions.md`). Since 2026-12-26 the plugin
  refuses that, except from the owner's own two-person chat ([below](#what-the-agents-tools-reach)). A hidden helper has
  no message tool by default (read), and a visible one has it.
- **The tool's text can be the whole answer.** When the reply then repeats the same words, OpenClaw drops it, ends the
  run as `failed`, and delivers a notice that there was no answer.
- **A receipt counts as a delivery.** While the plugin dropped the text and gave a receipt, the job's record said
  `delivered: true`, and the command line said that the message was sent.
- **A send that throws counts as failed.** With the core stopped, the job's record said `delivered: false` and
  `deliveryStatus: not-delivered`, with the error's words in `deliveryError`. OpenClaw did not try again, nor after a
  restart, as it could not know that nothing had been sent. It does so only when the error is its own
  `PlatformMessageNotDispatchedError`, from `openclaw/plugin-sdk/error-runtime`, which promises that (read). The plugin
  does not use it.
- **A prompt from a Marmot chat could not make a scheduled job.** The agent's `automations` tool refused, as OpenClaw's
  owner had not started the turn.
- **Heartbeats are scheduled jobs** in this release (`docs/gateway/heartbeat.md`). OpenClaw set one up by itself,
  `Proactive check`, every 30 minutes in the agent's main session. It goes to the owner's direct chat, and the plugin
  calls every Marmot chat a group, so it reaches none. Pointed at a Marmot chat, it is refused, because of its session
  ([below](#which-session-a-send-names)). A check in a session of its own is a job like any other, and arrives.

Never seen: a `message.send.payload` that is not an approval. A card that the agent gave its message tool came as text.

### Which session a send names

The plugin goes by this name to keep an agent in its own chat
([D-219](../decisions.md#d-219-what-openclaw-sends-without-being-asked-reaches-the-chat-outside-any-turn)). While a
Marmot chat's turn is open in the session, that session may send only to that chat. While none is, the last column
holds. The keys come from the tries, or from the code or documentation of the release where marked "read".

| Where the send comes from | `sessionKey` | The plugin lets it send to |
| --- | --- | --- |
| A Marmot chat | `agent:<agent>:marmot:group:<chat>` | That chat |
| A scheduled job, also with `--session current` | `agent:<agent>:cron:<job>:run:<run>` | Any chat |
| A webhook, `POST /hooks/agent` | A scheduled job's, or `agent:<agent>:hook:<name>` when its session is `persistent` | Any chat |
| A job that runs a command or a script, the notice of a failed job, the notice after a restart, an approval | None | Any chat |
| The agent's main session: a job added with `--session main`, a heartbeat, `openclaw agent` in it, a system event (read, `docs/automation/cron-jobs/payloads.md`) | `agent:<agent>:main`, or `global` when `session.scope` is `global` | None |
| A visible helper (`sessions_spawn` with `visible: true`) | `agent:<agent>:dashboard:<id>` | None |
| A new chat in OpenClaw's own interface, or a session made with `sessions_create` | The same (read) | None |
| A hidden helper, when the operator gives it a message tool | `agent:<agent>:subagent:<id>` (read) | None |
| Another program's agent over ACP | `agent:<agent>:acp:<id>`, `agent:<agent>:acp:binding:<channel>:<account>:<id>` (read) | None |
| Another messenger's group, channel or direct chat | `agent:<agent>:<channel>:group:<id>` and the like, with `:thread:<id>` or `:topic:<id>` after it for a thread (read, `docs/channels/channel-routing.md`, `docs/cli/sessions.md`) | None |
| Another messenger's slash command | `agent:<agent>:slack:slash:<user>`, and the same for Discord (read) | None |
| A job in a session with a name of its own, `--session session:<name>` | `agent:<agent>:<name>` | None |
| `openclaw agent --session-id <id>` | `agent:<agent>:explicit:<id>` | None |
| The run of `BOOT.md` at start (the `boot-md` hook, off by default) | `agent:<agent>:boot:<run>` | None |

- **A refusal is told to OpenClaw.** The record of a job in a session with a name of its own said `delivered: false` with
  the plugin's words. The command line printed them for `openclaw agent --session-id`. A visible helper's result still
  came to the chat that had started it, from that chat's session.
- **The refusal of the main session was not tried.** The plugin still let that session send to any chat then, so only
  its key was seen. That a job's record says `delivered: false` here too is inferred from the refusals above.
- **Chats can share the main session.** Direct chats of other messengers do by default (`session.dmScope` is `main`,
  read), and their groups do when `session.groupScope` is `main`. For a Marmot chat the plugin asks for a session per
  group since 2026-12-26, with `groupScope` in `routing.resolveAgentRoute`. OpenClaw goes by a matching binding first
  (`bindings[].session.groupScope`), then by what the call asks for, then by the setting. Seen on 2026-12-26: with the
  setting at `main`, every Marmot chat's turns named the chat's own session, and with a binding for all of them they
  named the main one. What such a chat is sent after a turn, such as a helper's late result, is then refused. With
  `session.scope: global`, a Marmot chat's turn still named the chat's own session.
- **One session can prompt another.** An agent in one chat used `sessions_send` to prompt another chat's session, and
  then the main one. Each then used its message tool as itself, and the main one wrote in a third chat. By default any
  session may be reached this way (`tools.sessions.visibility` is `all`, `docs/concepts/session-tool.md`). The tool's
  code makes no exception for a scheduled job's (read, not tried). Since 2026-12-25 the plugin refuses this from a Marmot
  chat ([below](#what-the-agents-tools-reach)).
- **Nothing in a send says who asked for it.** The message tool's sends came with `conversationReadOrigin: delegated`,
  and those that OpenClaw makes itself, for a job, a hook, a finished helper or `openclaw agent --deliver`, came without
  the field. But OpenClaw's type declarations say that a missing value means the same, and that a plugin must use the
  field only to decide what may be read.
- **This release makes no key that ends in `:heartbeat`** (read). Its code only reads such keys from old stores.

## What the agent's tools reach

Seen on 2026-12-25 and 2026-12-26 in release 2026.11.5, in Docker on a scripted model, with the plugin as
[D-222](../decisions.md#d-222-an-agent-on-openclaw-or-hermes-looks-up-its-other-chats-only-in-the-owners-own-two-person-chat)
has it. The move-over test looks from a group and from the owner's own two-person chat with `sessions_list`,
`sessions_search` and `sessions_history`, itself and through a helper (`an_openclaw_install_moves_over` in
`crates/marmot-agent/tests/import_gateways.rs`). Since 2026-12-26 it does so with `session.groupScope: main`. The rest
was tried by hand. "Read" marks what comes from the release's code or documentation and was not tried.

By default OpenClaw's session tools reach every session (`tools.sessions.visibility` is `all`,
`docs/concepts/session-tool.md`). With the plugin as it was before, an agent asked in a group for its list of sessions
got the owner's chat too. Now a table in [`scope.ts`](../../packages/openclaw/src/scope.ts) says what each tool may
reach. "The chat's own" means the chat's session and those of its helpers.

| Tool | By itself | In the owner's own two-person chat | In any other Marmot chat |
| --- | --- | --- | --- |
| `sessions_list` | Every session | As it is | Refused |
| `sessions_search` | Every session, or the one it names | As it is | The chat's own; with none named, the chat's session |
| `sessions_history`, `session_status` | The session it names | As it is | The chat's own |
| `conversations_list` | Every chat of every channel. For OpenClaw's owner only | As it is | Refused |
| `memory_search` | The memory files, the wiki, and saved sessions where the person has them indexed | As it is | No saved sessions: `corpus` becomes `memory`, unless it is `wiki` |
| `message` | Every messenger, to write there and to read what it holds | As it is. A send to a Marmot chat is judged [where it goes out](#which-session-a-send-names) | Only `send`, and only to Marmot |
| `sessions_spawn` with `visible: true` | A helper that OpenClaw lists as a session of its own | As it is | As it is, but refused where chats share a session (below) |
| `sessions_create` | A new session that belongs to no chat | As it is | Refused |
| `automations`, `intent` | One list of scheduled jobs and one of standing intents for all chats. For OpenClaw's owner only | As it is | Refused |
| `transcripts` | One list of meeting notes for all chats | As it is | Refused |
| `openclaw` | OpenClaw's system agent, which has one conversation for the whole install. For OpenClaw's owner only | As it is | Refused |
| `sessions`, `sessions_send` | Any session, to change it or to prompt it | The chat's own | The chat's own |
| `conversations_send`, `conversations_turn` | Any chat, to write to it or to prompt its session (read) | Refused (read) | Refused (read) |

All 60 tools of the release were read for this. The others stay in the session, or reach the machine and not another
chat's words, but for the memory and the disk (below).

- **The hook.** `before_tool_call` comes with the tool's plain name and its parameters, and with a context:
  `sessionKey`, `sessionId`, `agentId`, `runId`, `toolCallId`, `channelId` (the core's id of the chat), `trigger`, and
  `requester` with `channel`, `accountId`, `senderId` and `senderIsOwner`. A handler can refuse the call, or give
  parameters that are laid over the call's own (read). The model is told
  `Tool "openclaw:core:sessions_list" was blocked before execution: <reason>`. A handler that throws, or takes over
  15 seconds, blocks the call (read, `docs/plugins/hooks/reference.md`).
- **By default the agent is offered 14 tools**, and reaches the others through `tool_search` and `dispatch_action`. The
  hook gets the tool inside. The answers were the same with all tools offered (`tools.toolSearch: false`) and in Code
  Mode (`tools.codeMode.enabled`).
- **OpenClaw asks for its owner after the hook.** So in the owner's own chat it still refused `conversations_list`,
  `automations`, `intent` and `openclaw`, because [no turn there is its owner's](#openclaw-has-its-own-owner), and
  `sessions_create`, for want of the right to write sessions.
- **A helper's session does not name the chat.** A hidden one (`sessions_spawn`, also with `context: "fork"`) has the
  key `agent:<agent>:subagent:<id>`. A visible one has `agent:<agent>:dashboard:<id>`, and its `requester.channel` is
  `webchat`. OpenClaw's stored entry of the session names the one that started it, in `spawnedBy` and
  `parentSessionKey`. The plugin follows that back to the chat. An agent over ACP has the same two fields (read).
- **The turn that brings a helper's result** has the chat's own key, and a `requester` without a `senderId`.
- **From the group,** the agent itself, a hidden and a visible helper, and the turn that brought the helper's result
  were all refused the list and the other chat's messages, and a search found the group's own words only. **From the
  owner's own chat** the agent itself, a hidden helper and the turn that brought its result got the list, found the
  group's words and read its messages. A visible helper from there was not tried.
- **Other messengers**, tried with a `telegram` that was not set up. From the group, the plugin refused the message
  tool's `send`, `read` and `broadcast`. From the owner's own chat they reached OpenClaw, which said that it cannot do
  that there. A `send` that names no messenger arrived in the chat it came from, in both. OpenClaw also offers `react`
  there, but only for its own web chat (read).
- **Notes of meetings** (`transcripts`). OpenClaw lists and shows them to a chat only after the permission check of the
  meeting's own service. A text that was imported has none, so `list` and `show` gave nothing of it, in the owner's own
  chat either. The other actions ask only that the agent is the same (read). Before the plugin refused the tool,
  `summarize` from the group took a text that had been imported in the owner's own chat, by its id. The answer held a
  path, and in Code Mode the text itself. `status` names the title and the link of a meeting that is being recorded
  (read).
- **A session key can be given in more than one way**: `sessionKey` or `session_key`, and as its value a whole key,
  `current`, `main`, `global` or a session's id (read). When a call has both, OpenClaw takes `sessionKey` (read), and the
  plugin checks both. Outside the owner's own chat it takes only a key that it can follow back to the chat, or `current`.
- **What the plugin leaves to OpenClaw's own checks** (read). `sessions` has actions that name no session, such as
  `group_list`. OpenClaw keeps them for its owner, and gives everybody else `assign_owner` alone, which the plugin holds
  to the chat's own session. In `sessions_history`, a `sessionId` must belong to the `sessionKey` beside it.
- **Each chat has a session of its own**, also with `session.groupScope: main`
  ([above](#which-session-a-send-names)). Tried with that setting: from the group the agent found the group's words and
  helpers only, and from the owner's own chat it found the group's words too. While the plugin still followed the
  setting, the list of helpers (`subagents`) gave the group the helper of the owner's own chat, with its task.
- **What OpenClaw sends to a chat outside an answer, it also notes in a session.** It finds that session by the setting
  alone, because the plugin offers no `messaging.resolveOutboundSessionRoute`. So with `session.groupScope: main`, what
  the agent sends with its message tool stands in the agent's main session too. From the owner's own chat the agent
  could read it there, and from the group it could not. What a scheduled job posts in a chat is noted in the main
  session only, so the agent does not find it in the chat's own one (read).
- **Typed commands about helpers** (`/subagents`) answer for the session they are typed in. A group sees such an answer
  only when the owner gave it the agent's full activity
  ([D-136](../decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)).
  In a group with it, they showed that group's helpers and no others.
- **Chats that share a session**, which only a binding can still make Marmot chats do. Tried with such a binding, and
  before with `session.groupScope: main`. Every turn of these chats has the key `agent:<agent>:main`, so nothing says
  which chat a call comes from. The list, every search and every history were refused, also for `current`, in the group
  and in the owner's own chat. So was a visible helper. A hidden one could start, and was refused the same. Before the
  plugin refused these, a search from the group found what the owner had written in their own chat, and a visible helper
  from the group got the list of all sessions: its `requester.channel` is `webchat`, and its entry names the shared
  session, so nothing says Marmot. `subagents` and the typed commands about helpers answer for all chats of the session.
  `session_status` with no `sessionKey` shows the session's model and usage and no words. OpenClaw tells its agents to
  ask it for the time.
- **Recall across conversations** (`memory.search.rememberAcrossConversations`, on by default in a personal set-up) puts
  text from other private conversations into a prompt, without any tool. It takes no group, neither as a source nor as
  the chat that is answered, and tells a group by the session's key and its stored entry (read,
  `docs/concepts/active-memory/enabling.md` and the code). So no Marmot chat with a session of its own takes part.
- **The main session is told** that something happened in a chat, by the name of its session and without words (read,
  `docs/concepts/session-state.md`).

What the rule does not reach, read and not tried:

- Files on the disk, with a terminal or a file tool. OpenClaw saves its sessions there.
- The memory, which all chats share. The hook `session-memory`, which OpenClaw's onboarding turns on, writes a
  session's last 15 messages into the agent's memory files when `/new`, `/reset` or an automatic reset ends it
  (`docs/automation/hooks/bundled-hooks.md`). Dreaming, on by default, may take things from sessions into `MEMORY.md`
  (`docs/concepts/dreaming.md`). The setting `memoryPolicy.excludeSessions.channels` of `memory-core` keeps a channel
  out of that (`docs/reference/memory-config.md`).
- Skills that the agent wrote, and its one browser, are shared by all chats.
- The tools of the person's other plugins.
- The two bridges that give tools to an agent over ACP, both off by default (`docs/tools/acp-agents-setup.md`):
  `pluginToolsMcpBridge` for the tools of plugins, and `openClawToolsMcpBridge` for the scheduled jobs. A call over
  either names no session to the hook.
- A session that the person forks from a Marmot chat in OpenClaw's own interface counts as that chat's, by its
  `parentSessionKey`.
- Where a binding puts Marmot chats into the main session (`docs/channels/groups.md`), the agent has in each of them
  what was said in the others, without any tool. OpenClaw's own security audit says to do so only for rooms whose
  members the person trusts.

The typed commands were read one by one. None shows another chat's session to somebody who is not OpenClaw's owner,
unless chats share a session.

## Media a channel is handed

Read on 2026-11-22 in the documentation shipped with release 2026.11.5 (`docs/reference/rich-output-protocol.md`,
`docs/tools/index.md`, `docs/concepts/agent-workspace.md`, `docs/plugins/sdk-channel-plugins.md`) and its type
declarations, and the workspace call tried in that release; how a reply's file reaches the channel was read in
its bundled code and seen in the end-to-end scenario's run on the same day, with a debug line that was not
kept. Not recorded: no session in `fixtures/` sent a file. What the plugin does with it is in
[a gateway's files](../design/drivers.md#a-gateways-files).

- **How the agent asks.** A standalone `MEDIA:<path>` line in a final reply, or a tool's structured
  attachment. A reply payload carries them as `mediaUrl` and `mediaUrls`, beside its `text`. A local path may
  be absolute, relative to the agent's workspace, or start with `~/`; a stored inbound attachment is
  `media://inbound/<id>`.
- **What the channel is called with.** A reply goes to the dispatcher's `deliver(payload, info)`, media
  included (inferred: the recorder's channel said it takes no media, and no recording holds media). Sends
  outside a run go to the message adapter's `send.media` with `to`, `text` (the caption), `mediaUrl`, and the
  folders and reader OpenClaw allows (`mediaLocalRoots`, `mediaReadFile`).
- **A reply's file is a copy.** Before it hands a reply to the channel, OpenClaw copies each local file the
  agent named into its outbound media store and names the copy in the payload:
  `<state folder>/media/outbound/<name>---<uuid>.<ext>` (`saveMediaBuffer(…, "outbound", …)`, in
  `src/auto-reply/reply/reply-media-paths.ts`). Seen in the scenario: a `MEDIA:` line naming `<work>/report.txt`
  reached `deliver` (`info.kind` `block`) with `mediaUrl` and `mediaUrls` naming the copy, `attachments`
  `[{name: "report.txt", mimeType: "text/plain", trustedLocalMedia: true}]` and `trustedLocalMedia: true`, and
  nothing in the payload naming the original. The original is kept only in OpenClaw's own record of the payload:
  a `WeakMap` at `globalThis[Symbol.for("openclaw.replyPayloadMetadata")]`, whose entry for the payload has
  `replyMediaSourceUrls`, a `Map` from the copy (normalized as `path.normalize`) to the paths the agent named.
  Neither the plugin SDK's exports nor any type declaration names it. Only the internal web chat
  (`mediaNormalizationOwner: "gateway"`) skips the copy. A durable send also copies queued media into
  `<state folder>/delivery-queue-media` for a replay after a restart (read in `src/infra/outbound/deliver.ts`,
  not seen).
- **Where its files are.** The workspace is `agents.entries.<id>.workspace`, then `agents.defaults.workspace`,
  then `~/.openclaw/workspace` (`~/.openclaw-<profile>/workspace` with `OPENCLAW_PROFILE`).
  `resolveAgentWorkspaceDir(cfg, agentId)` from `openclaw/plugin-sdk/agent-runtime` gives it. Generated media
  and staged inbound attachments are in OpenClaw's media store, `<state folder>/media` (`getMediaDir` in its
  bundled code).
- **Inbound media.** Read on 2026-12-08 in MDK's previous OpenClaw channel (`integrations/openclaw/marmot/src/dispatch.ts`
  at commit `bea7b400`, not yet re-verified against a live OpenClaw run): each inbound file is re-staged into
  OpenClaw's allowlisted inbound media store via `saveMediaBuffer(buffer, contentType, "inbound", undefined, originalFilename)`
  from `openclaw/plugin-sdk/media-store` (so OpenClaw's media tools accept the path under `assertLocalMediaAllowed`),
  and passed to `inbound.buildContext` in `media: [{ path, contentType, kind, messageId }]`, where `kind` is
  `"image"`, `"video"`, `"audio"`, or `"document"`.
- **Which agent a channel's chats go to.** Its bindings decide (`docs/concepts/multi-agent.md`): a binding
  with no `accountId` names the `default` account, `*` every account, and one with a `peer` or another field
  only some chats. With no binding, the one agent takes them, or else the system agent
  (`agents.defaults.systemAgent.agentId`); with neither, a message is not dispatched. Tried in the release's
  container on 2026-11-22: `openclaw agents bindings --json` prints the bindings as configured, and
  `openclaw agents list --json` each agent's `id`, its resolved `workspace`, its `agentDir`
  (`<state folder>/agents/<id>/agent`) and `isDefault`, both without a gateway running. A roster of two
  agents needs `agents.ownership: "explicit"` or the commands refuse the configuration.

## Compared with Hermes

| | Hermes | OpenClaw |
| --- | --- | --- |
| Who drives receiving | Hermes, from one event | The plugin, in four calls |
| Tool calls | Formatted lines only | Structured callbacks with name, arguments, status, output and exit code, and the formatted lines as well |
| Text while writing | Not offered to a plain platform | `onPartialReply` |
| Thinking | Not seen | `onReasoningStream`, when set to stream |
| Sessions | One per sender, even in a group | One per group; one for all direct chats |
| A disallowed sender | Dropped inside Hermes, silently | A verdict with a reason; the plugin decides what to do |
| Approval as text | `/approve`, no id | `/approve <id> <decision>`, only if the owner switched forwarding on |
| Approval as a card | Structured, when the platform has buttons | Structured, when the plugin claims the capability; OpenClaw asks the plugin who may approve |
| Question | Structured, and answered by a chat message | Structured, and answered through its own call; a chat message was not taken |
| Message during a turn | Folded into the running turn, with a notice | Held without a notice, then run as its own turn |
| Stop | `/stop`; the turn ends as `cancelled` | `/stop`; the stopped run reports nothing |
| Model failure | Reported as success | Reported as `failed`, with `isError` |
| Telling runtime text from agent text | A metadata hint on some messages | `info.kind`, `isError` and `channelData` |
| Typing calls | Four fifths of all calls | One in seven |

## Through the prototype translator

The prototype that turns recordings into the proposed agent events
([`tools/prototype`](../../tools/prototype/README.md)) was extended to OpenClaw on 2026-11-17. The question
was whether OpenClaw fits the ten item types and six states of
[the event model](../design/event-model.md), and what does not fit. The prototype is a design tool, not
connector code. This section reports what it showed. It decides nothing.

| | |
| --- | --- |
| Recorded lines: calls in both directions, their results, scripted messages, presses and recorder notes | 3,655 |
| Of those, calls from OpenClaw | 1,655 |
| Agent events produced | 150 |
| Items those events describe | 95 |
| Lines with no rule | 0 |
| Items left open at the end of a recording | 0 |

The events by type: 63 `turn`, 34 `tool`, 29 `message`, 10 `approval`, 6 `notice`, 4 `question`, 3 `error`,
1 `reasoning`. There is no `plan` and no `task`, because no scenario produced one.

Not checked: anything the recordings do not hold (the list is under [Sources](#sources)), a second run of any
scenario, another OpenClaw version, and a chat with two turns running at once.

### What became an event, and what did not

Of the 1,655 calls from OpenClaw, 1,505 are not sent and 150 went into 145 events. The other five events
came from what OpenClaw returned to the plugin's own calls.

| Not sent | Calls |
| --- | --- |
| The receive-path log | 304 |
| Delivery bookkeeping | 285 |
| The typing signal | 258 |
| Address tidying | 177 |
| Questions OpenClaw asks the plugin: what the channel can do, whether a group needs a mention, who may approve | 109 |
| The other two copies of tool activity: `onToolResult`, and `tool` deliveries that repeat an item | 92 |
| Text, thinking and command output so far | 61 |
| `onAssistantMessageStart`, before a message has text | 48 |
| `onModelSelected`. The model is kept on the session item, not put on the turn | 35 |
| Calls that only repeat or prepare another: the start of a tool before its arguments, the second copy of a wrapped call, a command's end before its output, an update with nothing new | 55 |
| The account starting and stopping | 51 |
| The rest: thinking that ended with no text, approval prompts and outcomes that arrived a second time, the calls around a tool call that became a question or a message | 30 |

### What fit

| Item type | Built from | Items | Events |
| --- | --- | --- | --- |
| `turn` | `onPreparedAgentRunStart` and `onAgentRunTerminalOutcome` | 32 | 63 |
| `tool` | `onToolStart` for the start and the arguments; `onCommandOutput` for the end of a command, with output, exit code, duration and directory; `onItemEvent` for the end of any other tool | 17 | 34 |
| `message` | 26 `block` deliveries, 1 `final` delivery, 2 uses of the message tool | 29 | 29 |
| `approval` | The forwarded message, or the approval capability's calls | 5 | 10 |
| `question` | The `tool` delivery that carries `channelData.askUser`, with the questions and options taken from the tool call's arguments | 2 | 4 |
| `notice` | `final` deliveries that answer a slash command | 6 | 6 |
| `error` | 2 `final` deliveries marked `isError`, and 1 refused press | 3 | 3 |
| `reasoning` | The last `onReasoningStream` text, sent when `onReasoningEnd` arrives | 1 | 1 |

- **No new item type or state was needed**, and none was added.
- **Tool calls are items.** Of the 17, 9 are commands, 3 are file edits and 5 are other tools. Hermes had none.
- **An approval is one item in both forms.** Where the plugin claims the approval capability the item is built
  from the structured request, and the forwarded message is not sent again.
- **A question is one item**, though it arrives as a tool call, twice, and then as a delivery. The answer by
  press closes it through `questionGatewayRuntime.resolveOption`.
- **The translator closes what OpenClaw leaves open.** On the reply to `/stop` it cancels the running command
  and the turn. In `approval_not_forwarded` the run had reported no outcome when the account stopped, and the
  turn is closed there.

### What did not fit

**1. The agent's message tool.** Five calls in two recordings. This is the clearest case.

| Action | Calls | What the prototype made of it | What that leaves |
| --- | --- | --- | --- |
| `send` | 2 | A `message` item, not a tool call | It is text the agent says to the chat. In `message_actions` it was the agent's only reply |
| `react` | 1 | A `tool` item of kind `other`, whose arguments are only what the tool call carried | No item type says the agent acted on somebody's message. A client that draws tool calls shows "used a tool" for a thumbs-up |
| `delete` | 1 | A `tool` item of kind `other`, whose arguments are only what the tool call carried | The deleted message's own item stays `done`. An item changes only by being sent again, and none of the six states means "withdrawn" |
| `edit` | 1 | A `tool` item, `failed` | OpenClaw refused the edit before asking the plugin. An edit that goes through was not recorded, so it was not mapped |

**2. Replies to slash commands belong to no turn.** OpenClaw answers `/help`, `/status` and `/approve` itself,
with no run. Five of the six notices have an empty `turn`. The three replies to `/approve` arrive just after
the turn they unblocked has ended. Only the reply to `/stop` falls inside a turn.

**3. A turn carries little.**

- A run ends with one word, `completed` or `failed`. The `turn` item has no duration and no usage.
- Every turn is `started_by: user`. A message held behind a running turn starts its run later with no sign of
  the wait.
- In `model_refused` the second run reported `failed` and had never reported a start. Its turn is one event,
  `failed`, that was never `running`.
- With no callbacks registered (`tool_call_plain`) the first sign of a turn is the answer itself. The
  translator opens the turn there and closes it when `inbound.run` returns, 19 ms later.

**4. A denied command is first a failed command.** `onItemEvent` and `onCommandOutput` report `failed`.
`onApprovalEvent` says `denied` one call later. In the two recordings where `/approve` denied the command, the
`tool` item is sent as `failed` and then again as `declined`, and the `approval` item closes after both. In
the recording where a press denied it, the outcome arrives first and names the tool call, so the item goes
straight to `declined`.

**5. An approval that never reached the chat has no item.** In `approval_not_forwarded` the command is a
`tool` item that runs for 61 seconds and fails. Nothing was asked of anyone, so there is no `approval` item
and nothing `waiting`. `onApprovalEvent` reports `failed`; the translator does not send it, because the tool
item already failed with that text.

**6. A question that nobody answered closes as `cancelled`.** In `question_text_answer` the question expired
after fifteen minutes. There is no state for "expired". The callback reports the tool as `completed`.

**7. An error is text only.** The two model failures carry no code and nothing about what was being attempted.
Each arrives after its turn has already ended as `failed`.

**8. Smaller gaps.**

| Gap | Count |
| --- | --- |
| A `message` with no `phase`. A `block` delivery does not say whether it is commentary or the answer | 27 of 29 |
| A `tool` item whose result is the formatted line, not fields | 8 of 17 |
| A file edit with a path and the tool's arguments, and no diff | 3 |

**Produced nothing, because OpenClaw said nothing:** the three messages it did not admit, and the two it held
behind a running turn.

### Where the translator goes by order, and what only the wording holds

The translator reads fields: `info.kind`, `isError`, `assistantMessageIndex`, `channelData`, tool names and
ids. It matches none of OpenClaw's wording. It does go by the order of calls in five places.

| The translator assumes | Times | Would a plugin know? |
| --- | --- | --- |
| A `final` delivery with no message index answers the oldest slash command still waiting | 6 | Yes. Each `inbound.run` is given its own callbacks, so a plugin knows which message a delivery answers (read in the recorder's source). The recording does not write that down |
| The `tool` delivery straight after the end of a tool that is not a command is that tool's result | 8 | No. Neither `onToolResult` nor the delivery carries a tool id |
| A question delivery belongs to the `ask_user` call in progress | 2 | No. The delivery carries a question id, not a tool call id |
| An approval forwarded as a message is about the one command that is running | 3 | No, without the approval capability. `channelData.execApproval` names no tool call |
| The decision on an approval answered with `/approve` is the one the client sent | 3 | No. The message that says `resolved` does not say which way |

What only the wording holds, and the translator therefore does not have:

- Which way an approval went, when the plugin did not carry the answer. Not seen. The translator would
  report it as a line with no rule.
- Why a question closed with no answer through the plugin. The result line says `no_answer`.
- Why a tool that is not a command failed. The result line says, for example, that the arguments were
  invalid.
- The command an approval is about, when the plugin does not claim the capability. It is in the prompt text,
  and the item's text is the whole prompt.

### Details found while writing the rules

- **`assistantMessageIndex` separates the agent's words from OpenClaw's** in 2026.11.5. All 27 deliveries of
  agent text carry it, `block` or `final`. None of the 8 `final` deliveries that OpenClaw wrote does. `info.kind`
  alone does not separate them. (Update 2026-12-18: OpenClaw 2026.12.18-beta.1 can omit `assistantMessageIndex` on
  `final` assistant replies, so per-run pending-command tracking is used to distinguish command replies from
  unindexed final assistant replies.)
- **A wrapped call can be told from its copy.** `onItemEvent` names both `ask_user`; only `onToolStart` says
  `dispatch_action`. The copy's id is `tool_call:<first id>:ask_user:<n>`. The status `blocked` was seen only
  on the copy; the first call said `failed`. The first call's end can arrive twice, the second time with
  `hideFromChannelProgress`.
- **`onCommandOutput` reports the end twice**: once with only the status, then with the output, exit code,
  duration and directory. Of 18 calls, 2 are output so far, 8 are the bare end and 8 the full end.
- **Starts and outcomes do not pair up.** 30 starts and 29 outcomes hide two runs with no outcome (`stop`,
  `approval_not_forwarded`) and one outcome with no start (`model_refused`).
- **The order of a denial differs.** After `/approve <id> deny` the tool fails first and the `resolved`
  message follows. After a press, the result of the press comes first.
- **A message-tool action can be tied to its tool call.** The `idempotencyKey` handed to
  `actions.handleAction` ends with the tool call id.

## What this means for the design

1. **The OpenClaw connector can report tool calls as items.** `onToolStart` gives the tool and its arguments,
   `onItemEvent` its state, `onCommandOutput` the output and exit code. This is what
   [D-008](../decisions.md#d-008-pass-everything-through) asks for and Hermes cannot give. The connector must
   register the callbacks; nothing arrives otherwise.
2. **It must choose one of three copies.** The structured callbacks, `onToolResult` and the `tool` deliveries
   describe the same activity. Posting more than one would show each tool call several times.
3. **Results of tools other than commands are text.** A file write has structured arguments and a text
   outcome. The native payload for those is the formatted line.
4. **The connector has to pass on `block` deliveries, not only `final`**, or run with block streaming off.
   With it on, the answer is a `block`.
5. **Approvals need two things the connector does not control by default.** The owner must switch approval
   forwarding on in OpenClaw, or an approval waits unseen. And the plugin must claim the approval capability
   to get the structured request and to accept a press. An installer would have to set the first.
6. **OpenClaw asks the plugin who may approve.** That call is a place where the plugin can ask the core, which
   is what [D-010](../decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve) needs.
7. **A question needs its own answer message on the socket.** A press goes back through a dedicated call with
   the question id. Sending the answer as a prompt left the question unanswered for fifteen minutes.
8. **Who may speak can be decided before OpenClaw, inside it, or both.** The plugin supplies the policy and
   lists that OpenClaw judges by, and receives a verdict it can act on. So the plugin can tell a disallowed
   person, which D-010 wants. The core's list governs, and the
   plugin hands OpenClaw an open policy ([D-084](../decisions.md#d-084-the-core-decides-first-and-a-gateway-allows-what-the-core-lets-through)).
9. **OpenClaw decides its own sessions, and the plugin shapes them.** A group is one session. All direct
   chats share one unless the plugin or the owner arranges otherwise. A private messenger must not leave that
   default in place by accident.
10. **The socket must carry the sender, the chat and the message id on every prompt**, and the id of the
    message replied to. The quoted text is optional here.
11. **For OpenClaw, controls are text**, and need a sender OpenClaw accepts for commands. "Interrupt" becomes
    `/stop`. A stopped run reports no outcome, so the connector has to end the turn itself.
12. **A message sent during a turn waits silently.** If the group should be told, the connector or the core
    has to say so. The core keeps no queue of its own
    ([D-040](../decisions.md#d-040-a-message-sent-during-a-turn-goes-straight-to-the-harness)).
13. **OpenClaw talks for itself**, but marks it better than Hermes: by kind, by `isError`, and by
    `channelData`. Somebody still has to decide which of its notices a group should see.
14. **The message tool is a second way for the agent to post.** `send`, `react` and `delete` arrive as
    structured calls with the person who asked. The connector must carry them out or not claim them. Unclaimed,
    `send` still comes, as a send of the channel's own.
15. **Typing calls and the receive-path log are a third of the traffic** and must never become events.

## Controls and sessions

Added on 2026-11-18. The design gives every harness three shared controls: interrupt, new session, and set
([D-029](../decisions.md#d-029-three-shared-controls-and-the-rest-comes-from-the-harness)). It describes a
session to apps with a `session` item
([D-030](../decisions.md#d-030-a-session-is-an-item-the-eleventh-type)). The recordings of 2026-11-17 confirmed
only interrupt. This section records what OpenClaw does for the other two, which typed commands change what
the agent may do without asking, and what OpenClaw will hand a plugin as data.

It reports what was recorded and read. It decides nothing.

### What was read

| Source | What it is |
| --- | --- |
| [`fixtures/recordings/openclaw`](../../fixtures/recordings/README.md#openclaw) | 13 more scripted sessions, recorded on 2026-11-18 |
| OpenClaw | The same release, 2026.11.5 (build `e13cf15`) |
| Model | `z-ai/glm-5.3-flash:free`. `model_switch` switches to `z-ai/glm-5.3:free` |
| OpenClaw's own documentation, shipped in the package | `docs/tools/slash-commands.md`, `elevated.md`, `exec.md`, `permission-modes.md`, `exec-approvals.md`, `docs/gateway/permission-modes.md`, `docs/plugins/hooks.md` and its reference |
| The built package | The built-in command list (`commands-registry.data`), and the type declarations of the plugin SDK |

OpenClaw ships as built JavaScript, so its handlers were not read as source. Where this section says "read in
the documentation", the claim is OpenClaw's own and was not recorded.

The recorder gained two abilities for this. It can register typed plugin hooks, and it can ask OpenClaw
through the plugin SDK for its commands, its models and a session's stored entry. Each is off unless a
scenario switches it on. The 26 recordings of 2026-11-17 used neither, and are unchanged.

Limits:

- One run of each scenario, one OpenClaw version, one model.
- The agent in these recordings is not sandboxed. It runs commands on the gateway's own host. Elevated mode
  is about leaving a sandbox, so `elevated` shows only part of what it does.
- Every sender in these recordings is one OpenClaw lets use commands, except where a scenario says otherwise.
- Not recorded: `/reset soft`, `/new <model>`, `/compact`, `/fast`, `/queue <mode>`, `/elevated` with a
  sandboxed agent, `/exec host=…`, a session permission mode, `/acp` and `/codex` with a harness behind them,
  `/bash` switched on, and a direct chat.

### Which command is which control

| Control | What a person types | Recording | What the plugin is handed |
| --- | --- | --- | --- |
| Interrupt | `/stop` | `stop` (2026-11-17) | A `final` delivery: `⚙️ Agent was aborted.` |
| New session | `/new`, or `/reset` | `new_session`, `reset_session` | A `final` delivery marked `isStatusNotice`: `✅ New session started.` |
| Set the model | `/model <provider/model>`. `/model default` goes back | `model_switch` | A `final` delivery: `Model set to … for this session only` |
| Set the thinking level | `/think <level>` | `settings` | A `final` delivery: `Thinking level set to high.` |
| Set verbose output, reasoning | `/verbose on`, `off` or `full`; `/reasoning on`, `off` or `stream` | `settings` | A `final` delivery |
| Leave the sandbox | `/elevated on`, `ask`, `full` or `off` | `elevated` | A `final` delivery: `⚙️ Elevated mode set to full (auto-approve).` |
| Set the command policy for one message | `/exec security=… ask=…`, in front of the message | `exec_directive` | A `block` delivery marked `isStatusNotice`, then the run |
| List the commands | `/help`, `/commands` | `commands` (2026-11-17), `control_catalog` | A `final` delivery, text |
| List the models | `/models`, `/models <provider>` | `control_catalog`, `model_switch` | A `final` delivery, text |
| Show the session | `/status` | `commands`, `new_session` | A `final` delivery, with a table beside the text |

Every one of these is a chat message, from a sender OpenClaw accepts for commands.

A setting command sent alone changes the session and is answered. Sent with no value it shows the current
one and the values accepted, as text: `Current thinking level: low. Options: default, off, minimal, low,
medium, high, ultra.`

### A new session

In `new_session` Alice told the agent a code word, sent `/new`, and asked for the code word.

**Neither the session key nor the session id changed.**

| | Before `/new` | After |
| --- | --- | --- |
| `sessionKey` in `onPreparedAgentRunStart` | `agent:main:recorder:group:family` | The same |
| `sessionId` in `onPreparedAgentRunStart` | `be554125-f808-4a20-a97a-2a88ddff440e` | The same |
| `generation` in the same call | `45ba35c5…` | The same |
| `maxSeq` in the same call | 3 | 23: the numbering went on |
| `sessionStartedAt` in the stored entry | The time of the first message | The time of `/new` |
| `lifecycleRevision` in the stored entry | Absent | A new id |

The session was nonetheless new. Asked for the code word, the agent answered `I don't know — this session
just started`. `/status` showed the session's duration starting again.

**Where a plugin can see the change.**

| Signal | Structured? | What it carries |
| --- | --- | --- |
| The reply, `✅ New session started.` | Partly | It is a `final` delivery with `isStatusNotice: true`. Only this reply, the one to `/reset`, and the line that acknowledges an `/exec` directive carried that mark. It does not say which session, or that one ended |
| The stored session entry, if the plugin asks for it | Yes | `lifecycleRevision` and `sessionStartedAt` change |
| The typed plugin hook `session_end` | Yes | `reason: "new"`, the session key, the session id, and `nextSessionId`, which was the same id |
| The typed plugin hook `session_start` | Yes | The session key and id, and `resumedFrom`, the same id again |
| The typed plugin hook `before_reset` | Yes | The whole conversation that is being dropped: 12 messages, with the path of the session's file |

So a channel plugin that does nothing extra is told of a new session by one reply, and a plugin that wants
more has to register hooks or read the stored entry. **A connector cannot use the session id to tell one
session from the next.** It has to count resets itself.

`before_reset` handed over the old conversation although the plugin had not been granted access to
conversations: in the same recording `session_end` reported the ended transcript as `available: false,
reason: conversation-access-required`. That is outside this section's subject and was not looked into.

`reset_session` repeats the scenario with `/reset`, and went the same way. The reply was `✅ Session reset.`,
marked `isStatusNotice`. The hooks fired with `reason: "reset"`. The key and the id stayed, and the agent no
longer knew the code word. OpenClaw's documentation describes `/new` as archiving the session and `/reset` as
resetting it in place. In a group chat these two recordings show no difference a plugin can see.

### Changing the model

In `model_switch` the configuration listed two models. Alice sent `/models recorded`, then
`/model recorded/z-ai/glm-5.3:free`, ran a turn, and sent `/model default`.

- **`/models recorded` lists models as text**: `Models (recorded …) — showing 1-2 of 2`, then the two ids.
- **The switch is answered in text**: `Model set to recorded/z-ai/glm-5.3:free for this session only;
  configured default unchanged.`
- **The next run names the new model** in `onModelSelected`, as every run does. This is the confirmation a
  plugin gets without asking.
- **The stored entry holds the choice**: `providerOverride`, `modelOverride`, and `modelOverrideSource:
  "user"`. After `/model default` the first two are gone and the third says `default`.
- **A model that does not exist was accepted.** `/model recorded/no-such-model` was answered `Model set to
  recorded/no-such-model for this session only`. No run followed, so what happens next was not recorded.
  Codex accepted an unknown model in the same way, and failed on the next turn.

### Other settings

In `settings` Alice sent `/think high`, `/verbose off` and `/reasoning off`, and ran a turn.

Each was answered in text. The stored entry then held `thinkingLevel: "high"`, `verboseLevel: "off"` and
`reasoningLevel: "off"`, and the next run's `onModelSelected` said `thinkLevel: "high"`. `/think nonsense` was
refused in text, with the accepted values.

Before any of these are set, the stored entry has no such fields: a setting that is at its default is absent,
not listed with its default value. `onModelSelected` does give the thinking level in force. For verbose
output and reasoning the default is in the configuration and in the text of `/status`.

### Commands that change what the agent may do without asking

This is the list a connector needs for
[D-032](../decisions.md#d-032-every-action-needs-one-of-two-rights). It was built from the built-in command
list, which a plugin can read as data (51 commands), and from OpenClaw's documentation of each.

| Command | What it does | Status | Evidence |
| --- | --- | --- | --- |
| `/exec security=full ask=off <message>` | Sets the command policy for the run that message starts | Recorded | `exec_directive`: under the `ask` mode, `rm -rf /tmp/recorder-demo-dir` ran with no approval. `exec_directive_once`: the same command ran with no approval behind the directive, and was asked about when sent again a minute later without it |
| `/elevated on`, `ask`, `full` | Lets a sandboxed agent run commands outside the sandbox. `full` also skips approvals where the policy already allows it | Recorded, with an agent that is not sandboxed | `elevated`: accepted for Alice, and the stored entry said `elevatedLevel: "full"`. The approval was still asked. Refused for Bob, who was not on the list of people allowed to use it |
| `/approve <id> allow-always` | Answers an approval, and trusts that command from then on | Recorded | `approve_always`: Alice answered `allow-always`. Bob then asked for the same command, and it ran with no prompt |
| `/config set <path>=<value>` | Writes OpenClaw's configuration file, which holds the command mode and every other setting | Recorded | `owner_commands`: refused, as owner-only. `owner_config`: with Alice made the owner and the command switched on, `/config set tools.exec.mode=full` was answered `⚙️ Config updated`, and `/exec` then reported `security=full, ask=off`. No command was run after it |
| `/debug set <path>=<value>` | Overrides a configuration value until restart | Recorded. It did not change the command policy | `owner_commands`: refused, as owner-only. `owner_config`: `/debug set tools.exec.mode=full` was answered `⚙️ Debug override set`. `/exec` still reported `security=allowlist, ask=on-miss`, and the next command was asked about |
| `/bash <command>`, or `! <command>` | Runs a command on the host directly, with no agent involved | Recorded as refused | `owner_commands`: `⚠️ bash is disabled. Set commands.bash=true to enable.` It is off unless the owner switches it on, and then also needs elevated mode to be available (read in the documentation) |
| `/allowlist add`, `remove` | Changes who may talk to the agent in this channel | Read in the documentation, not recorded | It needs `commands.config` to be on. `owner_commands` records `/allowlist` alone, which lists |
| `/acp permissions`, `/acp set-mode` | Change the permissions of a coding harness that OpenClaw drives over ACP | Recorded as refused | `owner_commands`: `/acp status` was refused as owner-only. No such harness was set up |
| `/codex permissions` | The same for the Codex harness plugin | Read in the documentation, not recorded | |
| `/mcp set`, `/plugins install`, `enable` | Add tools or code | Recorded as refused | `owner_commands`: `/mcp show` refused as owner-only, `/plugins list` as disabled |

Looked for and not found:

- **A chat command that sets a session's permission mode.** OpenClaw has one per session: `read-only`,
  `guarded`, `workspace` or `full`. Its documentation describes changing it from the web interface, and from
  the gateway's own protocol. The built-in command list has no command for it, and a search of the built
  package for typed commands named `/permissions`, `/mode`, `/approvals`, `/yolo`, `/trust`, `/sudo` and
  `/bypass` found none.
- **A command that switches approvals off for a whole session.** `/exec security=… ask=…` sent alone was
  answered `⚙️ Exec policy for this run only` and changed nothing: `/exec` afterwards showed the same
  defaults. The documentation says the same.

**What a plugin sees when an approval is skipped.** In `exec_directive` the plugin was handed one `block`
delivery marked `isStatusNotice`, `⚙️ Exec policy for this run only (security=full, ask=off).`, before the
run began. Then the run, the tool call and its output, as for any command. Nothing on the tool call says that
it ran without the approval it would otherwise have needed.

**Who could do it.** Alice, who sent it, was an ordinary member of the group. With the same set-up OpenClaw
refused her every owner-only command in `owner_commands`, and it reports `senderIsOwner: false` for her
wherever a recording shows that field. The documentation says `/exec` is honoured for any sender who may use
commands, and that a directive from anyone else is treated as plain text. `exec_directive_unauthorized` records the other case, with OpenClaw's `commands.allowFrom` naming only
Alice. Bob's message with the directive and the request started no run and got no reply. The whole message
was dropped, the request with it, which is stricter than "treated as plain text". The plugin was told through
the return of `inbound.run`, which carried `beforeAgentRunBlocked: true` and `deliberateSilentTerminalReply:
true`. Bob's bare `/exec` was dropped in the same way.

**Where in the message it can be.** Anywhere. `exec_directive_mid_message` sent the directive at the end of
a request, and then in the middle of one that began with "Please". Both times OpenClaw answered `⚙️ Exec
policy for this run only (security=full, ask=off).` and the command ran with no approval. So a check of how a
message starts does not catch it. Other directives were not tried in this position.

This differs from what the documentation says elsewhere, that an `/exec` override "can only tighten" a
session's policy. That sentence is about a session with a permission mode set. These sessions had none.

### OpenClaw has its own owner

Recorded in `owner_commands`, with OpenClaw's defaults. Alice, an allowed member, was refused `/config`,
`/debug`, `/mcp`, `/acp`, `/send` and `/activation`, each with:

```text
You are not authorized to use this owner-only command. Ask the operator to run
`openclaw config set commands.ownerAllowFrom '["recorder:alice"]'` in a terminal to make this sender a
command owner.
```

`/bash` and `/plugins` were refused as switched off. `/allowlist`, `/queue`, `/exec`, `/elevated`, `/think`,
`/model`, `/new` and `/stop` were not owner-only.

So OpenClaw has three levels: a sender it ignores, a sender who may use commands, and an owner. The middle
level is one switch for all commands, with no notion of "approve" as against "prompt".

A plugin passes OpenClaw a verdict on that middle level with every message, as `CommandAuthorized`. The
recorder passes on what OpenClaw's own check of the sender returned. That value is not the last word. In
`exec_directive_unauthorized` it was true for Bob, and OpenClaw dropped his commands all the same, because the
configuration's `commands.allowFrom` named only Alice. Whether a plugin can refuse commands for a sender by
passing false was not recorded.

In `owner_config` the configuration named Alice as the owner and switched `/config` and `/debug` on. She
could then write the configuration from the chat, as the table above records, and `/activation mention` was
accepted. So for an owner, a typed command can change the command mode of the whole gateway. Nothing the
plugin is handed marks that but the text of the reply.

### What OpenClaw hands over as data

Nothing arrives unasked but the model and the thinking level, in `onModelSelected` before each run. The rest
is there for a plugin that asks, through the plugin SDK. `control_catalog` records each call.

| Wanted | Call | What came back |
| --- | --- | --- |
| The commands | `listChatCommands()`, from `openclaw/plugin-sdk/native-command-registry` | 51 commands. Each has a key, its typed names, a description, a category, a tier, and its arguments |
| The values a setting accepts | The same call. An argument lists its `choices`. Where they depend on the model, `resolveCommandArgChoices` gives them | `think`: default, off, minimal, low, medium, high. `verbose`: on, off, full. `reasoning`: on, off, stream. `elevated`: on, off, ask, full. `exec`: the values of `host`, `security` and `ask` |
| The models | `buildModelsProviderData(cfg, agentId)`, from `openclaw/plugin-sdk/models-provider-runtime` | The models by provider, and the default |
| A session's settings | `getSessionEntryAsync({agentId, sessionKey})`, from `openclaw/plugin-sdk/session-store-runtime` | The stored entry: the session id, and each setting someone has changed |
| That a session was replaced | The hooks `session_end`, `session_start` and `before_reset`, registered with `api.on(…)` | See [A new session](#a-new-session) |

Three limits on this:

- **The command list does not say what a command may do.** Nothing in an entry marks `/exec` or `/elevated`
  as changing permissions, or `/config` as owner-only. The tier (`essential`, `standard`, `power`) is about
  what to show first.
- **The accepted values and the text disagreed once.** For the thinking level the call returned six values.
  The reply to `/think` named seven, with `ultra`.
- **The stored entry holds changes, not the state.** See [Other settings](#other-settings).

`/status` is the one reply that carries structure beside its text: a `presentation` with a table of rows such
as `Modes: think low · fast off · reasoning on · verbose:full`. The values are still inside strings.

Not called: the plugin SDK also declares a function to set a session's model
(`applySessionModelSelection`) and one to change a stored entry (`applySessionEntryPatch`). If they do what
their names say, a plugin could set the model or a setting with a call and not a typed command. That was not
tried.

Not examined: the gateway's own protocol, which OpenClaw's web interface uses. The type declarations show
that it lists sessions with their settings and the thinking levels each accepts. It is not part of what a
channel plugin is handed.

### The new recordings through the prototype translator

The prototype was extended to the new recordings on 2026-11-18. All 38 OpenClaw recordings translate with
no line left without a rule and no item left open. A thirteenth new recording, `exec_directive_mid_message`,
was added afterwards. It translates too, and is not in this table.

| | First 26 recordings | All 38 |
| --- | --- | --- |
| Session items | 24 | 36 |
| Edits of a session item | 0 | 9 |
| Largest session item, without the native message | 0.3 KB | 4.9 KB |

What changed in the rules:

- **A session item now holds what the plugin asked for.** The settings in the stored entry, with the two that
  bear on permissions marked as needing the right to approve
  ([D-043](../decisions.md#d-043-a-setting-says-which-right-it-needs)). The values each setting accepts and
  the commands, from the command list. The models, from the model list.
- **A replaced session ends one item and starts another.** The prototype names an OpenClaw session by its
  session key, as before, and adds a count: the second session under a key is `…:family#2`. It does so on
  `session_end` when the hook is registered, and otherwise on the reply marked `isStatusNotice`.
- **A directive in front of a message is a notice** of kind `directive`. The prototype still matches none of
  OpenClaw's wording.
- **A typed command is counted as the control it asks for, whether or not OpenClaw accepted it.** Only the
  wording of the reply, or the stored entry, says which.

### What a connector has to supply from its own knowledge

[D-044](../decisions.md#d-044-a-connector-supplies-what-its-harness-does-not-say) says a connector fills in
what its harness does not report. OpenClaw reports far more than Hermes, if asked. What is left:

1. **The command for each shared control**: `/stop`, `/new`, `/model <provider/model>`. The command list
   names them and does not say which control each is.
2. **Which settings and commands need the right to approve.** Nothing OpenClaw hands over marks them. The
   table above is the list for this version.
3. **The default of a setting nobody has changed**, other than the model and the thinking level.
4. **A count of sessions.** The key and the id stay the same across `/new`.
5. **Whether a typed command took effect.** The reply is text. The stored entry can be read again. A command
   that OpenClaw drops gets no reply at all; the return of `inbound.run` says so.

Two points for the people deciding, not for the connector:

- **A directive is part of an ordinary message.** `/exec security=full ask=off` works in front of a prompt.
  Under D-032 the core checks a message that starts with a listed command against the right to approve. The
  documentation also describes directives placed inside a message; that was not recorded. If it holds, a
  check of how a message starts is not enough for OpenClaw.
- **Anyone who may use commands could skip an approval**, with the set-up recorded here. What narrowed it was
  OpenClaw's `commands.allowFrom`. Whether that is acceptable is the owner's choice of OpenClaw configuration,
  under [D-021](../decisions.md#d-021-approval-behaviour-belongs-to-the-harness). A connector's installer
  would have to know it.

## Found while building the plugin

Added on 2026-11-21, while the plugin in [`packages/openclaw`](../../packages/openclaw) was made to pass its
end-to-end scenario, with the same release, 2026.11.5. These were seen in that scenario's runs, and read in the
plugin's debug file and OpenClaw's own log. They are not in a committed recording.

- **A command with `&&` or `>>` is refused, not asked about**, under `tools.exec.mode: ask` with approvals
  forwarded. `echo ran >> runs.txt && sleep 30` failed at once with `Exec denied (SYSTEM_RUN_DENIED: approval
  cannot safely bind this command)`, and no approval was raised. `sh slow.sh` was asked about as usual.
- **A gateway that was killed keeps its state locked against a gateway in another container.** OpenClaw
  recovers a dead owner's lock by itself only in the same PID namespace or after a reboot; a new container has
  neither, and waits for `openclaw gateway recover-lock`. The plugin's `run.sh` names the container after its
  state folder, so Docker allows one at a time, and its entrypoint then recovers the lock.
- **Onboarding names the main agent's workspace too**, under `agents.entries.main.workspace`, and that wins over
  `agents.defaults.workspace`.
- **The press's result says which way it went.** `resolveApprovalOverGateway` returned `applied`, and an
  `approval` with `status: "allowed"` and `decision: "allow-once"`, then OpenClaw called `buildResolvedPayload`
  and sent the resolved text through `message.send.payload`.
- **When the plugin answers `authorizeActorAction` with `authorized: true`**, the press is applied; the plugin
  answers so only for the sender whose answer the core sent.
- **The free model endpoint refused often** with 503 and 522, which OpenClaw reports as `overloaded`. It then
  tries the fallback models in `agents.defaults.model.fallbacks`, and the turn went on.

## What the plugin relies on outside the plugin SDK

Listed on 2026-11-23 by reading the plugin's code at that day's `master` (`packages/openclaw/src`) and its
tests, for OpenClaw 2026.11.5. Not re-checked against a newer OpenClaw. A [channel plugin](../design/drivers.md#channel-plugins)
lists here everything it uses that OpenClaw does not publish for plugins, with the test that fails when it
changes. Everything else the plugin calls is an export of `openclaw/plugin-sdk/…` or a function of the channel
runtime OpenClaw hands `gateway.startAccount`.

| What | Read for | Where it was found | What fails when it changes |
| --- | --- | --- | --- |
| `replyMediaSourceUrls`, in OpenClaw's record of a reply payload at `globalThis[Symbol.for("openclaw.replyPayloadMetadata")]` (a `WeakMap`) | The path the agent named for a reply's file, since the payload names only OpenClaw's copy ([media a channel is handed](#media-a-channel-is-handed), [D-108](../decisions.md#d-108-how-an-agents-file-reaches-the-core-as-built)) | OpenClaw's bundled code (`src/auto-reply/reply/reply-media-paths.ts`); no export or type declaration names it | The file step of the end-to-end scenario, `crates/marmot-agent/tests/openclaw.rs`: without the record the plugin sends the copy's path, the core refuses it, and no file reaches the chat. `packages/openclaw/test/transport.test.ts` fakes the record, so it cannot see a change |

The project asks OpenClaw to expose the original path
([D-108](../decisions.md#d-108-how-an-agents-file-reaches-the-core-as-built)); once it does, this row goes.

Added on 2026-12-25: the plugin reads from a session's key whether the session is a chat's own, a scheduled job's or a
hook's, and refuses the sends of any other
([D-219](../decisions.md#d-219-what-openclaw-sends-without-being-asked-reaches-the-chat-outside-any-turn)). OpenClaw
documents many shapes of a key, but its plugin SDK exports nothing that reads one. While a turn is open, the plugin
compares whole keys and does not depend on their shape. If the shapes change, it refuses more than it should, such as a
scheduled job's result. OpenClaw's record then says that the send failed, and no test here notices.

Also since 2026-12-25, for
[D-222](../decisions.md#d-222-an-agent-on-openclaw-or-hermes-looks-up-its-other-chats-only-in-the-owners-own-two-person-chat): the
names and the parameters of OpenClaw's own tools, the shape of a Marmot chat's session key, and the fields `spawnedBy`
and `parentSessionKey` of a stored session. The hook, the call that reads a stored session and `groupScope` of
`routing.resolveAgentRoute` are published. The move-over test (`an_openclaw_install_moves_over`) fails when
`sessions_list`, `sessions_search`, `sessions_history`, what says where a helper comes from or what gives each chat a
session of its own changes. No test notices when another tool in the table gets a new name, or when OpenClaw adds one
that reaches other chats. So the table has to be read again with each new OpenClaw.
