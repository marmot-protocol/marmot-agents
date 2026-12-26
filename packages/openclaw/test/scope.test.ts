// What the agent may reach from a Marmot chat with OpenClaw's own tools (src/scope.ts), for calls as OpenClaw
// 2026.11.5 makes them: the tool, its parameters, and the session the call comes from. Every value is made up.

import assert from "node:assert/strict";
import { test } from "node:test";
import { type Chats, scoped } from "../src/scope.ts";

type Json = Record<string, unknown>;

/** The owner's own two-person chat, and any other: a group, say, or a chat with somebody else. */
const OWNERS = "agent:main:marmot:group:c-1";
const OTHER = "agent:main:marmot:group:c-2";
/** A session that several chats share. OpenClaw then says only that a call is Marmot's. */
const SHARED = "agent:main:main";

/** The entries OpenClaw stores, which alone say what started a session. */
const ENTRIES: Record<string, Json> = {
  "agent:main:subagent:of-owners": { spawnedBy: OWNERS, parentSessionKey: OWNERS },
  "agent:main:subagent:of-other": { spawnedBy: OTHER, parentSessionKey: OTHER },
  "agent:main:dashboard:of-other": { parentSessionKey: OTHER },
  "agent:codex:acp:of-other": { spawnedBy: OTHER, parentSessionKey: OTHER },
  "agent:main:subagent:deeper": { spawnedBy: "agent:main:dashboard:of-other" },
  "agent:main:subagent:of-shared": { spawnedBy: SHARED, parentSessionKey: SHARED },
  "agent:main:subagent:of-job": { spawnedBy: "agent:main:cron:j-1:run:r-1" },
  "agent:main:subagent:round": { spawnedBy: "agent:main:subagent:about" },
  "agent:main:subagent:about": { spawnedBy: "agent:main:subagent:round" },
};

const chats: Chats = {
  owners: (chat) => chat === "c-1",
  entry: async ({ agentId, sessionKey }) => {
    assert.ok(sessionKey.startsWith(`agent:${agentId}:`), "an entry is asked for in its own agent's store");
    return ENTRIES[sessionKey];
  },
};

/** What becomes of a call: it runs as it is, runs with other parameters, or is refused. */
async function call(sessionKey: string, toolName: string, params: Json = {}, channel = "marmot"): Promise<Json | "as it is" | "refused"> {
  const said = await scoped({ toolName, params }, { sessionKey, requester: { channel } }, chats);
  if (said === undefined) return "as it is";
  if (said["block"] !== true) return said["params"] as Json;
  assert.ok(typeof said["blockReason"] === "string" && said["blockReason"] !== "", "a refusal says why");
  return "refused";
}

test("from the owner's own chat the agent lists, searches and reads every chat", async () => {
  for (const from of [OWNERS, "agent:main:subagent:of-owners"]) {
    const tools = ["sessions_list", "conversations_list", "sessions_search", "memory_search", "sessions_create", "automations", "intent", "transcripts", "openclaw"];
    for (const tool of tools) assert.equal(await call(from, tool), "as it is", `${tool} from ${from}`);
    for (const tool of ["sessions_history", "session_status"]) assert.equal(await call(from, tool, { sessionKey: OTHER }), "as it is", tool);
    for (const action of ["read", "send"]) assert.equal(await call(from, "message", { action, channel: "telegram" }), "as it is", action);
    assert.equal(await call(from, "sessions_spawn", { task: "Look", visible: true }), "as it is");
  }
});

test("from any other Marmot chat, and from every helper started there, the agent reaches that chat alone", async () => {
  const helpers = ["agent:main:subagent:of-other", "agent:main:dashboard:of-other", "agent:codex:acp:of-other", "agent:main:subagent:deeper"];
  // Of a visible helper OpenClaw says that it is its own web chat's.
  for (const from of [OTHER, ...helpers]) for (const channel of ["marmot", "webchat"]) {
    for (const tool of ["sessions_list", "conversations_list", "sessions_create", "automations", "intent", "transcripts", "openclaw"]) {
      assert.equal(await call(from, tool, {}, channel), "refused", `${tool} from ${from}`);
    }
    for (const tool of ["sessions_search", "sessions_history", "session_status"]) {
      for (const key of [OWNERS, "agent:main:subagent:of-owners", "agent:main:telegram:direct:7", "main", "0b7f-a-session-id"]) {
        for (const named of [{ sessionKey: key }, { session_key: key }, { sessionKey: null, session_key: key }]) {
          assert.equal(await call(from, tool, { query: "plans", ...named }, channel), "refused", `${tool} of ${JSON.stringify(named)} from ${from}`);
        }
      }
      assert.equal(await call(from, tool, { query: "plans", sessionKey: "current" }, channel), "as it is");
    }
    // A search that names no chat would search them all. In the last, OpenClaw reads only the first of the two.
    for (const nothing of [{}, { sessionKey: " " }, { sessionKey: null, session_key: OTHER }]) {
      assert.deepEqual(await call(from, "sessions_search", { query: "plans", ...nothing }, channel), { query: "plans", ...nothing, sessionKey: "current" });
    }
    // A broadcast that names no messenger goes out on all of them.
    for (const far of [{ action: "read", channel: "telegram" }, { action: "send", channel: "telegram" }, { action: "broadcast" }]) {
      assert.equal(await call(from, "message", far, channel), "refused", far.action);
    }
    for (const to of [{}, { channel: "Marmot" }]) assert.equal(await call(from, "message", { action: "send", message: "Done", ...to }, channel), "as it is");
    assert.equal(await call(from, "sessions_spawn", { task: "Look", visible: true }, channel), "as it is", "its entry will name the chat");
  }
});

