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
  Antigravity (1.5.28 or newer) take it into the running work; OpenClaw holds it until the turn ends; another
  ACP harness ends the turn and starts again with it.
- **Approvals and questions** appear in the chat with their choices. Tap one to answer. An answer from someone
  without the right is refused, with the reason. A secret answer is taken only in a chat of you and the agent
  alone.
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

Codex's subagents each get a thread of their own: the agent sends a subagent's work under that subagent's row
in the chat. Other harnesses' subagents appear in the main chat. A subagent's work is part of the full activity;
its approvals and questions reach every chat.

On Hermes and OpenClaw, the agent looks things up in its other chats only in your own two-person chat with it. In
every other chat it sees that chat alone, and cannot write on your other messengers. There it cannot set a reminder or
another scheduled job either, because a job is tied to no chat: ask a Hermes agent for one in your own chat. That job
can post in your chat or on another messenger, but in no other Marmot chat. OpenClaw takes none from Marmot. This is
not a wall: what the agent wrote into its memory it knows in every chat, and one that can run commands can read what
the gateway saves on its machine.

## Files and folders

Send it files, and get files back, encrypted. It never sends a file from its own account folder, which holds its
keys, unless you allow it.

- **It sends files** as encrypted attachments, only from the folders its settings allow (`files_from`), by
  default the chat's folder. It never sends one from its own account folder, which holds its keys, unless you
  allow it (`send_files_from_agent_home = true`).
- **Files you send it** reach the harness once your message is taken as a prompt: images for Codex, none for Pi,
  any file for the others. A message carries up to 16, of at most 64 MiB together; one the harness cannot take
  is named in the prompt, so it can tell you. They are kept outside its account folder, and removed when the
  chat starts a new session or the core stops.
- **Each chat has a folder.** Codex, Claude Code, OpenCode, Cursor, Antigravity, Goose and Pi work in the folder
  given at install. Someone who may approve can move a chat to another folder from its session settings; that
  starts a new session there. The `folders` setting lists where chats may go: `~` allows any folder in your
  home, `/` anywhere. Hermes and OpenClaw keep their own workspace.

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
