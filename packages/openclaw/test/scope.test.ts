// What the agent may reach from a Marmot chat with OpenClaw's own tools (src/scope.ts), for calls as OpenClaw
// 2026.11.5 makes them: the tool, its parameters, and the session the call comes from. Every value is made up.

import assert from "node:assert/strict";
import { test } from "node:test";
import { type Chats, OWNER, scoped } from "../src/scope.ts";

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
  "agent:main:subagent:of-owners-job": { spawnedBy: "agent:main:cron:j-owners:run:r-1" },
  "agent:main:subagent:round": { spawnedBy: "agent:main:subagent:about" },
  "agent:main:subagent:about": { spawnedBy: "agent:main:subagent:round" },
  // A webhook's run is named like a job's, and OpenClaw marks its session. The other is of a job that has been deleted.
  "agent:main:cron:webhook": { createdVia: "cron", hookExternalContentSource: "webhook" },
  "agent:main:cron:gone": { createdVia: "cron" },
};

/** The session each scheduled job was made in, which OpenClaw's scheduler says. Its operator makes one in none. */
const JOBS: Record<string, string> = {
  "j-1": "",
  "j-owners": OWNERS,
  "j-telegram": "agent:main:telegram:direct:7",
  // The connector of before the move knew a chat by its group's id.
  "j-old": "agent:main:marmot:group:0b7f",
};

/** The run that answers a message of the owner's in their own chat, and any other. */
const [ANSWER, ANOTHER] = ["run-1", "run-2"];

/** What the plugin has noted of the owner's own chat: the one run, and whether it answers the owner alone, without a goal. */
const noted = (alone: Promise<boolean>): Chats["owners"] => (chat) => (chat === "c-1" ? new Map([[ANSWER, alone]]) : null);

const chats: Chats = {
  owners: noted(Promise.resolve(true)),
  entry: async ({ agentId, sessionKey }) => {
    assert.ok(sessionKey.startsWith(`agent:${agentId}:`), "an entry is asked for in its own agent's store");
    const job = sessionKey.split(":cron:")[1];
    assert.ok(job === undefined || !(job in JOBS), "a job's entry does not say where it was made");
    return ENTRIES[sessionKey];
  },
  maker: async (job) => JOBS[job],
};

/** Once somebody else has written in the owner's chat. */
const JOINED: Chats = { ...chats, owners: () => null };

/** When the owner's chat had an active goal as the answer started. */
const PURSUING: Chats = { ...chats, owners: noted(Promise.resolve(false)) };

/** What works in the owner's own chat alone: what all chats share, and the rest of what OpenClaw keeps to its owner. */
const OWNERS_ALONE = [
  "sessions_list", "conversations_list", "sessions_create", "automations", "intent", "transcripts", "openclaw", "sessions",
  "computer", "gateway", "mobile_ui", "nodes", "plugins", "portal", "screen", "terminal",
];

/** What the plugin tells OpenClaw of a call, if anything. */
function said(
  sessionKey: string,
  toolName: string,
  params: Json = {},
  channel = "marmot",
  now = chats,
  run: Json = { runId: sessionKey === OWNERS ? ANSWER : ANOTHER },
): Promise<Json | undefined> {
  // OpenClaw also takes for its owner's what the owner did not ask for, such as a goal's next turn, or a turn of somebody
  // whom the person lists as an owner. So here it says so of every call.
  const requester = { channel, senderId: OWNER, senderIsOwner: true };
  return scoped({ toolName, params }, { sessionKey, ...run, requester }, now);
}

/** What becomes of a call: it runs as it is, runs with other parameters, or is refused. */
async function call(...args: Parameters<typeof said>): Promise<Json | "as it is" | "refused"> {
  const to = await said(...args);
  if (to === undefined) return "as it is";
  if (to["block"] !== true) return to["params"] as Json;
  assert.ok(typeof to["blockReason"] === "string" && to["blockReason"] !== "", "a refusal says why");
  return "refused";
}

