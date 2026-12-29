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
[What OpenClaw sends that is not a reply](#what-openclaw-sends-that-is-not-a-reply). The same goes for
`onQueuedFollowupAdmitted` and `onQueuedFollowupSettled`: see
[a turn that no message started](#a-turn-that-no-message-started).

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
| `isError` | The two model errors. In a later trial also a [thinking level that the model does not have](#other-settings) |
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

The agent has an `ask_user` tool only when the plugin declares that it supports question buttons
(`agentPrompt.questionInputMode: "buttons"`). Both question scenarios declare it, and so does the plugin since
2026-12-27
([D-241](../decisions.md#d-241-an-agent-on-openclaw-can-ask-a-question-with-choices-and-words-answer-it-too)).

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
  OpenClaw's documentation says a plain reply can answer a question on supported channels; with the recorder it
  did not. What it takes for that is [below](#how-a-question-is-answered-and-how-it-ends).

In both runs the model's first `ask_user` call had the wrong arguments and was rejected, and its second
succeeded. The rejection arrived like any failed tool.

### How a question is answered, and how it ends

Tried on 2026-12-27 in release 2026.11.5, with our plugin in a real gateway on a scripted model, except where it says
read. Read means in OpenClaw's documentation (`docs/tools/ask-user.md`, `docs/plugins/message-presentation.md`,
`docs/plugins/sdk-channel-plugins.md`), its published types or its bundled code.

- **What the agent may ask.** One to three questions, each with two to four options and, if it wants, several
  selections (read). Only one call can wait in a session at a time (read). An option has a label and a description.
  OpenClaw drops any other field, and a press answers with the label.
- **By default the question itself is all that a channel gets.** `onToolStart` and `onItemEvent` come only when tool
  activity is on (`verboseDefault`). The delivery then holds the question, the labels, and the descriptions as lines of
  text, and neither the question's own id nor its header.
- **Buttons come only for one question that takes one option.** Several at once, or one with several selections, come as
  text alone, and `resolveOption` refuses them with `question button resolution requires one tappable question`. Nobody
  could answer, and the agent waited until its time was up.
- **`resolveOption` takes words as well.** It checks only that `optionValue` is not empty, and the agent gets the text
  as it is. The type calls the field "Rendered option value carried by the pressed control (reactions)", so this is not
  promised. `customInput: true`, which the type offers for "a typed custom answer", answers nothing: it only says
  whether the question takes words (read). `resolveOption` does not check who answers.
- **When `resolveOption` fails, the answer may have been taken all the same** (read). Each of its two calls to the
  gateway gives up after 10 seconds, and the gateway goes on with it. If the question was over already, `resolveOption`
  does not fail and gives back `already-terminal`.
- **OpenClaw's own way to take a chat message as the answer** works only for a message that the plugin hands over with
  `replyOptions.turnAdoptionLifecycle`, which it [must not do](#controls-are-chat-messages). It counts only the words of
  the person whose message started the turn, and if the question has just closed, they go into the running turn (read).
- **How long it waits is the agent's to say**, with `timeoutSeconds`: 30 to 3,600, and 900 if left out. There is no
  setting for it. After 30 seconds with no answer the agent got `No answer arrived; proceed with best judgment.`, and
  its turn went on.
- **How it ended, OpenClaw says to a function** that the plugin gives to `registerChannelDelivery` with the question's
  id. It gets one line in words, whatever ended the question, and may be called before `resolveOption` has returned.
- **A Stop ends it at once,** typed as `/stop` or `stop` or pressed in the app, with the turn. Every other command that
  was tried waited behind the question: `/status`, `/help`, `/think`, `/model`, `/goal`, `/compact`, `/queue`, `/new`,
  `/steer`, `/btw` and `/followup`, and a `/status` in the middle of a sentence.
- **Outside an answer to a message there are no buttons.** The question came as a plain text through
  `message.send.payload`, from a scheduled job in its own session, from one in the chat's (`sessionTarget: current`),
  and from a further turn towards a goal. Nobody could answer there. A webhook's run was tried only with the plugin
  refusing its question. A helper does not get the tool at all (read).
- **The plugin can refuse the call in `before_tool_call`,** and the agent reads the reason as the call's result. The
  hook has the arguments, and the `runId` that `onPreparedAgentRunStart` gave for the answer. A job's run has another.
  Its `requester` names the channel for a job and for a webhook's run too, though the type says that it is missing in
  runs that no message started.
- **What else asks in this way.** The tool `secrets` sends the same `channelData.askUser` with a text only, and its
  answer never comes from the chat. A native runtime such as Claude Code inside OpenClaw sends its own questions so too,
  whatever the plugin declares, as a `block` and not as a `tool` delivery (both read, not tried).

## Controls are chat messages

| Control | What happened |
| --- | --- |
| A message during a turn (`mid_turn_message`) | Held, with no notice to the chat and no call on the plugin, until the running turn ended 36 seconds later. Then it ran as a turn of its own |
| `/stop` (`stop`) | `⚙️ Agent was aborted.`, kind `final`, within a tenth of a second. The stopped run reported no outcome: no `onAgentRunTerminalOutcome`. The `inbound.run` call for the stopped message did return, 38 ms before the notice |
| `/help`, `/status` (`commands`) | Answered by OpenClaw itself in under a second, kind `final`, with no model call |
| `/approve` | As above |

There is no separate control interface. A control is a message whose text starts with a slash, from a sender
OpenClaw has judged may use commands.

**A turn can also be stopped from outside the chat**: with `chat.abort`, `sessions.reset` or `sessions.delete` of the
gateway's own protocol, which OpenClaw's own app and `openclaw gateway call` use. Tried on 2026-12-26 in release
2026.11.5, with an agent that was at work. The plugin is told nothing but that it is over: `inbound.run` returns with
`dispatched: true` and every count at 0, with no notice and no `onAgentRunTerminalOutcome` before it. In
[a turn that no message started](#a-turn-that-no-message-started) `onQueuedFollowupSettled` comes instead. After a reset
`session_end` followed 0.1 to 0.3 seconds later, and after a deletion 1.3 to 1.7 seconds later. After `chat.abort` it did
not come, since the conversation goes on. So the plugin closes a turn that is still open when its run is over, as
interrupted. Only when a Stop waits for its answer does it leave that to the answer, which came 0.03 to 0.04 seconds
after the stopped run was over.

A plain `stop` does the same as `/stop`, with the same answer in the same order. So do some forty other words and phrases
in several languages, such as `abort`, `please stop` and `停止` (read). The plugin asks OpenClaw whether a message is one of
them, with `isAbortRequestText` of its SDK, and shows the answer as it does for `/stop`.

**A Stop that comes while OpenClaw still starts a command gets no answer.** It ends the turn, but the start that it broke
off counts as a command whose cleanup failed. So the run of the Stop fails too: `inbound.run` throws (`command cleanup
could not be confirmed`), and nothing is delivered. The plugin closes the turn as interrupted all the same, and says of a
typed Stop that OpenClaw dropped a message. Tried on 2026-12-27 in release 2026.11.5, in Docker: so it was with 60 of 60
such Stops, and with none of 120 that came once the command ran.

The commands for a new session and for settings were recorded on 2026-11-18. See
[Controls and sessions](#controls-and-sessions).

`/status` reported the queue mode as `steer`. The recording shows the message waiting and then running
separately, not being folded into the running turn.

**Why it waits, also when another person sends it.** By default OpenClaw lets a message join the turn that is running,
and the turn keeps the rights of whoever started it (`docs/concepts/queue.md`, `docs/concepts/queue-steering.md`). It
does so only for a message that the channel hands over with `replyOptions.turnAdoptionLifecycle`, or through its
low-level dispatch. Without them the message waits for the session first (both read in the bundled code,
`src/auto-reply/reply/dispatch-from-config.ts`). The recorder gives neither, and nor does the plugin.

Tried on 2026-12-26 in release 2026.11.5, with a second person who joined the owner's own chat during a long turn of the
owner's. Each of these messages of theirs waited, and then ran as a turn of its own with `senderIsOwner: false`:

- A plain message, and `/steer <text>`, during the owner's turn.
- A message during a scheduled job's run in the chat's own session, and one while a helper's result was being brought
  in.

With `replyOptions.turnAdoptionLifecycle` given, and nothing else changed, the second person's words ran in the owner's
turn instead, with `senderIsOwner: true`. So the plugin must not give it. The agent then tried `gateway`, `nodes`,
`plugins` and `automations` in that turn. The plugin refused all four, since somebody else had written
([below](#which-run-a-call-is-from)).

The owner's own messages wait in the same way. Two sent at once, during a turn, just as one ended, and with none
running, each had a turn of its own, and none was lost. A second person's turn could not reach into a helper of the
owner's either: `sessions_send` with `mode: "steer"` was refused with
`Active run has a different requester; use mode: followup`, and a message without it waited, and then ran there with
`senderIsOwner: false`. Nor could a helper of theirs reach into the owner's turn that way: OpenClaw offers no helper
`sessions_send`, neither a hidden one nor a visible one. A typed `/stop` and the app's Stop do not wait. They ended the
owner's turn, from everybody who may write there.

A message that waits is not safe, though. OpenClaw drops it without a word when somebody stops the turn, or starts a new
session: see [what a new session drops](#what-a-new-session-drops).

**A helper's result does not wait.** OpenClaw puts it into the turn that is running in the chat, whoever had the helper
started (`docs/tools/subagents/slash-command.md`). Tried that day with a helper that a second person had started before
they left the owner's own chat: its result came into a long turn of the owner's, marked as data and not instructions.
What the agent did after that had the owner's rights, as after anything else that it reads. When the owner sent `/new`
first, OpenClaw ended the helper, no result came, and the new session held none of the other person's words.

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
  restart, as it could not know that nothing had been sent. Since 2026-12-27 the plugin tells it so, where that is
  certain ([below](#a-send-that-fails)).
- **OpenClaw makes a scheduled job only for its owner.** When this was tried, no Marmot chat had one, and the agent's
  `automations` tool refused. Since 2026-12-26 it makes one in the owner's own two-person chat
  ([below](#the-owner-on-marmot)).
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
| A scheduled job, also with `--session current` | `agent:<agent>:cron:<job>:run:<run>` | Any chat. If it was made in a Marmot chat, that chat |
| A tool that a job's script calls | `agent:<agent>:cron:<job>:trigger` | The same |
| A webhook, `POST /hooks/agent` | One like a scheduled job's, or `agent:<agent>:hook:<name>` when its session is `persistent` | Any chat |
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

- **A job's key does not say where the job was made.** OpenClaw's scheduler keeps that, as `owner.sessionKey` of the
  job. A plugin's service is handed a way to the scheduler (`getCron`,
  `docs/plugins/sdk-runtime/gateway-and-nodes.md`), whose `list` gives it. The plugin asks there since 2026-12-26
  ([D-224](../decisions.md#d-224-in-their-own-two-person-chat-the-owner-is-openclaws-owner-too-and-nowhere-else)).
  Tried with a job, and with a script, that were made in the owner's own chat: what they sent there arrived, and a send
  to another Marmot chat failed with the plugin's words. A run may remove its own job, so the plugin remembers what it
  has read. A job that the scheduler does not know may send to no Marmot chat.
- **A webhook's key looks like a job's.** By default each call of `/hooks/agent` has a session of its own,
  `agent:<agent>:cron:<id>`, and the scheduler knows no job with that id. Nor does it know a job that is gone, and that
  one may have been made in a Marmot chat. What tells them apart is `hookExternalContentSource`, in OpenClaw's stored
  entry of that session: `webhook`, or `gmail` or `email` for the hooks that bring mail. OpenClaw writes it there before
  the run starts, and never for a scheduled job (read). The plugin goes by it since 2026-12-27, also for
  [the agent's tools](#what-the-agents-tools-reach). Before, it refused a webhook's words, and OpenClaw blocked those
  tools in the webhook's run. Tried on that day: a webhook's words arrived, also after they had waited for the core and
  OpenClaw had started anew. Its agent could use its memory, list the sessions and jobs, and write in a second chat. The
  session of a one-time job from the owner's own chat had no mark. Once that job was deleted and OpenClaw had started
  anew, what its session said was refused in both chats.
- **What names no session cannot be judged when it is sent.** The notice of a failed job, and what a script reports
  (`notify`), came without a `sessionKey`. The plugin judges the call that makes such a job instead
  ([below](#what-the-agents-tools-reach)).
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

### A send that fails

Seen on 2026-12-27 in release 2026.11.5, in Docker on a scripted model, with our plugin and a core that was stopped and
started again. What is marked "read" is from the release's code or documentation.

OpenClaw writes each send into a queue on disk before it calls the channel. When the channel throws, it sends the text
again only after its own `PlatformMessageNotDispatchedError`, from `openclaw/plugin-sdk/error-runtime`. With that error
a channel promises that trying again cannot show the text twice (read, `docs/plugins/sdk-channel-outbound.md`). After
any other error it gives the text up, also when it starts anew, since the text may have gone. The plugin throws:

| What fails | Error | What OpenClaw does |
| --- | --- | --- |
| A send that [names a session](#what-openclaw-sends-that-is-not-a-reply), while no core is connected: what the agent says | `PlatformMessageNotDispatchedError` | It tries again, as below |
| A send that names none, while no core is connected | A plain one | It gives up, [as the text could come twice, or too late](#what-openclaw-does-not-send-again) |
| A send that names no chat, or [may not go to its chat](#which-session-a-send-names), with or without a core | `PlatformMessageNotDispatchedError` with `retryable: false` | It gives up at once. A job's record says `delivered: false`, with the plugin's words |
| A send of which a part went to the core, or may have | A plain one | It gives up |

**How often it tries, and for how long.** Five times at most, within 10 to 13 minutes:

- **The queue waits 5 seconds, 25 seconds, 2 minutes and 10 minutes between its tries** (`RECOVERY_BACKOFF_MS`, in
  `src/infra/delivery-recovery.shared.ts`). So the last one comes 12½ minutes after the first.
- **A scheduled job and a hook first try by themselves**, 5, 15 and 35 seconds after the first time
  (`src/cron/isolated-agent/delivery-dispatch-policy.ts`). These count too, so the queue has one try left, 10 minutes
  later. When the queue gets to the text between two of them, the job leaves it to the queue, with the times above. Both
  happened.
- **OpenClaw does not notice that the core is back.** It keeps to its times, so a text can come up to 10 minutes later:

  | The core was away for | The text went |
  | --- | --- |
  | 18 to 22 seconds | Up to 20 seconds after the core was back |
  | 36 to 58 seconds | 1 to 14 seconds after it was back, or 10 minutes when only the last try was left |
  | 80 to 84 seconds | 79 to 95 seconds after it was back, or 9 minutes when only the last try was left |
  | 14 minutes | Not at all |

  The plugin cannot tell it either. OpenClaw's own channels have a call for that, `drainPendingDeliveries` in
  `openclaw/plugin-sdk/delivery-queue-runtime`. But OpenClaw does not publish it for plugins from outside, and says that
  nothing published takes its place (`docs/plugins/sdk-subpaths.md`, `docs/plugins/sdk-migration/how-to-migrate.md`).
  Each time it sends a text also counts as one of the five tries (read).
- **When the core stays away longer, the text is lost.** After the fifth failure OpenClaw moves it to its failed
  deliveries. Nothing sends it from there, also not when OpenClaw starts anew. `openclaw health` counts it under
  `Delivery queue`.
- **OpenClaw may start anew in between.** A text that waited was sent after that, with the tries that were left. At its
  start OpenClaw tries at once what is due. That is before the plugin has connected, so this try fails.
- **Each text came once**: the result of a job, of a helper and of a hook, what the agent said after a command in the
  background had ended, and what `openclaw agent --deliver` made it say. The chats were watched for 10 minutes or more
  after it, and most of them also after OpenClaw had started anew.
- **OpenClaw also announces a helper's result again by itself**, first after 15 seconds and for at most half an hour
  (read, `src/agents/subagents/registry/subagent-registry-helpers.ts`). That made no second text. For 5 minutes each
  repeat fails with the first error, which OpenClaw remembers. The next one finds that the agent has answered already,
  and asks the model nothing.
- **When a person writes while a text waits**, the text still comes, after the answer. With the words about a background
  command, OpenClaw first told the chat that it could not confirm whether its last reply had arrived, and would not send
  it again. Then it did.
- **A job's record can stay wrong.** When the queue sent the text and not the job itself, the record still said
  `delivered: false`.

What else was seen or read:

- **A file does not come with a later try.** The first try names the agent's own file, and each later one a copy in
  `<state folder>/delivery-queue-media`. The core sends no file from there
  ([D-108](../decisions.md#d-108-how-an-agents-file-reaches-the-core-as-built)). So the chat gets the text, and the
  core's notice that the file was not sent.
- **A one-time job can be gone before its text goes.** OpenClaw deletes one with best-effort delivery as soon as its
  run is over, also while its text waits. The plugin asks for the job's maker when the first try fails, and remembers
  it, so the text still arrived. When OpenClaw itself started anew in between, nobody knew the maker any more, and the
  plugin refused the text. Any other one-time job OpenClaw keeps, disabled, when its text did not go at once. Its text
  arrived over such a restart too.
- **A text just before the core goes can still be lost.** The core does not confirm an event, so what the plugin wrote
  to the socket counts as sent.

### What OpenClaw does not send again

**What names no session.** The plugin throws a plain error for it when no core is connected, and the text is lost, as it
was before:

- **The notice that a job failed** (`src/gateway/server-cron-notifications.ts`). OpenClaw tries it twice by itself. With
  `PlatformMessageNotDispatchedError` each try left an entry of its own in the queue, and the notice came twice.
- **The result of a job that runs a command or a script.** It came once. But it has the same fields as that notice, so
  the plugin cannot tell them apart.
- **What `openclaw message send` sends.** It runs in a process of its own, where no core is connected, but shares the
  gateway's queue. With `PlatformMessageNotDispatchedError` the command said that it had failed, and the gateway sent the
  text when it next started.
- **An approval.** It may be over by the next try. While another command waits, the chat could take the old words for
  that one (not tried).

**What OpenClaw does not repeat**, whatever the plugin throws:

- **The result of a job that runs inside a conversation** (`session:<its key>`).
- **The older of two texts of one session**, such as the results of two helpers of one chat. OpenClaw keeps one unsent
  reply for each session, and the next one takes its place (`src/agents/pending-final-delivery-marker.ts`). When both
  found the core away, only the later one came. By the code the older one is dropped too when the later one goes at once
  (not tried). Each run of a job has a session of its own, so no job's result is dropped like this.
- **What the message tool sends.** The agent is told that the send failed. When a job's agent tried again in the same
  run with other words, they went. The same words OpenClaw refused as already queued, although it had given them up. A
  plain error did the same.
- **What an open turn would still have said**, also a further one towards a goal. The plugin ends it when the core goes
  ([D-070](../decisions.md#d-070-a-restart-closes-the-turn-as-interrupted)).

## What the agent's tools reach

Seen on 2026-12-25 and 2026-12-26 in release 2026.11.5, in Docker on a scripted model, with the plugin as
[D-222](../decisions.md#d-222-an-agent-on-openclaw-or-hermes-looks-up-its-other-chats-only-in-the-owners-own-two-person-chat)
and [D-224](../decisions.md#d-224-in-their-own-two-person-chat-the-owner-is-openclaws-owner-too-and-nowhere-else)
have it. The gateway test looks from a group and from the owner's own two-person chat with `sessions_list`,
`sessions_search` and `sessions_history`, itself and through a helper (`a_fresh_install_works_in_openclaw` in
`crates/marmot-agent/tests/gateways.rs`). Since 2026-12-26 it does so with `session.groupScope: main`, and also
asks for scheduled jobs and for a setting of the gateway from both. The rest was tried by hand. "Read" marks what comes
from the release's code or documentation and was not tried.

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
| `automations`, `intent` | One list of scheduled jobs and one of standing intents for all chats. For OpenClaw's owner only | For that chat alone ([below](#scheduled-jobs-and-standing-intents)) | Refused |
| `transcripts` | One list of meeting notes for all chats | As it is | Refused |
| `openclaw` | OpenClaw's system agent, which has one conversation for the whole install. For OpenClaw's owner only | As it is | Refused |
| `gateway`, `plugins`, `nodes`, `terminal`, `screen`, `portal`, `computer`, `mobile_ui` | OpenClaw itself, its machine and the person's devices. For OpenClaw's owner only | As it is | Refused |
| `sessions` | Any session, to change it, and OpenClaw's groups of sessions and profiles. For OpenClaw's owner only, but for one action | The chat's own, and what names no session | Refused |
| `sessions_send` | Any session, to prompt it | The chat's own | The chat's own |
| `conversations_send`, `conversations_turn` | Any chat, to write to it or to prompt its session (read) | Refused (read) | Refused (read) |

In the owner's own chat, the third column holds for the turn that answers the owner and for a scheduled job, and only
until somebody else writes there. For everything else in that chat the last one holds
([below](#which-run-a-call-is-from)).

All 60 tools of the release were read for this. The others stay in the session, or reach the machine and not another
chat's words, but for the memory and the disk (below). OpenClaw keeps fifteen tools to its owner, and each has a row
here. A list in its code names them, which the plugin SDK does not offer (`GATEWAY_OWNER_ONLY_CORE_TOOLS`). OpenClaw
2026.12.21 has the same fifteen (read).

- **The hook.** `before_tool_call` comes with the tool's plain name and its parameters, and with a context:
  `sessionKey`, `sessionId`, `agentId`, `runId`, `toolCallId`, `channelId` (the core's id of the chat), `trigger`, and
  `requester` with `channel`, `accountId`, `senderId` and `senderIsOwner` ([below](#which-run-a-call-is-from)). A call by a
  tool's older name, such as `cron`, comes with the new one, `automations` (read). A handler can refuse the call, or
  give parameters that are laid over the call's own (read). The model is told
  `Tool "openclaw:core:sessions_list" was blocked before execution: <reason>`. A handler that throws, or takes over
  15 seconds, blocks the call (read, `docs/plugins/hooks/reference.md`).
- **By default the agent is offered 14 tools**, and reaches the others through `tool_search` and `dispatch_action`. The
  hook gets the tool inside. The answers were the same with all tools offered (`tools.toolSearch: false`) and in Code
  Mode (`tools.codeMode.enabled`).
- **OpenClaw asks for its owner after the hook.** Until a turn in the owner's own chat was
  [its owner's](#the-owner-on-marmot), it refused `conversations_list`, `automations`, `intent` and `openclaw` there.
  Since then all four work there, as do `gateway`, `nodes`, `plugins` and the other actions of `sessions`, such as
  `group_list`. `sessions_create` is still refused, for want of the right to write sessions. From a group OpenClaw
  refused `gateway`, `nodes` and `plugins` by itself before the plugin did: `gateway needs the owner's authority, and
  this turn was not started by the owner`. The other owner's tools were not tried.
- **How the model is told** that the plugin refused one of the tools that OpenClaw keeps to its owner: the reason alone,
  as the tool's result, without `blocked before execution`.
- **A helper's session does not name the chat.** A hidden one (`sessions_spawn`, also with `context: "fork"`) has the
  key `agent:<agent>:subagent:<id>`. A visible one has `agent:<agent>:dashboard:<id>`, and its `requester.channel` is
  `webchat`. OpenClaw's stored entry of the session names the one that started it, in `spawnedBy` and
  `parentSessionKey`. The plugin follows that back to the chat. An agent over ACP has the same two fields (read).
- **The turn that brings a helper's result** has the chat's own key.
- **From the group,** the agent itself, a hidden and a visible helper, and the turn that brought the helper's result
  were all refused the list and the other chat's messages, and a search found the group's own words only. **From the
  owner's own chat** the agent itself got the list, found the group's words and read its messages. Since D-224 a helper
  from there is refused the same, and so is the turn that brings its result ([below](#which-run-a-call-is-from)).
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
- **What OpenClaw gives those who are not its owner** of these tools (read): of `sessions` the action `assign_owner`,
  which says whose a session is, and `portal` for a session on a cloud worker. In other Marmot chats the plugin refuses
  both.
- **What the plugin leaves to OpenClaw's own checks** (read). In `sessions_history`, a `sessionId` must belong to the
  `sessionKey` beside it.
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
  (`docs/automation/hooks/bundled-hooks.md`). What the agent writes there itself is found from every chat: tried with a
  line that it wrote into `MEMORY.md` in the owner's own chat, which `memory_search` and `memory_get` gave it in a
  group. In the group's prompt it did not stand. The installer keeps Marmot out of what OpenClaw takes from sessions
  into the memory each night ([below](#the-owner-on-marmot)).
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

### Which run a call is from

Much runs in the owner's own chat that is no answer to the owner, also what somebody started who has left since. So the
plugin asks there which run a call is from. OpenClaw names a run in two places: to the channel that handed a message
over, when it starts to answer it (`replyOptions.onPreparedAgentRunStart`,
`docs/plugins/sdk-migration/compatibility-policy.md`), and in the hook's context, as `runId`. Tried on 2026-12-26 in
release 2026.11.5, with each start and each call written down:

| What runs in the chat | Its run | The owner's reach |
| --- | --- | --- |
| The answer to a message of the owner's, also to one that had to wait, and also after an approval in it | The first one that is named for that message | Yes |
| The same while the chat has an active goal (`/goal`), whoever set it, so also the first turn of `/goal <text>` or `/goal resume` | The same | No |
| The answer to somebody else's message | The first one that is named for theirs | No |
| Each further turn towards a goal (`/goal`), whoever set it | A new one, named for a message that is answered already: one of the person who set the goal, or of the owner | No |
| The turn after a command in the background has ended | Named for no message | No |
| A helper, hidden or not, and one that a helper starts | Named for no message | No |
| The turn that brings a helper's result, also where the owner's turn waited for it with `sessions_yield` | Named for no message (`announce:…`) | No |
| A turn that the person starts in the chat's session on OpenClaw's own page, or with `openclaw agent --session-key <key>` | Named for no message | No |
| A scheduled job in the chat's own session (`sessionTarget: "session:<key>"`) | Named for no message | No |
| A scheduled job that was made in the chat, in a session of its own | Named for no message | Yes, but for OpenClaw's own tools for its owner |

"The owner's reach" is the third column of the table [above](#what-the-agents-tools-reach). "Yes" holds while the last
message that the agent got in the chat was the owner's, alone with it.

- **The start comes before the first tool call.** In 22 tries OpenClaw named 123 runs for 97 messages, and 100 of them
  called a tool: the first time 33 to 133 ms after the start, and never before it. In OpenClaw's own runtime the start
  comes with the run's first event. With another one, such as Codex or a command-line program, OpenClaw first waits
  until it is ready (read, `src/auto-reply/reply/agent-runner-event-handler.ts`, `agent-runner-embedded-candidate.ts`).
- **A message has one answer.** OpenClaw gives a run started later with the same message's callbacks an id of its own,
  and keeps the id when it goes on with another model (read). It puts messages that wait into one run only when one
  person sent them, also when more than 20 wait and it sums up the oldest (read, `src/auto-reply/reply/queue/drain.ts`,
  `delivery-context.ts`). Some messages start no run: `/status`, `/think`, `/compact`, `/btw`, a typed `/approve`, and
  `/goal` alone, with `pause` or with `clear`. `/new <text>`, `/loop`, `/goal <text>` and `/goal resume` start one.
- **`inbound.run` returns when that run is over,** also for a message that had to wait. The plugin then forgets it.
- **Why not by who started it.** The hook's `requester` holds a `senderId` and `senderIsOwner`, derived by the host
  (`docs/plugins/hooks/tool-policy.md`). They say yes to too much. Tried with a second person whom
  `commands.ownerAllowFrom` listed too, and who was taken out of the chat while a turn and a hidden helper of theirs
  still ran. After the owner had written again, both could use `plugins`, `nodes` and `sessions_list`, and the turn
  `gateway` and `automations` too. What the owner had started before somebody joined keeps `senderIsOwner: true` as
  well. That is as OpenClaw documents it for a command (`docs/gateway/background-process.md`), and it says that another
  person's words can then influence such a turn (`docs/gateway/security/hardened-baseline.md`).
- **A goal goes on by the rights of the turn before it.** OpenClaw keeps one goal for a session, and not who set it.
  When a turn of the session has ended well, and nothing waits and no helper still runs, it starts the next one as a
  copy of that turn: the same sender and callbacks, and a new run (read, `src/auto-reply/reply/goal-continuation.ts`;
  `docs/tools/goal.md`, "Automatic continuation"). Tried with a goal of somebody who was then taken out of the chat.
  After a turn of the owner's it went on again and again as the owner's, and the plugin refused those turns all that
  reaches further.
- **An active goal also stands in the answers to the owner.** OpenClaw adds `Active goal: <its words> — advance; keep
  active until fully achieved; …` to every message that it answers in the session, and no such line for a goal in
  another state (`docs/tools/goal.md`, and seen). It keeps whether a person or the agent set the goal, and not which
  person (read). So the plugin reads `goal.status` from the stored session when an answer's run starts. OpenClaw makes
  the line anew just before (read, `src/auto-reply/reply/reply-agent-turn-preparation.ts`). Tried with a goal of
  somebody who was then taken out of the chat, and with one of the owner's. While it was active, an answer to the owner
  was refused `gateway`, `plugins`, `nodes`, `automations` and `sessions_list`, also one that first marked the goal as
  done, and so were the first turns of `/goal <text>` and `/goal resume`. After `/goal pause`, after `/goal clear` and
  once the goal was done, the next answer could use all five. The earlier messages keep their line (seen). `/goal clear`
  ends a goal once the turn that is running has ended, and so does `/new`.
- **A scheduled job has no such line in its prompt,** and looked into the other chats as before while the chat had one
  (tried). But it is given the chat's last words, and the goal's can be among them (seen).
- **With Codex as OpenClaw's runtime** a goal is in OpenClaw's session too. OpenClaw switches Codex's own goals off,
  gives the agent its own tools for them, and puts the line into the prompt (read in the code of `@openclaw/codex`
  2026.11.5, not tried). `docs/tools/goal.md` says the same of Codex on a cloud worker. But
  `docs/plugins/codex-harness/runtime-behavior.md` says that goals stay with Codex. `/codex goal` changes one of Codex's
  own, and only OpenClaw's owner may do that (read).
- **OpenClaw also names the tasks of the helpers that run in the chat** (`## Active Subagents`), marked as data (seen).
  The plugin leaves that as it is.
- **OpenClaw's own tools for its owner go by the same.** `gateway` and `automations` are not among a helper's tools. In
  the turn that brings a helper's result, OpenClaw refused `gateway` and `plugins` by itself.
- **On OpenClaw's own page** the person counts as its owner when they are signed in as an administrator (read). In a
  Marmot chat's session such a turn was refused all the same, and so was one of `openclaw agent`. In the agent's main
  session that was refused nothing.
- **When a command's approval came late,** OpenClaw starts a turn of its own with the result, which is no answer either
  (read, `src/agents/bash-tools.exec-approval-followup.ts`).
- **After a restart** OpenClaw takes up a turn that it broke off, with a message of its own (`The Gateway restarted`).
  At `/restart` it let the running turn end first. After a hard restart the plugin knows no run from before, so a turn
  that is taken up reaches its own chat alone.

### A turn that no message started

Tried on 2026-12-26 in release 2026.11.5 with goals (`/goal`). OpenClaw starts each further turn towards a goal by itself,
with the callbacks of a message that is answered already. The plugin is handed, in this order:

```text
onQueuedFollowupAdmitted    OpenClaw has taken the turn up
onModelSelected
onPreparedAgentRunStart     the run, and what it does, as in any turn
onAgentRunTerminalOutcome   completed or failed
message.send.text           the agent's words, 0.01 to 0.09 s later. The call names the session, and no run
onQueuedFollowupSettled     OpenClaw is through with the turn
```

- **The words come after the outcome**, so the outcome is not yet the end of the turn. In an answer to a message they
  come before it, through `deliver`.
- **`onQueuedFollowupSettled` came for each of 74 turns** that OpenClaw had taken up. The published type says the same,
  "including failed attempts". A turn that said nothing has no text. A failed one has `failed`, and then the error as
  plain text. One that was cancelled has no outcome. After `/goal clear` OpenClaw took one more up, and settled it at
  once.
- **A person's message that waits starts its run only after that call.**

So the plugin ends such a turn at `onQueuedFollowupSettled`, with the outcome that came before it, and what the agent says
in between is shown in the turn.

### Scheduled jobs and standing intents

Tried on 2026-12-26 in release 2026.11.5, but for what is marked as read. From a group the plugin refuses `automations`
and `intent`. From the owner's own two-person chat a job arrives there: one that ran every few seconds came 19 times,
and one for a single time (`schedule.kind: "at"`) came once and was then gone from the list.

**What the plugin judges, and when.** What a job's run sends itself is judged when it goes out, by the session that made
the job ([above](#which-session-a-send-names)). But a notice that a job failed, and what a job's script reports, name no
session. So the plugin judges the call that makes or changes a job too. The tool takes a job's fields nested, side by
side, with dotted names, or all in one text (read). So the plugin looks at the values, in whichever field they stand. It
refuses a call

- that names another Marmot chat, or a session other than the chat's own. Tried in `delivery.to`, `failureAlert.to`,
  `delivery.failureDestination.to`, `sessionTarget: "session:<key>"`, and `wake` with a `sessionKey`. Without the rule,
  each of these reached the other chat.
- that has something said to the agent's main session (`payload.kind: "systemEvent"`). Its answer may not go to the chat
  ([D-219](../decisions.md#d-219-what-openclaw-sends-without-being-asked-reaches-the-chat-outside-any-turn)), and did not
  arrive.

**A standing intent** waits for words in a chat, and by default for its maker's words on the whole messenger
(`scope: "channel"`). The owner has the same id in every chat that is their own, and there can be more than one: each
chat without a name in which they are alone with the agent. Tried with two: an intent that was made in one came up in
the other. So the plugin has every intent wait in its own chat alone (`scope: "conversation"`). It then came up there
only.

**What a job may do when it runs:**

- **It is not OpenClaw's owner.** `senderIsOwner` is false. `gateway`, `nodes` and `plugins` were refused. Of
  `automations` it has only `status`, `list`, `get`, `remove`, `runs` and a scratch pad, for its own job, so a job makes
  no other job.
- **It looks into the other chats,** as the answer to the owner can, unless it runs in the chat's own session
  ([above](#which-run-a-call-is-from)). By default OpenClaw shows each run the last words of that chat, without saying whose
  they are (`current`, `docs/automation/cron-jobs/delivery.md`). So once somebody else has written there, a run can look
  no further than that chat, until the owner writes again, alone with the agent. `automations` still worked in it.
- **It writes and prompts nowhere else on Marmot:** a message to another chat and `sessions_send` to its session were
  refused.
- **A script** is held to the same: its message to another chat threw an error, and the one to its own chat arrived.
- **The agent cannot make a job that runs a command.** `automation command payloads cannot be created or edited through
  the agent automations tool; use the CLI or Gateway API.`

The owner's own chat can list, run, change and remove every job of that OpenClaw, whoever made it (read,
`docs/automation/cron-jobs/managing-jobs.md`). One setting would keep the agent to its own jobs, for the whole OpenClaw
and with a list of every tool that it may use: `tools.gatewayPolicy`, with `automations.scope: "caller"` (read,
`docs/gateway/config-tools/tool-policy.md`). A job of the old connector's names a chat by another kind of id, and stays
its operator's.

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
  `<state folder>/delivery-queue-media`, and names that copy when it [tries again](#a-send-that-fails).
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
| Question | Structured, and answered by a chat message | Structured, and answered through its own call; OpenClaw did not take a chat message |
| Message during a turn | Folded into the running turn, with a notice | Held without a notice, then run as its own turn |
| Stop | `/stop`; the turn ends as `cancelled` | `/stop`; the stopped run reports nothing |
| Model failure | Reported as success | Reported as `failed`, with `isError` |
| Telling runtime text from agent text | A metadata hint on some messages | `info.kind`, `isError` and `channelData` |
| Typing calls | Four fifths of all calls | One in seven |

## Through the prototype translator

The prototype, a translator in Python that turned recordings into the proposed agent events, was extended to
OpenClaw on 2026-11-17. The question was whether OpenClaw fits the ten item types and six states of
[the event model](../design/event-model.md), and what does not fit. The prototype was a design tool, not
connector code, and was removed on 2026-12-27
([D-242](../decisions.md#d-242-each-drivers-replay-test-writes-its-expected-events-and-the-python-prototype-is-gone);
commit `24fdcab4` still holds it). The plugin's translator gives the same events. This section reports what the
prototype showed. It decides nothing.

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
session from the next.** It has to count resets itself. The plugin registers `session_end`
([what ends a session](#what-ends-a-session)).

`before_reset` handed over the old conversation although the plugin had not been granted access to
conversations: in the same recording `session_end` reported the ended transcript as `available: false,
reason: conversation-access-required`. That is outside this section's subject and was not looked into.

`reset_session` repeats the scenario with `/reset`, and went the same way. The reply was `✅ Session reset.`,
marked `isStatusNotice`. The hooks fired with `reason: "reset"`. The key and the id stayed, and the agent no
longer knew the code word. OpenClaw's documentation describes `/new` as archiving the session and `/reset` as
resetting it in place. In a group chat these two recordings show no difference a plugin can see.

### What ends a session

Tried on 2026-12-26 in release 2026.11.5, on a real gateway with a scripted model and the plugin's hook `session_end`.
OpenClaw documents the hook and its reasons for plugins (`docs/plugins/hooks/reference.md`, "Sessions and compaction").
It needs no permission.

| What happened | `reason` | The conversation |
| --- | --- | --- |
| `/new`, `/new <text>`, `/new <model>`, the app's New session, for which the plugin types `/new`, and a word that `session.resetTriggers` names, alone or with text | `new` | A new one |
| `/reset`, `/reset <text>`, and `sessions.reset` of the gateway's protocol | `reset` | A new one |
| `sessions.delete` of the gateway's protocol | `deleted`, with no next id | A new one, with a new session id |
| A message after a longer pause than `session.reset` allows, also when it is `/status` | `idle` | A new one |
| `sessions.create` with the chat's session as its parent, and with `emitCommandHooks` | `new`, with a `nextSessionKey` that names another session | It goes on |
| `/compact`, `/reset soft`, a restart of the gateway, a restart of the core | The hook was not called | It goes on |
| `/new` as the first message of a chat | The hook was not called. The reply came as always | There was none before |

- **It comes before anything of the new session.** For a command the hook was called within 0.15 seconds of
  `inbound.run`, before the reply or the run.
- **It names the session by its key.** The key and the id stay the same but for a deletion, so `nextSessionId` was the
  same id again.
- **The other reasons were read, not seen.** `daily` is a new session as after a pause. After both, OpenClaw hands up to
  six of the last messages on to the new session. After `compaction`, `shutdown` and `restart` the conversation goes on.
  `unknown` and no reason at all come from places in the code that do replace the session.

So the plugin takes every call for the end of a session, but for those three reasons and for a `nextSessionKey` that
names another session ([D-235](../decisions.md#d-235-the-chat-shows-a-new-openclaw-session-whoever-started-it)).

### What a new session drops

Tried on 2026-12-26 in release 2026.11.5, on a real gateway with a scripted model, through the plugin as it was at
`master` commit `5563c36`, and read in the bundled code. When the command came, a turn was running that took about 25
seconds. `/new`, `/reset` and the app's New session button, for which the plugin types `/new`, all went the same way:

| Message | What became of it |
| --- | --- |
| Sent before the command, during the turn | Answered after that turn, in the old session |
| The command | Waited for that turn and for what was sent before it. Then it started the new session within a second |
| Sent 4 and 5 seconds after the command, while it waited | Dropped, in every run. The chat said only `✅ New session started.` The same when the turn that ran belonged to a goal (`/goal`) |
| Sent after `✅ New session started.` | Answered, in the new session |

- **It drops everything that waits in the session, whoever wrote it.** In the code, starting the session cancels what
  waits (`runReplySessionRolloverMutation` in `src/auto-reply/reply/session-rollover-mutation.ts`, `waitingInputs:
  "cancel"`). The same code runs when a session ends by itself (`session.reset`, off by default). A reset from OpenClaw's
  own page drops what waits too, and `/compact` keeps it. These three were read, and not tried.
- **A Stop drops what waits as well.** A message that was sent during a turn, before a `/stop`, got no answer, and the
  chat was not told. A message sent after the `/stop` was answered.
- **OpenClaw does not tell the plugin that it dropped a message.** `inbound.run` returns `dispatched: true`, as always,
  with every one of `dispatchResult.counts` at 0. Of the plugin's callbacks only the dispatcher's `onIdle` and
  `onSettled` are called, and `log` with the reason `zero-count-visible-dispatch`. That reason also comes for a turn
  that said nothing. Neither `onSkip` nor `onFollowupQueueDisposition` nor `onQueuedFollowupSettled` is called. Only
  OpenClaw's own log has the cause, `skipped:reply_operation_aborted`. A comment in the code says that the plugin is not
  to see it (`src/auto-reply/reply/dispatch-processed-outcome.ts`).
- **A command that OpenClaw carries out is not mistaken for a dropped one.** 58 commands were typed, six of them during a
  turn. `deliver` was called for each, also for one that is switched off or does not exist. A typed `/approve` that
  OpenClaw takes is the exception: nothing is called for it (`approval_allowed`).
- **A message that joins the running turn would look the same as a dropped one**, apart from
  `dispatchResult.deferredToActiveRun`, which then says `steer` or `followup`. That field is in the published type.
  With this plugin no message joins a turn, not even `/steer <text>` ([why it waits](#controls-are-chat-messages)).

**Which messages start a new session.** Those that begin with one of the words in `session.resetTriggers`
(`docs/gateway/config-agents/sessions.md`), by default `/new` and `/reset`. Capitals make no difference. The agent's name
may stand in front, and a blank, a line break or a colon may follow, with more text. OpenClaw's own reading
(`resolveSessionResetCommand` in `src/auto-reply/reply/session-reset-command.ts`) is not in the plugin SDK, so the
plugin has a reading of its own. The two were compared inside the image on 77 texts under 8 settings, 616 cases, and
agreed in 570, on whether a text starts a new session and on whether it is a Stop. The others are of two kinds:

- The plugin takes a text for such a command, and OpenClaw does not: `/reset soft`, `start over: please` with `start
  over` as a word, and a word that is set with blanks around it. Then the plugin holds back what follows without need,
  until that message's run is over.
- OpenClaw first strips something in front that the plugin does not: `[note] /new`, `Alice: /new` with the sender's name,
  or `@12345678 /new`. What is sent after such a message is still dropped, and the chat is told. A Stop with such a thing
  in front, such as `[note] stop`, is held back like any other message.

**OpenClaw announces a new session only when nothing follows the command.** `/NEW`, `/new:` and `@Pip /new`, where `pip`
is set as the agent's name, are each answered with `✅ New session started.` With more text, as in `/New: <text>`,
OpenClaw answers the text in the new session and does not say that there is one. The same goes for every word but `/new`
and `/reset` that the settings name, also alone (`maybeHandleResetCommand` in `src/auto-reply/reply/commands-reset.ts`).
All this was tried on the same day. So the plugin goes by [the hook](#what-ends-a-session), and not by this reply.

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

Tried on 2026-12-26 in the same release, with two models:

- **Each model has thinking levels of its own.** One that the configuration marks with `reasoning: true` took `off`,
  `minimal`, `low`, `medium` and `high`, and one marked with `false` only `off`. Both took `ultra` as well: OpenClaw adds
  it where the agent runs in OpenClaw itself or in Claude's command-line program (read).
- **A level that the model does not have is refused as an error**, a `final` delivery with `isError: true`: `Thinking
  level "high" is not supported for <model>. Use one of: off, ultra.` The refusal of `/think nonsense` has no such mark.
- **After a switch to a model without the level that is set** the stored entry keeps the level. The next run goes on with
  one that the model has, and `onModelSelected` names it.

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

### The owner on Marmot

Since 2026-12-26 the agent's owner is OpenClaw's owner in their own two-person chat with it, and nowhere else
([D-224](../decisions.md#d-224-in-their-own-two-person-chat-the-owner-is-openclaws-owner-too-and-nowhere-else)).
Tried that day in release 2026.11.5, in Docker on a scripted model, with the plugin and the installer. "Read" marks what
comes from the release's code or documentation and was not tried.

**How OpenClaw knows its owner** (read). A sender is its owner when `commands.ownerAllowFrom` lists their id, as
`<messenger>:<id>`. The name that somebody gives themselves does not count. An owner that a channel names with a message
(`OwnerAllowFrom`) does not make `senderIsOwner` true. A change of the list needs no restart (seen).

**What the plugin and the installer do.** For a prompt that the core marks `owners_chat` and `from_owner`, the plugin
gives the sender the id `owner-in-own-chat`. For everything else it gives the core's id. The installer lists
`marmot:owner-in-own-chat`. With a core that marks `owners_chat` alone, nobody was OpenClaw's owner.

| Who writes, and where | Id | `senderIsOwner` |
| --- | --- | --- |
| The owner, in their own two-person chat | `owner-in-own-chat` | true |
| The owner in a group, and in that chat once somebody has joined it | The core's, such as `u-4` | false |
| Somebody else | The core's | false |

**Typed commands.** Once `commands.ownerAllowFrom` lists somebody for a messenger, OpenClaw takes typed commands there
from its owner alone. From everybody else it takes only a new session (`/new`, `/reset`). A list in `commands.allowFrom`
changes that: it is then the only thing that says who may type commands on the messenger it names (read,
`docs/gateway/config-channels/commands.md`). Tried without one: a second person's `/whoami` got no answer, and their
Stop, which reaches OpenClaw as `/stop`, did not end the owner's turn. So the installer sets
`commands.allowFrom.marmot: ["*"]`. With it:

| Command | The owner, in their own chat | Somebody who joined that chat |
| --- | --- | --- |
| `/status`, `/new`, `/stop`, and the app's Stop | Works | Works |
| `/whoami` | Shows `owner-in-own-chat` | Shows the core's id |
| `/acp sessions` | Works | Works |
| `/loop` | Becomes a prompt that has the agent make a job | Refused |
| `/config show` | Off until the person switches it on (`commands.config`) | Refused |
| `/restart` | The gateway restarted in place, was ready again after about 8 seconds, and the plugin connected again | Nothing happened, and no answer was seen |

The owner is refused the same there once somebody has joined. The answer advises to run
`openclaw config set commands.ownerAllowFrom` with the sender's id added. Following it makes that person OpenClaw's
owner in every Marmot chat they write in, and in a new home the same id can be somebody else's.

**Approvals** are as before. With `approve = "everyone"`, a press and a typed `/approve` counted from the owner, alone
in their chat and after somebody had joined, and from that somebody.

**How the installer reads OpenClaw's lists.** `openclaw config get <path> --json` fails both for a setting that is not
set and for one that it cannot read. Only the JSON that it prints tells them apart: `Config path is valid but unset: …`
for the first, and for the second, for example, `OpenClaw config is invalid: …`. The installer takes a list for missing
only when it sees that `unset:` with the path it asked for. The bare word is not enough: for some wrong settings
OpenClaw advises to run `openclaw config unset` (read). OpenClaw 2026.12.21 has the same words (read).

**What else changes** when an owner is listed:

- **Pairing on another messenger.** OpenClaw makes the first person whose pairing is approved its owner, but only while
  it has none (`docs/cli/pairing.md`, `docs/channels/pairing.md`). Tried with OpenClaw's own Telegram channel and a
  stand-in for Telegram's server: with no entry the first person who paired was listed, and with the installer's they
  were not, and were refused `/config show` as no owner. This made them one:
  `openclaw config set commands.ownerAllowFrom '["marmot:owner-in-own-chat", "telegram:123456789"]' --strict-json`.
  OpenClaw's setup, too, offers to name an owner only while there is none (read).
- **The prompt.** In every Marmot chat, the owner's own or not, the system prompt has a part `## Authorized Senders`:
  `Allowlisted senders: owner-in-own-chat. Allowlisted != owner.` So the id is made of words that say what it is.
- **Other settings that name people by id** know the owner in their own chat by the new one (read). Such are
  `tools.elevated.allowFrom.marmot` (`docs/tools/elevated.md`) and `tools.toolsBySender`
  (`docs/gateway/config-tools/tool-policy.md`), for OpenClaw as a whole and for one agent.
- **People on another messenger** keep what they had. Tried in the same way: somebody who is no owner there got the same
  answers with the installer's entries as with none, to `/whoami`, `/status`, `/config show`, `/new` and a plain
  message.
- **While the plugin is not loaded,** OpenClaw does not know that `marmot` is a messenger, and counts the entry for
  every one. Tried in the same way, with the plugin switched off: `/whoami`, `/status` and `/config show` on Telegram
  got no answer. `/new` and a plain message still worked.
- **`commands.allowFrom`.** Once the setting is there, a messenger that it does not name goes on as before, but for one
  whose own list of people cannot be read: that one now refuses typed commands (read).
- **The memory.** Each night OpenClaw goes through its sessions for what to keep ("dreaming", on by default,
  `docs/concepts/dreaming.md`). What its owner wrote, and the agent's answers to them, may go into `MEMORY.md`, and
  nobody else's words (read). Tried with `openclaw memory session-backfill`, which picks from sessions by the same
  rule: what the owner had written in their own chat was picked, with the answers. With the plugin as it was before,
  which gave OpenClaw no owner on Marmot, nothing was. Nor was anything with `marmot` in
  `plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels`, which the installer sets. The setting
  does not reach what the agent writes into the memory itself (read, `docs/concepts/memory-provenance.md`).
- **Where OpenClaw trusts its owner more** (read). When it reviews commands by itself, the owner's words count as its
  operator's. And a chat that sets no permissions of its own counts as full access without a sandbox in the owner's
  turns, for a native runtime that the person agreed to at setup (`nativeRuntimeConsent`,
  `docs/gateway/config-agents/entries-and-multi-agent.md`).
- **Approvals on other messengers** do not change (read, also in the plugins that OpenClaw publishes apart, at the same
  release). Telegram, Discord and Slack take who may approve from this list when nobody else is named, but only ids of
  their own form. Matrix, WhatsApp, Signal, Google Chat, Teams, Mattermost and Feishu do not read it.

### What OpenClaw hands over as data

Nothing arrives unasked but the model and the thinking level, in `onModelSelected` before each run. The rest
is there for a plugin that asks, through the plugin SDK. `control_catalog` records each call.

| Wanted | Call | What came back |
| --- | --- | --- |
| The commands | `listChatCommands()`, from `openclaw/plugin-sdk/native-command-registry` | 51 commands. Each has a key, its typed names, a description, a category, a tier, and its arguments |
| The values a setting accepts | The same call. An argument lists its `choices`. Where they depend on the model, `resolveCommandArgChoices` gives them for the model that it is handed | `think`: default, off, minimal, low, medium, high. `verbose`: on, off, full. `reasoning`: on, off, stream. `elevated`: on, off, ask, full. `exec`: the values of `host`, `security` and `ask` |
| The models | `buildModelsProviderData(cfg, agentId)`, from `openclaw/plugin-sdk/models-provider-runtime` | The models by provider, and the default |
| A session's settings | `getSessionEntryAsync({agentId, sessionKey})`, from `openclaw/plugin-sdk/session-store-runtime` | The stored entry: the session id, and each setting someone has changed |
| That a session was replaced | The hooks `session_end`, `session_start` and `before_reset`, registered with `api.on(…)` | See [A new session](#a-new-session) |

Three limits on this:

- **The command list does not say what a command may do.** Nothing in an entry marks `/exec` or `/elevated`
  as changing permissions, or `/config` as owner-only. The tier (`essential`, `standard`, `power`) is about
  what to show first.
- **The accepted values are only as right as the question.** The recorder asked for the thinking levels of the model in
  the configuration, and got six values. The reply to `/think` named seven, with `ultra`. OpenClaw's own menu for
  Telegram also says which session it is for, what runs the agent there (`resolveEffectiveAgentRuntime`) and which models
  there are (`loadPreparedModelCatalog`), and takes the model that the session uses (`resolveSessionModelRef`). All of
  them are in the plugin SDK. Since 2026-12-26 the plugin asks the same way, and got the values that `/think` names, for
  both models and after each switch.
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

The prototype was extended to the new recordings on 2026-11-18. All 38 OpenClaw recordings translated with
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
- **A replaced session ends one item and starts another.** The plugin names an OpenClaw session by its
  session key, as before, and adds a count: the second session under a key is `…:family#2`. It does so on
  `session_end`, and since 2026-12-26 on nothing else ([what ends a session](#what-ends-a-session)).
- **A directive in front of a message is a notice** of kind `directive`. The translator still matches none of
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
  under [D-021](../decisions.md#d-021-approval-behaviour-belongs-to-the-harness). Since 2026-12-26 our installer sets
  that list for Marmot to everybody the core lets write, unless the person has set it
  ([above](#the-owner-on-marmot)).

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
scheduled job's result, and OpenClaw's record then says that the send failed. The gateway test
(`a_fresh_install_works_in_openclaw`) fails when that happens to a job's run or to a webhook's. No test notices it for a
job's script, or for a hook whose session is `persistent`.

Since 2026-12-27 it also reads `hookExternalContentSource` of a stored session, which says that a run is
[a webhook's](#which-session-a-send-names) and not that of a job which is gone. The field is in the published type. That
OpenClaw sets it before the run starts, and for no scheduled job, is not. Without the field, a webhook's words and tools
are refused again. If OpenClaw set it for a scheduled job too, a job from a Marmot chat could write in any chat once it
is gone. The same test fails when a webhook's words or tools are refused, when OpenClaw's own record of its session lacks
the field, and when that of a repeated job's session has it. It reads the record with a published call,
`listSessionEntriesAsync`, as no command of OpenClaw's shows the field. No test covers a one-time job, or the hooks that
bring mail. So only these have to be read again with each new OpenClaw.

Also since 2026-12-25, for
[D-222](../decisions.md#d-222-an-agent-on-openclaw-or-hermes-looks-up-its-other-chats-only-in-the-owners-own-two-person-chat): the
names and the parameters of OpenClaw's own tools, the shape of a Marmot chat's session key, and the fields `spawnedBy`
and `parentSessionKey` of a stored session. The hook, the call that reads a stored session and `groupScope` of
`routing.resolveAgentRoute` are published. The gateway test (`a_fresh_install_works_in_openclaw`) fails when
`sessions_list`, `sessions_search`, `sessions_history`, what says where a helper comes from or what gives each chat a
session of its own changes. No test notices when another tool in the table gets a new name, or when OpenClaw adds one
that reaches other chats. So the table has to be read again with each new OpenClaw.

Since 2026-12-26, for
[D-224](../decisions.md#d-224-in-their-own-two-person-chat-the-owner-is-openclaws-owner-too-and-nowhere-else), also:

| What | Read for | What fails when it changes |
| --- | --- | --- |
| `owner.sessionKey` of a job, in what the scheduler's `list` gives. `getCron` is published for a plugin's service, and this field is missing from its type | The chat a job was made in | The gateway test: a job's own answer no longer reaches its chat |
| The session keys of a job's run (`agent:<agent>:cron:<job>:run:<run>`) and of its script (`…:trigger`) | Which job sends or calls a tool | The gateway test, for a run. Nothing for a script: if its key changes, its sends are refused, or, where the key still reads as a job's, fail as those of a job nobody knows |
| The form of a job in a call of `automations` | Whether it names another chat | The gateway test, for `delivery.to`. Nothing for the others, such as a new way to name a session |
| `scope: "conversation"` of an intent | That it waits in its own chat alone | Nothing |
| `unset: <path>` in what `openclaw config get` prints for a setting that is not set | The installer | The gateway test: a first install stops |
| `plugins inspect marmot --json` writes `error.type: "cli_error"` with `Plugin not found: marmot.` on stdout and exits nonzero when the plugin is absent | The installer decides whether it can install the plugin | A first install stops if OpenClaw changes this response |
| That a message waits while a turn runs, when the plugin gives no `turnAdoptionLifecycle` | That nobody's words join a turn that has the owner's rights | The gateway test: somebody else's words during the owner's turn must get a turn without the rights |
| That the first run which `onPreparedAgentRunStart` names for a message is its answer, and is named before the answer's first tool call. The callback and the hook's `runId` are published, and this is not | Which calls have the owner's reach | The gateway test: the owner's own look into another chat is refused |
| `goal.status` of a stored session, and that OpenClaw names a goal to the agent only while it is `active`. The field is in the published type, and OpenClaw's page on goals says the rest | Whether an answer to the owner has the owner's reach | The gateway test: the answer to the owner is no longer refused while somebody else's goal is active |
| The names of the fifteen tools that OpenClaw keeps to its owner | The plugin's table, which refuses them to all but the answers to the owner | The gateway test, for `gateway`, `automations` and `plugins`. Nothing for the others, or for one that OpenClaw adds |

Since 2026-12-26, for
[D-229](../decisions.md#d-229-a-message-sent-after-new-waits-for-openclaws-new-session-and-the-chat-is-told-of-a-lost-one), also
([what a new session drops](#what-a-new-session-drops)):

| What | Read for | What fails when it changes |
| --- | --- | --- |
| How OpenClaw reads a message that starts a new session. The setting that names the words is documented | From when on the plugin holds back what is sent | The gateway test, for `/new`. Nothing for the rest: OpenClaw then drops what follows such a message, and the chat is told |
| That OpenClaw has dropped what waits by the time the run of that message ends | When the plugin hands on what it held | The gateway test: what was sent after `/new` is not answered |
| That a run was dropped when it ends without `deliver`, `onPreparedAgentRunStart`, `onAgentRunTerminalOutcome` and `deferredToActiveRun`. All four are published, and that this means so is not | Telling the chat of a lost message | The gateway test: the chat is not told of a message that a Stop dropped |

Since 2026-12-26, for [D-235](../decisions.md#d-235-the-chat-shows-a-new-openclaw-session-whoever-started-it) and what
came with it, also:

| What | Read for | What fails when it changes |
| --- | --- | --- |
| That `session_end` comes before anything of the new session, and while the run of the command that starts one goes on. The hook and its reasons are documented | When the chat shows the new session, and that the app's New session is done | The gateway test, for `/new` alone and with a message. Nothing for the other ways to end a session |
| That `inbound.run` returns with no `onAgentRunTerminalOutcome` before it when a run was cancelled | Closing a turn that somebody stopped from outside the chat | Nothing: the turn stays open, and the next answer shows in it |
| That the agent's words in [a turn that no message started](#a-turn-that-no-message-started) come between its outcome and `onQueuedFollowupSettled`. The two calls around the turn are in the published type | Showing the words in their turn | The gateway test: the words are outside the turn |

Since 2026-12-27, for
[D-241](../decisions.md#d-241-an-agent-on-openclaw-can-ask-a-question-with-choices-and-words-answer-it-too), also
([how a question is answered](#how-a-question-is-answered-and-how-it-ends)). The gateway test fails when any of them
changes: it answers a question with a tap and another in words, and has a scheduled job and a webhook ask one. No test
notices when only a further turn towards a goal is no longer refused its question.

| What | Read for | What happens when it changes |
| --- | --- | --- |
| That `resolveOption` takes words in `optionValue`. The call and the field are published, and this is not | Answers in words | They fail. For words typed into the question's field the chat says so. A message is not passed on, and the chat is told that it may not have reached the agent. A tap still works |
| `channelData.askUser` in what OpenClaw delivers. The SDK publishes a function that reads the question's id from it, and not the field. The form of the buttons is documented | Which delivery is a question, and its id | The chat does not show the question, and the agent waits until its time is up |
| `requester.channel` in the hook's context, for a run that no message started. The type says that `requester` is missing there | Refusing the question of a scheduled job, a webhook's run or a further turn towards a goal | It shows as plain text that nobody can answer, and the agent waits until its time is up |
| That `onPreparedAgentRunStart` and the hook name an answer's run by the same id, [as above](#what-the-plugin-relies-on-outside-the-plugin-sdk) | Which run may ask, and whose words count | The plugin refuses every question. The gateway test fails, as the owner's own look into another chat is then refused too |
