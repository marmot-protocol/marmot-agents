# Using your agent

From White Noise on your phone, your desktop or the web, you can give your agent work, watch it work, answer what
it asks and stop it, while it runs on your own machine with your own harness and sign-in. This page says how,
once it is installed ([how to install one](../README.md#installing-an-agent)).

Another Marmot app works too: there the agent's replies arrive as plain chat messages, and you can write to it and
use its harness's slash commands. Its activity, approvals, questions, Stop and settings need an app that supports
agents, as White Noise does.

## Who may use it

Nobody but you can give it work until you say so.

- Only you, its owner, may give it work and approve what it does, until you change its settings.
- Each chat's session item says who there may prompt it and who may approve.
- In a group, you can change that from the chat: "Who may prompt" and "Who may approve" on the group's session
  item each take `default`, which follows the settings file, `owner` or `everyone`. Only you can change them,
  and `allow_chat_rights = false` in its settings hides them.
- On a first install it sends you a short welcome, once, in your two-person chat with it.
- Your two-person chat also holds its status, "Running" or "Stopped", refreshed every 15 minutes while it runs. A
  "Running" that has not been refreshed means the core or its machine went down.

## Talking to it

Write to it as you would to a person; it answers in the same chat.

- **In your two-person chat,** every message is for it.
- **In a group,** mention it, or reply to one of its messages. You alone can set a group to **Every message** in
  its session settings ("Answers in this group"): then each message from someone who may prompt there is for it
  too, and others' messages are passed over in silence.
- **While it works,** a message goes to the harness at once. Codex, Claude Code, Pi, Hermes, OpenCode and
  Antigravity (1.5.28 or newer) take it into the running work; OpenClaw holds it until the turn ends, unless it
  answers a question; another ACP harness ends the turn and starts again with it.
- **An emoji reaction** to one of its messages does not make it answer. It normally sees the reaction together with the
  next message it gets in that chat. One you take back before then it never sees. It also misses one when that message
  is lost, when Hermes takes the message into work that is still running, when Hermes or OpenClaw takes it as the answer
  to a question, and when OpenClaw takes it as a command behind the agent's name.
- **Approvals and questions** appear in the chat with their choices. Tap one to answer. An answer from someone
  without the right is refused, with the reason. A secret answer is taken only in a chat of you and the agent
  alone.
- **On OpenClaw you can also answer a question in words,** in the question's own field or as a message in the chat. So
  while a question waits, what you write to the agent next is the answer. If you want something else, tap **Stop**
  first. A command, or a message with a file, is no answer: it waits until the question is over, and the chat says so.
  **New session** and a new model or thinking level are refused until then.
- **To stop it,** tap **Stop** while it works. **New session**, in its session controls, starts over with an
  empty context. The session settings also hold what the harness offers, such as its model or mode. A message
  that starts with a slash goes to the harness as typed.
- **Session titles.** When a new Codex or Claude Code session gets its first message, the driver asks the
  harness's cheapest model, in a separate call that keeps nothing, for a short title from at most the first 800
  characters of that message. Codex skips this unless it runs on OpenAI's own provider. OpenCode names its own
  sessions.
- **`sudo` passwords** cannot be typed in the chat: a command that needs one fails. To let it run some commands
  as root, set up `sudo` rules on the machine for those commands.

## What each chat sees

You see everything it does; a group sees what it needs to follow the agent and answer it.

Your two-person chat with it sees everything: its reasoning, tools, plans and notices. A group sees only its
replies, its turns, its questions and its errors. To send a group everything too, list the group's id under
`full_activity` in its settings, or set `full_activity = "all"`. To find a group's id, stop the agent and run
`marmot-agent groups` on its settings file. Hermes may also send its tool steps as messages, which every chat it
is in sees.

You can also change it from the chat: the session item's "Activity sent" setting takes "Everything", "Words and
requests" or "Default", which follows the settings file. Only you can change it, in any chat, your two-person chat
included, which is how to send less on a metered connection.

"Everything" is also what the harness says about your account with its maker, such as what a turn cost. In a group that
is sent everything, everyone gets that.

Codex's subagents each get a thread of their own: the agent sends a subagent's work under that subagent's row
in the chat. Other harnesses' subagents appear in the main chat. A subagent's work is part of the full activity;
its approvals and questions reach every chat.

On Hermes and OpenClaw, the agent looks things up in its other chats only in your own two-person chat with it, and only
when you asked for it there. In every other chat it sees that chat alone, and cannot write on your other messengers.
There it cannot set a reminder or another scheduled job either, because a job is tied to no chat: ask for one in your own
chat. That job can post in your chat or on another messenger, but in no other Marmot chat.

This is not a wall. What the agent wrote into its memory it knows in every chat, and one that can run commands can read
what the gateway saves on its machine. If somebody was in your own chat and has left it, send `/new` before you go on:
the agent still has their words in the conversation, and a helper that they had started may still report back. The agent
could follow either with your rights. And if you have OpenClaw put Marmot chats into its main session with a binding,
they are one conversation: the agent knows in each what was said in the others.

## OpenClaw: you are its owner in your own chat

OpenClaw does some things only for its owner. In your own two-person chat with the agent it takes you for that, which is
how you can ask for a reminder there. More comes with it:

- In that chat the agent can also change OpenClaw's settings and plugins, use a terminal and the devices you paired
  with OpenClaw, and see and change every scheduled job it has. The commands that OpenClaw keeps for its owner work
  there too, such as `/restart`.
- In a group you are a member like everybody else, and so you are in your own chat once somebody has joined it. With the
  next message to the agent there, theirs or yours, it loses these rights, also in what it is still doing for you.
  Until then a job that you had made there can still look into your other chats, and they can read what it says. After
  that the job goes on, but looks into the others only once you have written there alone again.
- After a restart of OpenClaw or of the agent, too, such a job needs a message from you in that chat before it can look
  into the others.
- The agent has these rights only while it answers a message of yours, and in a scheduled job. A helper that it sends
  has none of them. Nor has the agent when it goes on by itself, such as when a helper reports back. If it then says
  that it cannot look into another chat or set a reminder, ask it again.
- While your chat has an active goal (`/goal`), whoever set it, the agent has none of these rights when it answers you
  either. Pause the goal first, with `/goal pause`. `/goal resume` goes on with it later.
- The agent has one memory and one set of files for all its chats. So what people in a group had it write there, it can
  read again in your own chat, where it has these rights. Let only those people prompt it whom you trust with that.
- To do without all this, take `marmot:owner-in-own-chat` out of `commands.ownerAllowFrom` in OpenClaw's settings. An
  update leaves it out.
- If you pair another messenger with OpenClaw later, OpenClaw does not make you its owner there by itself any more. Add
  the id that it shows for you there, and keep who is on the list already:
  `openclaw config set commands.ownerAllowFrom '["marmot:owner-in-own-chat", "telegram:123456789"]' --strict-json`.
- If another of OpenClaw's settings names you on Marmot by an id such as `u-1`, for example
  `tools.elevated.allowFrom`, add `owner-in-own-chat` to it. That is your id in your own chat now.
- When OpenClaw refuses somebody one of these commands in a Marmot chat, it names a command that would put them on this
  list. Do not run it: they would be OpenClaw's owner in every Marmot chat they share with the agent.
- Each night OpenClaw looks through its chats for what to keep in the agent's memory, which it can search from every
  chat. The installer has it leave your Marmot chats out. To let it take in what you write in your own chat, take
  `marmot` out of `plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels`.

## Files and folders

Send it files, and get files back, encrypted. It never sends a file from its own account folder, which holds its
keys, unless you allow it.

- **It sends files** as encrypted attachments, only from the folders its settings allow (`files_from`), by
  default the chat's folder. It never sends one from its own account folder, which holds its keys, unless you
  allow it (`send_files_from_agent_home = true`).
- **Files you send it** reach the harness once your message is taken as a prompt: none for Pi, any file for the
  others. An admitted non-slash reply to an active message carrying files passes on those quoted files too. A
  message carries up to 16, of at most 64 MiB together; one the harness cannot take is named in the prompt, so
  it can tell you. They are kept outside its account folder, and removed when the chat starts a new session or
  the core stops.
- **Each chat has a folder.** Codex, Claude Code, OpenCode, Cursor, Antigravity, Goose and Pi work in the folder
  given at install. Someone who may approve can move a chat to another folder from its session settings; that
  starts a new session there. The `folders` setting lists where chats may go: `~` allows any folder in your
  home, `/` anywhere. Cursor opens only folders that it trusts, which are the one given at install and those in
  it: open any other in Cursor once before you move a chat there. An agent whose `command` has no `"--trust"`
  before `"acp"` is an older one, and trusts none until you add it. Hermes and OpenClaw keep their own workspace.

## Its settings

They are in `~/.local/share/marmot-agent/agents/<name>/settings.toml`, or under `$XDG_DATA_HOME` when that is
set. Restart its service after an edit.

- `prompt` and `approve`: who besides you may prompt it or approve, as `{ people = ["<hex>"] }` or `"everyone"`.
- `allow_chat_rights = false`: hides "Who may prompt" and "Who may approve" from groups, and ignores what was
  set there while it is off.
- `invite`: who besides you may add it to a group.
- `answers = "every_message"`: every group left at **Default** answers every message from those who may prompt;
  `"mentions"`, the default, keeps mentions and replies.
- `label = "laptop"`: a name for this install, shown in each chat's session item; `show_owner = true` names you
  there, by key.
- `full_activity`, `files_from`, `folders`: as above.
- `update_check = true`: about once a day, ask GitHub whether a newer stable release of the core or its connector
  is out, and say so in the agent's status in your two-person chat. Off by default, since each request tells
  GitHub that this machine runs an agent; you can also turn it on from "Check for updates" on that chat's session
  item. It installs nothing.

What each setting means is written in `crates/marmot-agent/src/config.rs`.

## Updating and removing it

- **Update** by running its install script again. From a checkout, it downloads the newest release on its
  channel; from an unpacked release, it installs the core beside it. It keeps the settings and identity, and puts
  the old version back if the new one fails to start. Releases are checksum-checked but not signed yet, so the
  check catches a broken download, not a replaced one.
- **Remove** the service with `~/.local/share/marmot-agent/lib/install/<harness>.sh --uninstall --name <name>`.
  The agent's folder, with its settings and identity, is kept.