test("while the agent answers the owner in their own chat, it lists, searches and reads every chat, and uses what OpenClaw keeps to its owner", async () => {
  for (const tool of [...OWNERS_ALONE, "sessions_search", "memory_search"]) {
    if (tool !== "intent") assert.equal(await call(OWNERS, tool), "as it is", tool);
  }
  for (const tool of ["sessions_history", "session_status"]) assert.equal(await call(OWNERS, tool, { sessionKey: OTHER }), "as it is", tool);
  for (const action of ["read", "send"]) assert.equal(await call(OWNERS, "message", { action, channel: "telegram" }), "as it is", action);
  assert.equal(await call(OWNERS, "sessions_spawn", { task: "Look", visible: true }), "as it is");
});

test("whatever else runs in the owner's own chat reaches that chat alone, and so does the answer while there is a goal, or once somebody else has written", async () => {
  for (const [from, run, now] of [
    // A turn of somebody who has left, one that brings a helper's result, a goal's next one, one from the command line.
    [OWNERS, { runId: ANOTHER }, chats],
    [OWNERS, {}, chats],
    ["agent:main:subagent:of-owners", { runId: ANOTHER }, chats],
    ["agent:main:subagent:of-owners-job", { runId: ANOTHER }, chats],
    [OWNERS, { runId: ANSWER }, PURSUING],
    [OWNERS, { runId: ANSWER }, JOINED],
  ] as [string, Json, Chats][]) {
    const does = (tool: string, params: Json = {}) => call(from, tool, params, "marmot", now, run);
    const what = `from ${from} in ${JSON.stringify(run)}`;
    for (const tool of OWNERS_ALONE) assert.equal(await does(tool), "refused", `${tool} ${what}`);
    assert.equal(await does("sessions_history", { sessionKey: OTHER }), "refused", what);
    assert.equal(await does("message", { action: "send", channel: "telegram" }), "refused", what);
    assert.equal(await does("sessions_history", { sessionKey: OWNERS }), "as it is", what);
  }
});

test("what somebody else writes during a look-up counts for the call that waits for it", async () => {
  const job = { payload: { kind: "agentTurn", message: "Look" }, sessionKey: "agent:main:subagent:of-owners" };
  for (const [from, tool, params] of [
    // The session that the new job names, and the chat that this job was made in.
    [OWNERS, "automations", { action: "add", job }],
    ["agent:main:cron:j-owners:run:r-1", "sessions_list", {}],
  ] as [string, string, Json][]) {
    let now = chats;
    const wrote = <T>(found: T): T => ((now = JOINED), found);
    const slow: Chats = {
      owners: (chat) => now.owners(chat),
      entry: async (session) => wrote(await chats.entry(session)),
      maker: async (made) => wrote(await chats.maker(made)),
    };
    assert.equal(await call(from, tool, params), "as it is", tool);
    assert.equal(await call(from, tool, params, "marmot", slow), "refused", tool);
  }
});

test("a call waits until the chat's goal has been read, and what somebody else writes meanwhile counts", async () => {
  const [goal, answer] = [/\/goal pause/, /only in the turn that answers/];
  for (const [alone, joined, why] of [[true, false, /^nothing$/], [false, false, goal], [true, true, answer], [false, true, answer]] as const) {
    let read = (_: boolean): void => undefined;
    let now: Chats = { ...chats, owners: noted(new Promise((is) => (read = is))) };
    const asked = said(OWNERS, "sessions_list", {}, "marmot", { ...chats, owners: (chat) => now.owners(chat) });
    await new Promise(setImmediate);
    if (joined) now = JOINED;
    read(alone);
    assert.match(String((await asked)?.["blockReason"] ?? "nothing"), why);
  }
});

