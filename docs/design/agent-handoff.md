# Optional failover to another agent

Status: proposal. Existing rules remain in force. Input to
[Q-08](../open-questions.md#q-08-how-do-several-agent-identities-run-together) and
[#268](https://github.com/marmot-protocol/marmot-agents/issues/268). Native account rotation is
tracked separately in [#297](https://github.com/marmot-protocol/marmot-agents/issues/297).

## What a person gets

Someone using several harnesses can choose whether an unfinished turn moves to another agent after
the current agent has exhausted its ordinary accounts and any configured fallback models. With
handoff disabled, the agent waits for capacity to return. If enabled, the owner chooses the allowed
destinations and their order. A room can stay pinned to one agent. The chat shows which agent took
over, and why; the user can stop or switch the agent. If every allowed destination is exhausted,
wait. Never start a cycle of switches.

Each install retains its own Marmot identity, permissions, credentials and sessions, as in
[D-035](../decisions.md#d-035-each-harness-install-is-its-own-identity-with-its-own-sessions).
Codex, Claude Code, OpenCode and Antigravity share the same proposed routing policy. Each must first
expose a reliable capacity signal. Unsupported drivers stay out of automatic routing.

## Starting the destination session

The destination opens a new native session for the task. It receives only the context it needs to
continue: the authorized request, a bounded account of the conversation, known completed work and
what remains. Keep the source harness’s private transcript files, credentials and unresolved
approval answers at the source. Native account rotation remains the first choice within a harness.

The rule in [#268](https://github.com/marmot-protocol/marmot-agents/issues/268) still applies:
preserve the existing prompting permissions. Require an authorized source request and permission for
both agents in the room. Include only content the destination is entitled to process. The
destination's own approval rules still apply
([D-010](../decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)). A handoff
requires explicit authority; a member’s claim to be an agent, a session item or an ordinary agent
message is insufficient
([D-175](../decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts),
[D-182](../decisions.md#d-182-nothing-in-a-chat-proves-that-a-member-is-an-agent-or-whose-it-is)).

## Ownership and recovery

One agent has the floor for a task. A handoff must be recorded durably, and the target must accept
it before starting its turn. After transfer, only the destination may dispatch that task. Newer
owner decisions take precedence over old acknowledgements or completions. An explicit Stop or manual
switch cancels any pending automatic transfer. If the outcome of an interrupted operation is
unknown, reconcile it before repeating it. Returning to the preferred agent when capacity becomes
available should be another owner-configurable choice, at a safe task boundary.

For the first implementation, a local coordinator could use a supported control boundary to arrange
handoffs among explicitly configured agent processes on the same machine, without changing their
native data or credentials. Cross-machine ownership would remain open. The longer-term Q-08 approach
is to represent the floor in authenticated chat state; that needs a protocol decision before
implementation. An unrestricted shared routing file or ordinary agent message cannot establish that
authority.

## Before implementation

The project owner needs to decide the authorized control boundary, how the owner configures the
permitted handoff context and destinations, and how the room's floor is represented. Existing
permissions and default behavior
([D-075](../decisions.md#d-075-in-a-group-the-agent-answers-when-mentioned-or-replied-to-in-a-direct-chat-always))
must remain intact.

Tests must cover disabled failover, a pinned room, two ordinary subscriptions exhausted, another
agent with capacity, all destinations exhausted, an unauthorized sender or target, a stale handoff
after manual switch, Stop, a target offline at transfer, a crash on either side of acceptance, and
two agents observing the room at different times. A synthetic end-to-end task should prove that the
destination receives the authorized request and takes over once. Check separately that completed
work stays completed and that generic transport and tool failures leave routing unchanged.