test("where several chats share a session, the agent looks into none, not into that one either", async () => {
  for (const from of [SHARED, "agent:main:subagent:of-shared"]) {
    for (const tool of ["sessions_list", "sessions_search", "conversations_list", "sessions_create", "automations", "intent", "transcripts", "openclaw"]) {
      assert.equal(await call(from, tool), "refused", `${tool} from ${from}`);
    }
    for (const tool of ["sessions_search", "sessions_history", "session_status"]) {
      for (const key of ["current", SHARED, OWNERS, OTHER]) assert.equal(await call(from, tool, { sessionKey: key }), "refused", `${tool} of ${key} from ${from}`);
    }
    assert.deepEqual(await call(from, "memory_search", { query: "plans" }), { query: "plans", corpus: "memory" });
    // OpenClaw calls a visible helper its own web chat's, and its entry would name the shared session.
    for (const visible of [true, "true"]) assert.equal(await call(from, "sessions_spawn", { task: "Look", visible }), "refused");
    for (const visible of [undefined, false]) assert.equal(await call(from, "sessions_spawn", { task: "Look", visible }), "as it is");
  }
});

test("a chat's own session and those of its helpers are its own", async () => {
  const other = [OTHER, "agent:main:subagent:of-other", "agent:main:dashboard:of-other", "agent:main:subagent:deeper"];
  for (const family of [[OWNERS, "agent:main:subagent:of-owners"], other]) {
    for (const from of family) {
      for (const key of family) {
        assert.equal(await call(from, "sessions_history", { sessionKey: key }), "as it is", `${key} from ${from}`);
        assert.equal(await call(from, "sessions_send", { sessionKey: key, message: "Go on" }), "as it is", `${key} from ${from}`);
      }
    }
  }
});

test("a memory search from any other Marmot chat leaves saved sessions out", async () => {
  for (const asked of [{}, { corpus: "all" }, { corpus: "sessions" }]) {
    assert.deepEqual(await call(OTHER, "memory_search", { query: "plans", ...asked }), { query: "plans", corpus: "memory" });
  }
  assert.equal(await call(OTHER, "memory_search", { query: "plans", corpus: "wiki" }), "as it is");
});

test("from no Marmot chat, the owner's own included, does the agent write in another or prompt its session", async () => {
  for (const [from, another] of [[OWNERS, OTHER], [OTHER, OWNERS]] as const) {
    assert.equal(await call(from, "sessions_send", { sessionKey: another, message: "Hello" }), "refused");
    assert.equal(await call(from, "sessions_send", { label: "Family", message: "Hello" }), "refused", "a label may name any session");
    assert.equal(await call(from, "sessions", { action: "reset", sessionKey: another }), "refused");
    assert.equal(await call(from, "sessions", { action: "patch", targets: [{ sessionKey: from }, { sessionKey: another }] }), "refused");
    assert.equal(await call(from, "sessions", { action: "patch", label: "Plans" }), "as it is", "its own session");
    for (const tool of ["conversations_send", "conversations_turn"]) assert.equal(await call(from, tool), "refused", tool);
  }
});

test("a call that does not come from a Marmot chat is left as it is", async () => {
  const elsewhere: [string, string][] = [
    ["agent:main:main", "webchat"],
    ["agent:main:telegram:direct:7", "telegram"],
    // A scheduled job or a hook is its operator's, wherever it answers, and so is what it starts.
    ["agent:main:cron:j-1:run:r-1", "marmot"],
    ["agent:main:hook:mail", "marmot"],
    ["agent:main:subagent:of-job", "marmot"],
    ["agent:main:subagent:round", "telegram"],
  ];
  for (const [from, channel] of elsewhere) {
    for (const [tool, params] of [
      ["sessions_list", {}],
      ["sessions_search", { query: "plans" }],
      ["memory_search", { query: "plans" }],
      ["sessions_history", { sessionKey: OWNERS }],
      ["sessions_send", { sessionKey: OTHER, message: "Hello" }],
    ] as [string, Json][]) {
      assert.equal(await call(from, tool, params, channel), "as it is", `${tool} from ${from}`);
    }
  }
  assert.equal(await scoped({ toolName: "sessions_list", params: {} }, {}, chats), undefined, "nothing says where it comes from");
});
