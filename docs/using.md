# Using your agent

How to work with an agent from White Noise once it is installed ([how to install one](../README.md#installing-an-agent)).
This page describes what is built; the decisions it links to say why.

## Who may use it

- Only you, its owner, may give it work and approve what it does, until you change its settings
  ([D-010](decisions.md#d-010-the-owner-sets-who-may-prompt-and-who-may-approve)).
- Each chat's session item says who there may prompt it and who may approve
  ([D-176](decisions.md#d-176-the-session-item-says-who-in-the-chat-may-prompt-and-who-may-approve)).
- On a first install it sends you a short welcome, once, in your two-person chat with it
  ([D-192](decisions.md#d-192-the-agent-welcomes-its-owner-once-in-their-two-person-chat)).

## Talking to it

- **In your two-person chat,** every message is for it.
- **In a group,** mention it, or reply to one of its messages
  ([D-075](decisions.md#d-075-in-a-group-the-agent-answers-when-mentioned-or-replied-to-in-a-direct-chat-always)).
  You alone can set a group to **Every message** in its session settings ("Answers in this group"): then each
  message from someone who may prompt there is for it too, and others' messages are passed over in silence
  ([D-204](decisions.md#d-204-the-owner-can-set-a-group-to-answer-every-message-from-those-who-may-prompt)).
- **Approvals and questions** appear in the chat with their choices. Tap one to answer. An answer from someone
  without the right is refused, with the reason.
- **To stop it,** tap **Stop** while it works. **New session**, in its session controls, starts over with an
  empty context. A message that starts with a slash goes to the harness as typed
  ([D-031](decisions.md#d-031-a-slash-command-is-a-message-for-the-harness)).

## What each chat sees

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
For older clients that show every agent item as a plain chat row, set `send_agent_items = false` in the settings:
the core then sends only the agent's words and files.

## Files and folders

- **It sends files** as encrypted attachments, only from the folders its settings allow (`files_from`), by
  default the chat's folder
  ([D-090](decisions.md#d-090-an-agent-sends-a-file-as-an-encrypted-attachment-from-an-allowed-folder)).
  It never sends one from its own account folder, which holds its keys, unless you allow it
  (`send_files_from_agent_home = true`)
  ([D-099](decisions.md#d-099-files-from-the-agents-own-home-are-refused-by-default-and-the-owner-may-allow-them)).
- **Files you send it** do not reach the harness yet
  ([D-083](decisions.md#d-083-the-core-passes-no-files-to-a-harness-yet)).
- **Each chat has a folder.** Codex, Claude Code, OpenCode, Cursor, Antigravity, Goose and Pi work in the folder
  given at install. Someone who may approve can move a chat to another folder from its session settings; that
  starts a new session there. The `folders` setting lists where chats may go: `~` allows any folder in your
  home, `/` anywhere. Hermes and OpenClaw keep their own workspace
  ([D-101](decisions.md#d-101-a-chat-can-move-a-coding-harness-to-another-folder),
  [D-104](decisions.md#d-104-how-a-chats-folder-works-as-built)).

## Its settings

They are in `~/.local/share/marmot-agent/agents/<name>/settings.toml` (under `$XDG_DATA_HOME` instead of
`~/.local/share` when that is set). Restart its service after an edit.

- `prompt` and `approve`: who besides you may prompt it or approve, as `{ people = ["<hex>"] }` or `"everyone"`.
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

- **Update** by running its install script again, from a newer checkout. It keeps the settings and identity,
  and puts the old version back if the new one fails to start
  ([D-134](decisions.md#d-134-an-upgrade-of-the-core-and-its-support-files-is-put-back-on-failure-and-finished-by-a-re-run-after-a-kill)).
- **Remove** the service with `~/.local/share/marmot-agent/lib/install/<harness>.sh --uninstall --name <name>`.
  The agent's folder, with its settings and identity, is kept.