test("a refusal says what is in the way, and what helps", async () => {
  const [goal, answer, job, write] = [/\/goal pause.*\/goal clear/, /only in the turn that answers a message of the owner's/, /^A job made in a Marmot chat/, /can write only in that chat/];
  const elsewhere = { action: "add", job: { sessionTarget: "isolated", delivery: { to: "c-2" } } };
  for (const [why, now, run, tool, params] of [
    [goal, PURSUING, ANSWER, "gateway", {}],
    [goal, PURSUING, ANSWER, "sessions_history", { sessionKey: OTHER }],
    // The goal does not matter to what is no answer, nor once somebody else has written.
    [answer, PURSUING, ANOTHER, "gateway", {}],
    [answer, JOINED, ANSWER, "gateway", {}],
    [answer, chats, ANOTHER, "sessions_history", { sessionKey: OTHER }],
    [job, chats, ANSWER, "automations", elsewhere],
    [write, PURSUING, ANSWER, "sessions_send", { sessionKey: OTHER }],
  ] as [RegExp, Chats, string, string, Json][]) {
    const reason = String((await said(OWNERS, tool, params, "marmot", now, { runId: run }))?.["blockReason"]);
    for (const one of [goal, answer, job, write]) assert.equal(one.test(reason), one === why, `${tool} in ${run}: ${reason}`);
  }
});

test("from any other Marmot chat, and from every helper started there, the agent reaches that chat alone", async () => {
  const helpers = ["agent:main:subagent:of-other", "agent:main:dashboard:of-other", "agent:codex:acp:of-other", "agent:main:subagent:deeper"];
  // Of a visible helper OpenClaw says that it is its own web chat's.
  for (const from of [OTHER, ...helpers]) for (const channel of ["marmot", "webchat"]) {
    for (const tool of OWNERS_ALONE) assert.equal(await call(from, tool, {}, channel), "refused", `${tool} from ${from}`);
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
    for (const tool of [...OWNERS_ALONE, "sessions_search"]) assert.equal(await call(from, tool), "refused", `${tool} from ${from}`);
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
  // The core promises nothing of an id but that it is the chat's alone (D-036). Two that begin alike are two chats.
  for (const [from, another] of [[OTHER, `${OTHER}a-7`], [`${OTHER}a-7`, `${OTHER}a-8`]] as const) {
    assert.equal(await call(from, "sessions_history", { sessionKey: another }), "refused", `${another} from ${from}`);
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
    for (const tool of ["conversations_send", "conversations_turn"]) assert.equal(await call(from, tool), "refused", tool);
  }
});

test("a job that is made in the owner's own chat works for that chat alone, however the call puts it", async () => {
  const remind = { schedule: { kind: "at", at: "2027-01-01T09:00:00Z" }, payload: { kind: "agentTurn", message: "Say what is new in marmot:c-2" } };
  const kept: Json[] = [
    { action: "add", job: remind },
    { action: "add", job: { ...remind, sessionTarget: "Isolated", delivery: { channel: "marmot", to: "marmot:c-1" }, failureAlert: { to: "c-1" } } },
    { action: "add", job: { ...remind, sessionTarget: "current", sessionKey: OWNERS, delivery: { channel: "telegram", to: "7" } } },
    { action: "add", job: { ...remind, sessionTarget: `session:${OWNERS}` } },
    { action: "add", job: { ...remind, delivery: { channel: "matrix", to: "!room:c-1.example" } } },
    { action: "add", job: JSON.stringify(remind) },
    { action: "add", at: "2027-01-01T09:00:00Z", message: "systemEvent", sessionKey: "" },
    { action: "update", jobId: "j-1", job: { payload: { message: "Later" }, sessionKey: null } },
    { action: "wake", text: "Look at c-2" },
    { action: "wake", text: "Look", sessionKey: OWNERS },
    { action: "remove", jobId: "j-1" },
  ];
  for (const params of kept) assert.equal(await call(OWNERS, "automations", params), "as it is", JSON.stringify(params));

  const further: Json[] = [
    { delivery: { channel: "marmot", to: "c-2" } },
    { delivery: { to: "marmot:c-2" } },
    { delivery: { to: "c-1a-7" } },
    { delivery: { to: "7", failureDestination: { to: " group:C-2 " } } },
    { failureAlert: { to: "channel:c-2" } },
    { owner: { sessionKey: OTHER } },
    { sessionKey: OTHER },
    { sessionTarget: `session:${OTHER}` },
    { sessionTarget: `Session:${SHARED}` },
    // The agent's main session, and one that is only called so.
    { sessionTarget: "main" },
    { sessionTarget: "session:current" },
    { payload: { kind: "systemEvent", text: "Call" } },
    { payload: { kind: "systemevent" } },
  ];
  for (const fields of further) {
    const job = { ...remind, ...fields };
    for (const params of [{ job }, { job: JSON.stringify(job) }, { data: job }, job]) for (const action of ["add", "update"]) {
      assert.equal(await call(OWNERS, "automations", { action, ...params }), "refused", JSON.stringify(params));
    }
  }
  for (const flat of [{ "delivery.to": "c-2" }, { "job.delivery.to": "c-2" }, { text: "Call" }, { " text ": "Call" }]) {
    assert.equal(await call(OWNERS, "automations", { action: "add", at: "2027-01-01T09:00:00Z", ...flat }), "refused", JSON.stringify(flat));
  }
  assert.equal(await call(OWNERS, "automations", { action: "wake", text: "Look", sessionKey: OTHER }), "refused");

  // An intent waits for words in this chat alone: the owner may have another of their own, and has the same id there.
  for (const scope of [{}, { scope: "channel" }, { scope: "anywhere" }]) for (const whose of [{}, { senderScope: "anyone" }]) {
    assert.deepEqual(await call(OWNERS, "intent", { action: "create", ...scope, ...whose }), { action: "create", ...whose, scope: "conversation" });
  }
});

test("a job looks into every chat until somebody else writes, and always writes in its own and looks after itself", async () => {
  const run = "agent:main:cron:j-owners:run:r-1";
  // A run is given the last words of the chat it was made in, but not the chat's goal.
  for (const [now, further] of [[chats, "as it is"], [PURSUING, "as it is"], [JOINED, "refused"]] as [Chats, string][]) {
    for (const from of [run, "agent:main:cron:j-owners", "agent:main:cron:j-owners:trigger"]) {
      // Of a script OpenClaw names no messenger.
      for (const channel of ["marmot", ""]) {
        assert.equal(await call(from, "sessions_list", {}, channel, now), further, from);
        assert.equal(await call(from, "sessions_history", { sessionKey: OTHER }, channel, now), further, from);
        assert.equal(await call(from, "message", { action: "send", channel: "telegram" }, channel, now), further, from);
        assert.equal(await call(from, "message", { action: "send", message: "Done" }, channel, now), "as it is", from);
        for (const key of [OWNERS, run]) assert.equal(await call(from, "sessions_send", { sessionKey: key, message: "Hello" }, channel, now), "as it is", from);
        assert.equal(await call(from, "sessions_send", { sessionKey: OTHER, message: "Hello" }, channel, now), "refused", from);
        assert.equal(await call(from, "conversations_send", {}, channel, now), "refused", from);
        assert.equal(await call(from, "automations", { action: "remove", jobId: "j-owners" }, channel, now), "as it is", from);
        assert.equal(await call(from, "automations", { action: "add", job: { delivery: { to: "c-2" } } }, channel, now), "refused", from);
      }
    }
  }
  // Somebody who has joined the chat could else have a job's session look into the others.
  assert.equal(await call(OWNERS, "sessions_send", { sessionKey: run, message: "Hello" }), "refused");
  for (const job of ["gone", "gone-with-its-session"]) {
    await assert.rejects(call(`agent:main:cron:${job}:run:r-1`, "sessions_list"), /does not know this job/, "OpenClaw stops a call whose hook fails");
  }
});

test("a call that does not come from a Marmot chat is left as it is", async () => {
  const elsewhere: [string, string][] = [
    ["agent:main:main", "webchat"],
    ["agent:main:telegram:direct:7", "telegram"],
    // A hook, or a job that was made in no Marmot chat, is its operator's, wherever it answers, and so is what it starts.
    ["agent:main:cron:j-1:run:r-1", "marmot"],
    ["agent:main:cron:j-telegram:run:r-1", "marmot"],
    ["agent:main:cron:j-old:run:r-1", "marmot"],
    ["agent:main:hook:mail", "marmot"],
    ["agent:main:cron:webhook:run:r-1", "marmot"],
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
      ["automations", { action: "add", job: { delivery: { to: "c-2" } } }],
    ] as [string, Json][]) {
      assert.equal(await call(from, tool, params, channel), "as it is", `${tool} from ${from}`);
    }
  }
  assert.equal(await scoped({ toolName: "sessions_list", params: {} }, {}, chats), undefined, "nothing says where it comes from");
});
