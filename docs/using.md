# Using your agent

From White Noise on your phone you can give your agent work, watch it work, answer what it asks and stop it,
while it runs on your own machine with your own harness and sign-in. This page says how, once it is installed
([how to install one](../README.md#installing-an-agent)). It describes what is built; the decisions it links to
say why.

It describes `master` and the newest release candidate. The stable release,
[v0.1.0](https://github.com/marmot-protocol/marmot-agents/releases/tag/v0.1.0), does not have "Answers in this
group", "Activity sent", "Check for updates", automatic session titles, or Claude Code and Antigravity taking a
message sent during a turn into the running work. To have them now, install with `--channel staging`.

## Who may use it

Nobody but you can give it work until you say so.

- Only you, its owner, may give it work and approve what it does, until you change its settings
  ([D-010](decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)).
- Each chat's session item says who there may prompt it and who may approve
  ([D-176](decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve)).
- In a group, you can change that from your phone: "Who may prompt" and "Who may approve" on the group's session
  item each take `default`, which follows the settings file, `owner` or `everyone`. Only you can change them,
  and `allow_chat_rights = false` in its settings hides them
  ([D-200](decisions.md#d-200-the-owner-can-override-who-may-prompt-and-approve-per-chat-with-default-owner-or-everyone)).
- On a first install it sends you a short welcome, once, in your two-person chat with it
  ([D-192](decisions.md#d-192-the-agent-welcomes-its-owner-once-in-their-two-person-chat)).
- Your two-person chat also holds its status, "Running" or "Stopped", refreshed every 15 minutes while it runs. A
  "Running" that has not been refreshed means the core or its machine went down
  ([D-199](decisions.md#d-199-the-core-reports-its-liveness-in-one-status-notice-in-the-owners-two-person-chat)).

## Talking to it

Write to it as you would to a person; it answers in the same chat.

- **In your two-person chat,** every message is for it.
- **In a group,** mention it, or reply to one of its messages
  ([D-075](decisions.md#d-075-in-a-group-the-agent-answers-when-mentioned-or-replied-to-in-a-direct-chat-always)).
  You alone can set a group to **Every message** in its session settings ("Answers in this group"): then each
  message from someone who may prompt there is for it too, and others' messages are passed over in silence
  ([D-204](decisions.md#d-204-the-owner-can-set-a-group-to-answer-every-message-from-those-who-may-prompt)).
- **While it works,** a message goes to the harness at once
  ([D-040](decisions.md#d-040-a-message-sent-during-a-turn-goes-straight-to-the-harness)). Codex, Claude Code,
  Pi, Hermes, OpenCode and Antigravity (1.5.28 or newer) take it into the running work
  ([D-212](decisions.md#d-212-claude-code-folds-a-message-sent-during-a-turn-into-it),
  [D-213](decisions.md#d-213-the-acp-driver-sends-antigravity-a-message-during-a-turn-as-a-second-prompt-and-does-not-cancel));
  OpenClaw holds it until the turn ends; another ACP harness ends the turn and starts again with it.
- **Approvals and questions** appear in the chat with their choices. Tap one to answer. An answer from someone
  without the right is refused, with the reason. A secret answer is taken only in a chat of you and the agent
  alone ([D-041](decisions.md#d-041-a-secret-answer-is-accepted-only-in-a-two-person-chat)).
- **To stop it,** tap **Stop** while it works. **New session**, in its session controls, starts over with an
  empty context. The session settings also hold what the harness offers, such as its model or mode. A message
  that starts with a slash goes to the harness as typed
  ([D-031](decisions.md#d-031-a-slash-command-is-a-message-for-the-harness)).
- **Session titles.** When a new Codex or Claude Code session gets its first message, the driver asks the
  harness's cheapest model, in a separate call that keeps nothing, for a short title from at most the first 800
  characters of that message. Codex skips this unless it runs on OpenAI's own provider. OpenCode names its own
  sessions
  ([D-215](decisions.md#d-215-codex-and-claude-code-name-new-sessions-with-a-separate-ephemeral-call-to-a-cheap-model)).
- **`sudo` passwords** cannot be typed in the chat: a command that needs one fails. To let it run some commands
  as root, set up `sudo` rules on the machine for those commands
  ([D-209](decisions.md#d-209-the-core-offers-no-way-to-type-a-password-for-a-harnesss-sudo-in-the-chat)).

## What each chat sees

You see everything it does; a group sees what it needs to follow the agent and answer it.

Your two-person chat with it sees everything: its reasoning, tools, plans and notices. A group sees only its
replies, its turns, its questions and its errors. To send a group everything too, list the group's id under
`full_activity` in its settings, or set `full_activity = "all"`
([D-136](decisions.md#d-136-for-the-pilot-the-agents-full-activity-goes-only-to-the-owners-two-person-chat-unless-the-owner-lists-the-group)).
To find a group's id, stop the agent and run `marmot-agent groups` on its settings file. Hermes may also send its
tool steps as messages, which every chat it is in sees.

You can also change it from the chat: the session item's "Activity sent" setting takes "Everything", "Words and
requests" or "Default", which follows the settings file. Only you can change it, in any chat, your two-person chat
included, which is how to send less on a metered connection
([D-206](decisions.md#d-206-the-owner-sets-each-chat-to-the-agents-full-activity-or-the-reduced-set-from-its-session-item)).

Codex's subagents each get a thread of their own: the agent sends a subagent's work under that subagent's row
in the chat. Other harnesses' subagents appear in the main chat. A subagent's work is part of the full activity;
its approvals and questions reach every chat
([D-142](decisions.md#d-142-how-subagent-threads-are-built)).

## Files and folders

Send it files, and get files back, encrypted. It never sends a file from its own account folder, which holds its
keys, unless you allow it.

- **It sends files** as encrypted attachments, only from the folders its settings allow (`files_from`), by
  default the chat's folder
  ([D-090](decisions.md#d-090-an-agent-sends-a-file-as-an-encrypted-attachment-from-an-allowed-folder)).
  It never sends one from its own account folder, which holds its keys, unless you allow it
  (`send_files_from_agent_home = true`)
  ([D-099](decisions.md#d-099-files-from-the-agents-own-home-are-refused-by-default-and-the-owner-may-allow-them)).
- **Files you send it** reach the harness once your message is taken as a prompt: images for Codex, none for Pi,
  any file for the others. A message carries up to 16, of at most 64 MiB together; one the harness cannot take
  is named in the prompt, so it can tell you. They are kept outside its account folder, and removed when the
  chat starts a new session or the core stops
  ([D-197](decisions.md#d-197-inbound-attachments-are-downloaded-and-staged-outside-the-account-home-only-after-a-prompt-is-admitted)).
- **Each chat has a folder.** Codex, Claude Code, OpenCode, Cursor, Antigravity, Goose and Pi work in the folder
  given at install. Someone who may approve can move a chat to another folder from its session settings; that
  starts a new session there. The `folders` setting lists where chats may go: `~` allows any folder in your
  home, `/` anywhere. Hermes and OpenClaw keep their own workspace
  ([D-101](decisions.md#d-101-a-chat-can-move-a-coding-harness-to-another-folder),
  [D-104](decisions.md#d-104-how-a-chats-folder-works-as-built)).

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
  there, by key
  ([D-175](decisions.md#d-175-an-agent-sends-its-session-item-when-it-joins-a-chat-and-an-agents-messages-are-not-prompts)).
- `full_activity`, `files_from`, `folders`: as above.
- `update_check = true`: about once a day, ask GitHub whether a newer stable release of the core or its connector
  is out, and say so in the agent's status in your two-person chat. Off by default, since each request tells
  GitHub that this machine runs an agent; you can also turn it on from "Check for updates" on that chat's session
  item. It installs nothing
  ([D-210](decisions.md#d-210-the-owner-can-turn-on-a-daily-check-for-newer-releases-shown-in-the-status-notice)).

What each setting means is written in `crates/marmot-agent/src/config.rs`.

## Updating and removing it

- **Update** by running its install script again. From a checkout, it downloads the newest release on its
  channel; from an unpacked release, it installs the core beside it. It keeps the settings and identity, and puts
  the old version back if the new one fails to start
  ([D-134](decisions.md#d-134-an-upgrade-of-the-core-and-its-support-files-is-put-back-on-failure-and-finished-by-a-re-run-after-a-kill)).
- **Remove** the service with `~/.local/share/marmot-agent/lib/install/<harness>.sh --uninstall --name <name>`.
  The agent's folder, with its settings and identity, is kept.
