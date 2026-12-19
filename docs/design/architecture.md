# Architecture

Status: draft. The layers, the core program, the socket and the driver choices are decided
([D-002](../decisions.md#d-002-one-rust-core-program-with-mdk-as-a-library) to
[D-005](../decisions.md#d-005-which-driver-each-harness-gets)), and so are the driver trait and the capability
flags ([D-058](../decisions.md#d-058-the-driver-trait-and-the-capability-flags)), and that Hermes and OpenClaw
connect through channel plugins, with a narrower contract than a driver
([D-113](../decisions.md#d-113-hermes-and-openclaw-are-channel-plugins-with-a-narrower-contract-than-a-driver)).
The other details on this page are proposals.

Read [the three-minute overview](../README.md) first. This page goes one level deeper: what each part is
responsible for, and what happens during a turn.

## The parts

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/overview-dark.svg">
  <img alt="People in a Marmot group reach agent harnesses through one core program. Codex, Pi and ACP harnesses, Cursor among them, use drivers built into the core. Claude Code, Hermes and OpenClaw connect as separate programs over a local socket." src="../images/overview-light.svg">
</picture>

### The core program

One Rust program runs on the machine where the agents run. It has two jobs.

**The Marmot side.** It is the agent's member of the group. It uses MDK as a library to hold the account, keep
the encryption state, talk to relays and store messages. Nothing else in this project touches keys or
ciphertext.

**Conversation handling.** It decides what each incoming message means and what to do with it:

- **Permission.** Is this person allowed to prompt the agent, or to approve what it asked? If not, it tells them.
- **Sessions.** Which harness session does this chat belong to? Does one need to be started or resumed?
- **Turns.** Is the agent already working? The message is passed to the driver at once, and the harness does
  with it what it does natively: fold it into the turn, end the turn and start another, or hold it. The core
  keeps no queue of its own
  ([D-040](../decisions.md#d-040-a-message-sent-during-a-turn-goes-straight-to-the-harness)).
- **Routing.** When someone answers an approval or a question, it finds the request that is waiting and hands
  the answer to the right driver.

### Drivers

A driver connects one harness. It has two halves, which are the first two layers.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/layers-dark.svg">
  <img alt="Four layers sit between a harness and the group chat. The driver and the translation are written once per harness. Conversation handling and the Marmot side are written once." src="../images/layers-light.svg">
</picture>

**Speaking to the harness.** The driver starts the harness, keeps a two-way session open with it, and keeps
track of what is in progress: the running turn and any requests the harness is waiting on.

**Translating.** The driver turns each native event into a Marmot agent event, and turns each answer or control
from the chat into the harness's own call. Translation has no state of its own, so it can be tested by replaying
a recorded session through it.

A driver knows nothing about Marmot, groups or permissions. The core knows nothing about any harness's
interface.

### Channel plugins

Hermes and OpenClaw are messaging gateways: they have their own users, chats and sessions, and many channels
besides Marmot. For them the connector is a **channel plugin**, one more channel inside the gateway. It does a
driver's two jobs, speaking to the gateway and translating, under a narrower contract: the gateway keeps its
sessions, its media, its own allow-lists and its own setting for how much tool activity it sends, and the
plugin passes on what the gateway hands a channel. The core still decides who may prompt and who may approve,
and the gateway's own check is opened for what the plugin delivers. See
[channel plugins](drivers.md#channel-plugins).

### The socket

Drivers written in Rust are compiled into the core. Everything else connects over a local socket:

- the Claude Code driver, a TypeScript program built on Anthropic's official SDK;
- the Hermes and OpenClaw channel plugins, which run inside those gateways;
- later, connectors written by other people.

To the core, a program on the socket, driver or channel plugin, is a connector like any other. It sends the
same events and receives the same controls as a built-in driver. See [`socket-protocol.md`](socket-protocol.md).

## What happens during a turn

This example has one approval in it. The person is allowed to prompt and to approve.

```mermaid
sequenceDiagram
    autonumber
    participant P as Person (White Noise)
    participant C as Core
    participant D as Driver
    participant H as Harness

    P->>C: "Run the tests and fix what fails"
    C->>C: Allowed to prompt? Which session?
    C->>D: Start a turn with this prompt
    D->>H: Native call
    H-->>D: Reasoning, then "run cargo test"
    D-->>C: Items: reasoning, command run (started)
    C-->>P: Agent events appear in the chat
    H-->>D: Needs approval to edit a file
    D-->>C: Item: approval request
    C-->>P: Approval request, with choices
    P->>C: Taps "Allow"
    C->>C: Allowed to approve? Is this request still waiting?
    C->>D: Answer for that request
    D->>H: Native reply
    H-->>D: File changed, final message
    D-->>C: Items: file change, message, turn finished
    C-->>P: Agent events appear in the chat
```

Three things to notice:

1. **Every check about people happens in the core** (steps 2 and 12). Drivers never decide who is allowed.
2. **An answer goes to the request that is waiting, not to the model** (steps 11 to 14). It is never treated as
   a new prompt.
3. **The chat sees each step as it happens** (steps 7, 10 and 17), without word-by-word streaming.

## What each layer must never do

| Layer | Must never |
| --- | --- |
| Driver or channel plugin | Decide who may prompt or approve; touch keys, groups or relays |
| Translation | Keep state between events; drop the native payload |
| Conversation handling | Depend on which harness is behind a driver |
| Marmot side | Know anything about agents beyond the shared event kinds |

## Capabilities

Harnesses do not all support the same things. One folds a message sent during a turn into that turn; another
ends the turn. One takes images; another takes nothing.

Each driver declares what its harness does as a set of flags. The core reads four of them: which files a prompt
may carry
([D-197](../decisions.md#d-197-inbound-attachments-are-downloaded-and-staged-outside-the-account-home-only-after-a-prompt-is-admitted)),
which typed commands need the right to approve, whether the harness tells its subagents apart, and whether it can
stop one ([D-149](../decisions.md#d-149-stop-in-a-subagents-thread-stops-that-subagent-alone)). It copies three
onto each chat's session item for apps: whether the agent can stop, what a message sent during a turn does, and
which files it reads
([D-196](../decisions.md#d-196-the-session-item-carries-whether-the-agent-can-stop-what-a-message-during-a-turn-does-and-which-files-it-reads)).
Apps read them to show only the controls that work and to say what a message sent during a turn will do.
Nothing above a driver checks the harness's name. Decided as
[D-058](../decisions.md#d-058-the-driver-trait-and-the-capability-flags).

## Where the edges are

| Edge | Between | Form |
| --- | --- | --- |
| Marmot events | Core and the group | Unsigned Nostr-shaped events inside MLS messages; see [`event-model.md`](event-model.md) |
| Driver trait | Core and Rust drivers | A Rust trait; see [`drivers.md`](drivers.md) |
| Socket protocol | Core and other programs: the Claude Code driver and the channel plugins | A local socket; see [`socket-protocol.md`](socket-protocol.md) |
| Harness interface | Driver and harness | Whatever the harness provides; see [`../reference/harness-interfaces.md`](../reference/harness-interfaces.md) |
