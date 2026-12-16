// The transport, run against a fake core on a real Unix socket and a fake `query` in place of the
// SDK's: no network and no Claude Code. Every value here is made up.

import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { z } from "zod";
import { CAPABILITIES, Connector, run, type PermissionResult, type QueryLike, type UserMessage } from "../src/connector.ts";
import { TITLE_TOOL, titleTool, type SendFile, type SetTitle } from "../src/files.ts";
import { problems } from "./protocol.ts";

type Json = Record<string, unknown>;

const TOKEN = "ab".repeat(32);

async function until(ready: () => boolean, what: string): Promise<void> {
  const deadline = Date.now() + 5000;
  while (!ready()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 2));
  }
}

/** Claude Code as the SDK presents it, driven by the test. */
class FakeQuery implements QueryLike {
  readonly received: UserMessage[] = [];
  interrupts = 0;
  closed = false;
  /** The settings asked for through `setModel` and `setPermissionMode`. */
  readonly sets: string[] = [];
  /** When set, `setModel` and `setPermissionMode` wait for it. */
  hold: Promise<void> | undefined;
  private error: Error | undefined;
  private out: unknown[] = [];
  private wake: (() => void) | undefined;
  readonly options: Json;
  constructor(options: Json, prompt: AsyncIterable<UserMessage>) {
    this.options = options;
    void (async () => {
      for await (const m of prompt) this.received.push(m);
    })();
  }
  /** Claude Code yields a message. */
  say(m: unknown): void {
    this.out.push(m);
    this.wake?.();
  }
  /** Claude Code asks permission through `canUseTool`. */
  ask(toolName: string, input: Json, options: Json): Promise<PermissionResult> {
    const canUseTool = this.options["canUseTool"] as (t: string, i: Json, o: Json) => Promise<PermissionResult>;
    return canUseTool(toolName, input, { signal: new AbortController().signal, ...options });
  }
  /** The SDK fires the hook before its init message and offers the tool during the turn. */
  async submit(session: string, title?: string): Promise<Json> {
    const hooks = this.options["hooks"] as { UserPromptSubmit: { hooks: ((input: Json) => Promise<Json>)[] }[] };
    return hooks.UserPromptSubmit[0]!.hooks[0]!({ hook_event_name: "UserPromptSubmit", session_id: session, session_title: title });
  }
  setTitle(title: string): Promise<boolean> {
    return (this.options["mcpServers"] as Record<string, { setTitle: SetTitle }>)["marmot"]!.setTitle(title);
  }
  async beforeTitle(session: string, agent_id?: string): Promise<unknown> {
    const hooks = this.options["hooks"] as { PreToolUse: { matcher: string; hooks: ((input: Json) => Promise<Json>)[] }[] };
    const hook = hooks.PreToolUse.find((h) => new RegExp(h.matcher).test(TITLE_TOOL))!;
    const response = await hook.hooks[0]!({ hook_event_name: "PreToolUse", tool_name: TITLE_TOOL, session_id: session, agent_id });
    return (response["hookSpecificOutput"] as Json | undefined)?.["permissionDecision"];
  }
  /** Claude Code stops: the SDK's iterator throws. */
  fail(error: Error): void {
    this.error = error;
    this.wake?.();
  }
  async *[Symbol.asyncIterator](): AsyncIterator<unknown> {
    for (;;) {
      while (this.out.length > 0) yield this.out.shift();
      if (this.error !== undefined) throw this.error;
      if (this.closed) return;
      await new Promise<void>((r) => (this.wake = r));
    }
  }
  /** When set, `interrupt` answers only once it settles, as Claude Code can once the turn has stopped. */
  interruptHold: Promise<unknown> | undefined;
  interrupt(): Promise<unknown> {
    this.interrupts += 1;
    return this.interruptHold ?? Promise.resolve(undefined);
  }
  setPermissionMode(mode: string): Promise<void> {
    this.sets.push(`permission_mode=${mode}`);
    return this.hold ?? Promise.resolve();
  }
  setModel(model?: string): Promise<void> {
    this.sets.push(`model=${model}`);
    return this.hold ?? Promise.resolve();
  }
  close(): void {
    this.closed = true;
    this.wake?.();
  }
}

/**
 * The core's side of the socket: it takes the hello, sends requests and keeps the events. Every line
 * either way is checked against the core's own schema (`fixtures/socket`), and what is not as the core's
 * types say is kept in `invalid`, which every test ends by finding empty.
 */
class FakeCore {
  hello: Json | undefined;
  /** Whether the core holds its answer to the hello until the test calls `welcome`. */
  holdHello = false;
  readonly invalid: string[] = [];
  readonly events: Json[] = [];
  /** The size of every line the connector sent, in bytes, without its newline. */
  readonly lines: number[] = [];
  private socket: Socket | undefined;
  private readonly responses = new Map<number, (m: Json) => void>();
  private nextId = 100;
  /** The files the connector asked to send, and what the core answers each. */
  readonly files: Json[] = [];
  answerFile: (params: Json) => Json = () => ({ result: {} });
  readonly server: Server;
  constructor(server: Server) {
    this.server = server;
    server.on("connection", (socket) => {
      this.socket = socket;
      let pending: Buffer[] = [];
      socket.on("data", (data: Buffer) => {
        let chunk = data;
        let at;
        while ((at = chunk.indexOf(0x0a)) !== -1) {
          const line = Buffer.concat([...pending, chunk.subarray(0, at)]);
          pending = [];
          chunk = chunk.subarray(at + 1);
          this.lines.push(line.length);
          const m = JSON.parse(line.toString("utf8")) as Json;
          for (const p of problems("FromConnector", m)) this.invalid.push(`from the connector: ${p}`);
          this.read(m);
        }
        if (chunk.length > 0) pending.push(chunk);
      });
    });
  }
  /** Writes a line as the core, checked as the core's. */
  private write(m: Json): void {
    for (const p of problems("FromCore", m)) this.invalid.push(`from the core: ${p}`);
    this.socket!.write(JSON.stringify(m) + "\n");
  }
  private read(m: Json): void {
    if (m["method"] === "hello") {
      this.hello = m;
      if (!this.holdHello) this.welcome();
    } else if (m["method"] === "event") {
      this.events.push(m["params"] as Json);
    } else if (m["method"] === "send_file") {
      this.files.push(m["params"] as Json);
      const answer = this.answerFile(m["params"] as Json);
      this.write({ jsonrpc: "2.0", id: m["id"], ...answer });
    } else if (typeof m["id"] === "number") {
      this.responses.get(m["id"])?.(m);
    }
  }
  /** Takes the hello. */
  welcome(): void {
    this.write({ jsonrpc: "2.0", id: this.hello!["id"], result: { core: { version: "0" }, agent: { name: "a" } } });
  }
  request(method: string, params: Json): Promise<Json> {
    const id = (this.nextId += 1);
    return new Promise((resolve) => {
      this.responses.set(id, resolve);
      this.write({ jsonrpc: "2.0", id, method, params });
    });
  }
  event(where: (e: Json) => boolean): Json | undefined {
    return this.events.find(where);
  }
  close(): void {
    this.socket?.destroy();
    this.server.close();
  }
}

async function start(cwd = "/nowhere", holdHello = false, rename?: () => Promise<void>): Promise<{
  core: FakeCore;
  queries: FakeQuery[];
  running: Promise<void>;
  warnings: string[];
  titles: unknown[][];
  readied: () => number;
  done: () => Promise<void>;
}> {
  const home = mkdtempSync(join(tmpdir(), "marmot-agent-claude-test-"));
  mkdirSync(join(home, "socket"));
  writeFileSync(join(home, "connector.token"), `${TOKEN}\n`);
  const server = createServer();
  await new Promise<void>((r) => server.listen(join(home, "socket", "marmot-agent.sock"), r));
  const core = new FakeCore(server);
  core.holdHello = holdHello;
  const queries: FakeQuery[] = [];
  const titles: unknown[][] = [];
  let readied = 0;
  const running = run({
    home,
    cwd,
    model: "model-x",
    permissionMode: "default",
    query: ({ prompt, options }) => {
      const q = new FakeQuery(options, prompt);
      queries.push(q);
      return q;
    },
    version: "0.0.0",
    harnessVersion: "2.1.0",
    warn: (kind) => warnings.push(kind),
    // A stand-in for the SDK's MCP server: the test calls the tool's handler itself.
    fileServer: (send, setTitle) => ({ send, setTitle }),
    renameSession: async (...args) => {
      await rename?.();
      titles.push(args);
    },
    ready: () => (readied += 1),
  });
  const warnings: string[] = [];
  const done = async () => {
    stopping.delete(done);
    core.close();
    await running;
    rmSync(home, { recursive: true, force: true });
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  };
  // A test that fails before it stops the connector must not keep the others waiting.
  stopping.add(done);
  await until(() => core.hello !== undefined, "the hello");
  return { core, queries, running, warnings, titles, readied: () => readied, done };
}

const stopping = new Set<() => Promise<void>>();
afterEach(async () => {
  for (const done of [...stopping]) await done();
});

const PROMPT = { message: "m1", text: "list the files", chat: { id: "c1", group: true, name: null }, sender: { id: "p1", name: "Alice" }, attachments: [] };

function init(uuid: string): Json {
  return { type: "system", subtype: "init", session_id: "s1", uuid, model: "model-a", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] };
}

const DONE = { type: "result", subtype: "success", is_error: false, session_id: "s1", duration_ms: 1, usage: {} };

/** A running turn, started by a prompt. */
async function turn(core: FakeCore, queries: FakeQuery[]): Promise<{ q: FakeQuery; turn: string }> {
  assert.deepEqual(await core.request("prompt", PROMPT), { jsonrpc: "2.0", id: 101, result: {} });
  const q = queries[0]!;
  q.say(init("u1"));
  await until(() => core.event((e) => e["type"] === "turn") !== undefined, "the turn");
  return { q, turn: core.event((e) => e["type"] === "turn")!["turn"] as string };
}

const BASH = { command: "touch x", description: "make a file" };
const SUGGESTION = { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "touch x" }], behavior: "allow", destination: "localSettings" };

test("the hello names the protocol, the token, Claude Code and its seven capabilities", async () => {
  const { core, done } = await start();
  const params = core.hello!["params"] as Json;
  assert.equal(params["protocol"], "marmot.agent-control.v3");
  assert.equal(params["token"], TOKEN);
  assert.deepEqual(params["harness"], { name: "claude-code", version: "2.1.0" });
  assert.deepEqual(params["connector"], { name: "marmot-agent-claude-code", version: "0.0.0" });
  assert.deepEqual(params["capabilities"], {
    interrupt: true,
    mid_turn: "fold",
    sessions: "core",
    resume: true,
    approvals: true,
    files_in: "any",
    approval_commands: [],
  });
  assert.deepEqual(params["capabilities"], CAPABILITIES);
  // The folder it works in when a chat chose none, so the core can let a chat move it (D-101).
  assert.equal(params["folder"], "/nowhere");
  await done();
});

test("the connector says it is ready once the core has taken its hello, and not before (D-178)", async () => {
  const { core, readied, done } = await start("/nowhere", true);
  await new Promise((r) => setTimeout(r, 50));
  assert.equal(readied(), 0, "not while the hello waits for its answer");
  core.welcome();
  await until(() => readied() === 1, "the connector to say it is ready");
  await done();
});

test("a chat's folder starts its next query there, and a file it names is taken from there", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  assert.equal(q.options["cwd"], "/nowhere", "a chat that chose none works in the connector's folder");
  // A running query stays where it is: the folder applies from the next session (D-101).
  await core.request("prompt", { ...PROMPT, message: "m2", chat: { ...PROMPT.chat, folder: "/elsewhere/a" } });
  assert.equal(queries.length, 1);
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  const moved = { type: "new_session", chat: { ...PROMPT.chat, folder: "/elsewhere/a" }, session: "s1" };
  assert.deepEqual((await core.request("control", { request: "n1", by: { id: "p1", name: "Alice" }, action: moved }))["result"], {});
  await core.request("prompt", { ...PROMPT, message: "m3", chat: { ...PROMPT.chat, folder: "/elsewhere/a" } });
  assert.equal(queries.length, 2);
  const fresh = queries[1]!;
  assert.equal(fresh.options["cwd"], "/elsewhere/a");
  assert.equal("resume" in fresh.options, false);
  const { send } = (fresh.options["mcpServers"] as Record<string, { send: SendFile }>)["marmot"]!;
  await send("out.txt");
  assert.deepEqual(core.files[0], { chat: "c1", path: "/elsewhere/a/out.txt" });
  // A folder that is not a whole path is refused, on a prompt and on a new session.
  const relative = { ...PROMPT.chat, id: "c2", folder: "a" };
  const refused = await core.request("prompt", { ...PROMPT, message: "m4", chat: relative });
  assert.equal(((refused["error"] as Json)["data"] as Json)["reason"], "invalid");
  const bad = { type: "new_session", chat: relative, session: null };
  const control = await core.request("control", { request: "n2", by: { id: "p1", name: "Alice" }, action: bad });
  assert.equal(((control["error"] as Json)["data"] as Json)["reason"], "invalid");
  await done();
});

test("a prompt becomes a user message, and the turn it starts names it", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  assert.equal(q.options["permissionMode"], "default");
  assert.equal("resume" in q.options, false);
  await until(() => q.received.length === 1, "the user message");
  // In a group the model reads who wrote it (D-062).
  assert.deepEqual(q.received[0]!.message, { role: "user", content: "Alice: list the files" });
  const opened = core.event((e) => e["type"] === "turn")!;
  assert.deepEqual(opened["prompts"], ["m1"]);
  assert.equal(opened["chat"], "c1");
  assert.equal("harness" in opened, false);
  assert.equal("seq" in opened, false);
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  assert.equal("prompts" in core.event((e) => e["type"] === "turn" && e["state"] === "done")!, false);
  await done();
});

const turnEvents = (core: FakeCore) => core.events.filter((e) => e["type"] === "turn");
const running = (core: FakeCore) => turnEvents(core).filter((e) => e["state"] === "running");
const finished = (core: FakeCore) => core.event((e) => e["type"] === "turn" && e["state"] === "done");
/** Claude Code starts a user message it was sent, as its `command_lifecycle` message says. */
const begins = (q: FakeQuery, n: number) => ({ type: "command_lifecycle", command_uuid: q.received[n]!.uuid, state: "started", session_id: "s1" });

test("a message sent during a turn joins it at the next step, and the turn names it once started (D-212)", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  await core.request("prompt", { ...PROMPT, message: "m2", text: "and the hidden ones" });
  await until(() => q.received.length === 2, "the second user message");
  // Not "now", which would end the running turn and cut off its tool calls and subagents.
  assert.equal(q.received[1]!.priority, "next");
  assert.equal(q.interrupts, 0);
  q.say(begins(q, 1)); // Claude Code takes it at its next step, inside the turn
  q.say(DONE);
  await until(() => finished(core) !== undefined, "the turn's end");
  assert.equal(running(core).length, 1);
  assert.deepEqual(finished(core)!["prompts"], ["m1", "m2"]);
  await done();
});

test("a message sent during a turn that Claude Code starts only after it ends starts the person's next turn (D-212)", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  await core.request("prompt", { ...PROMPT, message: "m2", text: "and the hidden ones" });
  await until(() => q.received.length === 2, "the second user message");
  q.say(DONE);
  await until(() => finished(core) !== undefined, "the first turn's end");
  assert.equal("prompts" in finished(core)!, false);
  // A message sent before Claude Code starts the waiting one comes after it.
  await core.request("prompt", { ...PROMPT, message: "m3", text: "and the big ones" });
  await until(() => q.received.length === 3, "the third user message");
  q.say(begins(q, 1));
  q.say(begins(q, 2));
  q.say(init("u2"));
  await until(() => running(core).length === 2, "the second turn");
  assert.deepEqual(running(core)[1]!["prompts"], ["m2", "m3"]);
  assert.equal((running(core)[1]!["body"] as Json)["started_by"], "user");
  await done();
});

test("a message waiting when its turn ends makes the next turn the person's, even one a background task opens (D-212)", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  await core.request("prompt", { ...PROMPT, message: "m2", text: "and the hidden ones" });
  await until(() => q.received.length === 2, "the second user message");
  q.say(DONE);
  // A background task reports before Claude Code starts the waiting message: that opens the next turn.
  q.say({ type: "system", subtype: "task_notification", task_id: "b1", status: "completed", session_id: "s1", uuid: "n1" });
  q.say(begins(q, 1));
  await until(() => running(core).length === 2, "the second turn");
  assert.deepEqual(running(core)[1]!["prompts"], ["m2"]);
  assert.equal((running(core)[1]!["body"] as Json)["started_by"], "user");
  await done();
});

test("a command sent during a turn, which runs no hook, leaves the messages after it named rightly (D-212)", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  await core.request("prompt", { ...PROMPT, message: "/context", text: "/context" });
  await core.request("prompt", { ...PROMPT, message: "m3", text: "and the big ones" });
  await until(() => q.received.length === 3, "the later user messages");
  q.say(begins(q, 2)); // m3 joins the running turn; the command waits for it to end
  q.say(DONE);
  await until(() => finished(core) !== undefined, "the turn's end");
  assert.deepEqual(finished(core)!["prompts"], ["m1", "m3"]);
  await done();
});

for (const ended of [false, true]) {
  test(`a new session drops the messages its query had not started${ended ? ", after their turn ended" : ""} (D-212)`, async () => {
    const { core, queries, done } = await start();
    const { q } = await turn(core, queries);
    await core.request("prompt", { ...PROMPT, message: "m2", text: "and the hidden ones" });
    await until(() => q.received.length === 2, "the second user message");
    if (ended) {
      q.say(DONE);
      await until(() => finished(core) !== undefined, "the turn's end");
    }
    const action = { type: "new_session", chat: { id: "c1", group: true, name: null }, session: "s1" };
    assert.deepEqual((await core.request("control", { request: "n1", by: { id: "p1", name: "Alice" }, action }))["result"], {});
    await core.request("prompt", { ...PROMPT, message: "m3" });
    const fresh = queries[1]!;
    await until(() => fresh.received.length === 1, "the new query's message");
    assert.equal(fresh.received[0]!.priority, undefined);
    fresh.say({ ...init("u2"), session_id: "s2" });
    await until(() => running(core).length === 2, "the new session's turn");
    assert.deepEqual(running(core)[1]!["prompts"], ["m3"]);
    await done();
  });
}

/** What every query must be given, fresh or resumed. */
function assertQueryOptions(q: FakeQuery): void {
  // No allow rule or hook from the owner's own settings may approve or run anything in a chat.
  assert.deepEqual(q.options["settingSources"], []);
  // As the reasoning recording was made: without it, thinking blocks arrive empty.
  assert.deepEqual(q.options["thinking"], { type: "adaptive", display: "summarized" });
}

test("a query loads no Claude Code settings files and asks for summarized reasoning", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  assertQueryOptions(q);
  await done();
});

function sessionTitles(core: FakeCore): unknown[] {
  return core.events.filter((e) => e["type"] === "session" && e["state"] === "running").map((e) => (e["body"] as Json)["title"]);
}

test("the MCP tool accepts only short, nonempty, single-line titles", async () => {
  const tool = titleTool(async (title) => title === "Fix widgets");
  assert.equal("mcp__marmot__" + tool.name, TITLE_TOOL);
  const schema = z.object(tool.inputSchema);
  for (const title of [" ", "x".repeat(81), "a\nb", "a\u2028b", "a\u2029b"]) {
    assert.equal(schema.safeParse({ title }).success, false);
  }
  const named = await tool.handler(schema.parse({ title: " Fix widgets " }), {});
  const unchanged = await tool.handler(schema.parse({ title: "Other" }), {});
  assert.deepEqual(named.content, [{ type: "text", text: "Titled." }]);
  assert.deepEqual(unchanged.content, [{ type: "text", text: "Title unchanged. Continue without retrying." }]);
});

test("PreToolUse protects title calls without canUseTool, even when no file tool is offered", async () => {
  let q!: FakeQuery;
  const connector = new Connector({
    cwd: "/nowhere",
    permissionMode: "bypassPermissions",
    query: ({ options, prompt }) => (q = new FakeQuery(options, prompt)),
    send: () => {},
    fileServer: (send, setTitle) => {
      assert.equal(send, undefined);
      return { setTitle };
    },
    renameSession: async () => {},
  });
  try {
    await connector.serve("prompt", PROMPT);
    assert.equal(q.options["permissionMode"], "bypassPermissions");
    await q.submit("s1");
    assert.equal(await q.beforeTitle("s1"), "deny", "no active turn yet");
    q.say(init("u1"));
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(await q.beforeTitle("s1", "subagent"), "deny");
    assert.equal(await q.beforeTitle("s2"), "deny");
    assert.equal(await q.beforeTitle("s1"), undefined);
    assert.equal(await q.setTitle("Check widgets"), true);
    assert.equal(await q.beforeTitle("s1"), "deny");
  } finally {
    connector.close();
  }
  assert.equal(await q.beforeTitle("s1"), "deny");
});

test("resuming a different session after a query fails restores its own title before init", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.fail(new Error("stopped"));
  await until(() => !!core.event((e) => e["state"] === "cancelled"), "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2", session: "s2" });
  const next = queries[1]!;
  assert.equal(next.options["resume"], "s2");
  await next.submit("s2", "Restored title");
  next.say({ ...init("u2"), session_id: "s2" });
  await until(() => sessionTitles(core).length >= 2, "the restored session");
  const sessions = core.events.filter((e) => e["type"] === "session");
  assert.deepEqual(sessions.map((e) => [e["item"], e["state"]]), [
    ["session:s1", "running"], ["session:s1", "done"], ["session:s2", "running"],
  ]);
  assert.deepEqual(sessionTitles(core), [undefined, "Restored title"]);
  await done();
});

test("a query failure after a reset cancels the turn without resuming the cleared session", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say({ type: "conversation_reset", session_id: "s1", trigger: "clear", new_conversation_id: "new" });
  await new Promise((resolve) => setImmediate(resolve));
  q.fail(new Error("stopped"));
  await until(() => !!core.event((e) => e["state"] === "cancelled"), "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  assert.equal(queries[1]!.options["resume"], undefined);
  const items = core.events.filter((e) => ["turn", "session"].includes(String(e["type"])));
  assert.deepEqual(items.map((e) => [e["item"], e["state"]]), [
    ["session:s1", "running"], ["turn:s1:u1", "running"], ["turn:s1:u1", "cancelled"], ["session:s1", "done"],
  ]);
  await done();
});

test("a replacement session can restore a title or ask for one while the old turn resets", async () => {
  for (const restored of ["Restored topic", undefined]) {
    const { core, queries, done } = await start();
    const { q } = await turn(core, queries);
    q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
    await new Promise((resolve) => setImmediate(resolve));
    const hook = await q.submit("s2", restored);
    assert.equal(!!hook["hookSpecificOutput"], restored === undefined);
    assert.equal(await q.setTitle("Too soon"), false);
    q.say({ ...init("u2"), session_id: "s2" });
    await until(() => !!core.event((e) => e["item"] === "turn:s2:u2"), "the replacement turn");
    assert.deepEqual(sessionTitles(core), [undefined, restored]);
    assert.equal(await q.setTitle("New topic"), restored === undefined);
    await done();
  }
});

test("late results from a reset session cannot finish a replacement turn or start another", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
  q.say({ ...init("u2"), session_id: "s2" });
  q.say(DONE);
  q.say({ ...DONE, session_id: "s2" });
  q.say(DONE);
  q.say({ type: "system", subtype: "session_title_changed", session_id: "s2", title: "Current topic" });
  await new Promise((resolve) => setImmediate(resolve));
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const turns = core.events.filter((e) => e["type"] === "turn");
  assert.deepEqual(turns.map((e) => [e["item"], e["state"]]), [
    ["turn:s1:u1", "running"], ["turn:s1:u1", "cancelled"], ["turn:s2:u2", "running"], ["turn:s2:u2", "done"],
  ]);
  assert.equal((turns.at(-1)?.["native"] as { payload: Json }).payload["session_id"], "s2");
  assert.equal(sessionTitles(core).at(-1), "Current topic");
  await done();
});

test("a new session after a reset can start before the old turn returns a result", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say({ type: "conversation_reset", session_id: "s1", trigger: "clear", new_conversation_id: "new" });
  q.say({ ...init("u2"), session_id: "s2" });
  q.say({ ...DONE, session_id: "s2" });
  await until(() => !!core.event((e) => e["type"] === "turn" && e["state"] === "done"), "the result");
  const items = core.events.filter((e) => ["turn", "session"].includes(String(e["type"])));
  assert.deepEqual(items.map((e) => [e["item"], e["state"]]), [
    ["session:s1", "running"], ["turn:s1:u1", "running"], ["turn:s1:u1", "cancelled"], ["session:s1", "done"],
    ["session:s2", "running"], ["turn:s2:u2", "running"], ["turn:s2:u2", "done"],
  ]);
  await done();
});

test("a late title from the cleared session cannot replace a restored title before init", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(DONE);
  q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
  await until(() => !!core.event((e) => e["type"] === "session" && e["state"] === "done"), "the reset");
  await q.submit("s2", "Restored title");
  q.say({ type: "system", subtype: "session_title_changed", session_id: "s1", title: "Late" });
  q.say({ ...init("u2"), session_id: "s2" });
  await until(() => sessionTitles(core).length >= 2, "the restored session");
  assert.deepEqual(sessionTitles(core), [undefined, "Restored title"]);
  await done();
});

test("a stale reset has no effect and a reset during a turn preserves its single result", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const reset = { type: "conversation_reset", session_id: "s1", trigger: "clear", new_conversation_id: "new" };
  q.say({ ...reset, session_id: "older" });
  q.say(reset);
  q.say(DONE);
  q.say({ ...init("u2"), session_id: "s2" });
  q.say({ ...DONE, session_id: "s2" });
  await until(() => !!core.event((e) => e["item"] === "turn:s2:u2" && e["state"] === "done"), "both results");
  const events = core.events.filter((e) => ["turn", "session"].includes(String(e["type"])));
  assert.deepEqual(events.map((e) => [e["item"], e["state"]]), [
    ["session:s1", "running"], ["turn:s1:u1", "running"], ["turn:s1:u1", "done"], ["session:s1", "done"],
    ["session:s2", "running"], ["turn:s2:u2", "running"], ["turn:s2:u2", "done"],
  ]);
  assert.deepEqual(events[3]?.["native"], { kind: "conversation_reset", payload: reset });
  await done();
});

test("one topic per session, saved in the chat's folder, with native edits and clears taking precedence", async () => {
  const { core, queries, titles, done } = await start();
  await core.request("prompt", { ...PROMPT, chat: { ...PROMPT.chat, folder: "/project" } });
  const q = queries[0]!;
  const hook = (await q.submit("s1"))["hookSpecificOutput"] as Json;
  assert.match(String(hook["additionalContext"]), /mcp__marmot__set_session_title/);
  q.say(init("u1"));
  await until(() => sessionTitles(core).length === 1, "the session");
  assert.deepEqual(sessionTitles(core), [undefined], "no prompt used as a title");
  const input = { title: "Test widgets" };
  assert.equal((await q.ask(TITLE_TOOL, input, { agentID: "sub" })).behavior, "deny");
  assert.equal((await q.ask(TITLE_TOOL, input, {})).behavior, "allow");
  assert.deepEqual(await Promise.all([q.setTitle(input.title), q.setTitle("Second")]), [true, false]);
  assert.deepEqual(titles, [["s1", "Test widgets", { dir: "/project" }]]);
  assert.deepEqual(await q.submit("s1"), {});
  const native = { type: "system", subtype: "session_title_changed", session_id: "s1" };
  q.say({ ...native, title: input.title });
  q.say({ ...native, title: "Renamed" });
  q.say({ ...native, title: "" });
  await until(() => sessionTitles(core).length >= 4, "the native edits");
  assert.deepEqual(sessionTitles(core), [undefined, "Test widgets", "Renamed", undefined]);
  assert.deepEqual(await q.submit("s1"), {});
  assert.equal(await q.setTitle("Ignored"), false);
  assert.equal(queries.length, 1);
  await done();
});

test("a resumed title before init or a clear during the turn blocks the first automatic name", async () => {
  const { core, queries, titles, done } = await start();
  await core.request("prompt", { ...PROMPT, session: "s1" });
  const q = queries[0]!;
  const native = { type: "system", subtype: "session_title_changed", session_id: "s1" };
  q.say({ ...native, title: "Existing" });
  assert.deepEqual(await q.submit("s1", "Existing"), {});
  q.say(init("u1"));
  await until(() => sessionTitles(core).length === 1, "the resumed session");
  assert.deepEqual(sessionTitles(core), ["Existing"]);
  assert.equal(await q.setTitle("Ignored"), false);
  q.say(DONE);
  q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
  await until(() => !!core.event((e) => e["type"] === "session" && e["state"] === "done"), "the reset");
  assert.ok((await q.submit("s2"))["hookSpecificOutput"]);
  q.say({ ...native, title: "Late before init" });
  q.say({ ...init("u2"), session_id: "s2" });
  q.say({ ...native, session_id: "s2", title: null });
  q.say({ ...native, title: "Stale" });
  q.say({ type: "system", subtype: "status", session_id: "s2", permissionMode: "plan" });
  await until(() => sessionTitles(core).length >= 3, "the edit after a clear");
  assert.deepEqual(sessionTitles(core), ["Existing", undefined, undefined]);
  assert.equal(await q.setTitle("Ignored"), false);
  assert.deepEqual(titles, []);
  await done();
});

test("the SDK hook restores a title without using prompt text and cannot transfer it to another chat", async () => {
  const { core, queries, titles, done } = await start();
  await core.request("prompt", { ...PROMPT, session: "s1" });
  const first = queries[0]!;
  assert.deepEqual(await first.submit("s1", "Existing"), {});
  first.say(init("u1"));
  await until(() => sessionTitles(core).length === 1, "the restored title");
  await core.request("prompt", { ...PROMPT, message: "m2", chat: { ...PROMPT.chat, id: "c2" } });
  const second = queries[1]!;
  assert.deepEqual(await second.submit("s1", "Another chat"), {});
  assert.deepEqual(await second.submit("s1"), {});
  second.say({ ...init("u2"), session_id: "s2" });
  await until(() => sessionTitles(core).length === 2, "the second session");
  assert.equal(await second.setTitle("Wrong session"), false);
  assert.deepEqual(sessionTitles(core), ["Existing", undefined]);
  assert.deepEqual(titles, []);
  await done();
});

test("a failed rename leaves the session unnamed and a resume can restore the saved title", async () => {
  const { core, queries, warnings, done } = await start("/nowhere", false, async () => { throw new Error("private details"); });
  const { q } = await turn(core, queries);
  await q.submit("s1");
  const tool = titleTool((title) => q.setTitle(title));
  const reply = await tool.handler({ title: "Unsaved" }, {});
  assert.deepEqual(reply.content, [{ type: "text", text: "Title unchanged. Continue without retrying." }]);
  assert.equal(warnings.at(-1), "the session title could not be saved");
  assert.equal(await q.setTitle("Second"), false);
  q.fail(new Error("stopped"));
  await until(() => !!core.event((e) => e["state"] === "cancelled"), "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const next = queries[1]!;
  assert.deepEqual(sessionTitles(core), [undefined]);
  await next.submit("s1", "Check widgets");
  next.say(init("u2"));
  await until(() => !!core.event((e) => e["turn"] === "s1:u2"), "the resumed turn");
  assert.equal(await q.setTitle("Stale"), false);
  assert.equal(await next.setTitle("Second"), false);
  await until(() => sessionTitles(core).length === 2, "the title");
  assert.deepEqual(sessionTitles(core), [undefined, "Check widgets"]);
  await done();
});

test("only the current query can name a resumed unnamed session", async () => {
  const { core, queries, titles, done } = await start();
  const { q } = await turn(core, queries);
  await q.submit("s1");
  q.fail(new Error("stopped"));
  await until(() => !!core.event((e) => e["state"] === "cancelled"), "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const next = queries[1]!;
  assert.ok((await next.submit("s1"))["hookSpecificOutput"]);
  next.say(init("u2"));
  await until(() => !!core.event((e) => e["turn"] === "s1:u2"), "the resumed turn");
  assert.equal(await q.setTitle("Stale"), false);
  assert.equal(await next.setTitle("Check widgets"), true);
  await until(() => sessionTitles(core).length === 2, "the title");
  assert.deepEqual(sessionTitles(core), [undefined, "Check widgets"]);
  assert.equal(titles.length, 1);
  await done();
});

test("a saved title on resume supersedes an earlier name but not a later clear", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  await q.submit("s1");
  assert.equal(await q.setTitle("First"), true);
  q.fail(new Error("stopped"));
  await until(() => !!core.event((e) => e["state"] === "cancelled"), "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const next = queries[1]!;
  await next.submit("s1", "Changed elsewhere");
  next.say(init("u2"));
  await until(() => !!core.event((e) => e["turn"] === "s1:u2"), "the resumed turn");
  assert.deepEqual(sessionTitles(core), [undefined, "First", "Changed elsewhere"]);
  next.say({ type: "system", subtype: "session_title_changed", session_id: "s1", title: "" });
  await until(() => sessionTitles(core).length === 4, "the native clear");
  await next.submit("s1", "Changed elsewhere");
  next.fail(new Error("stopped again"));
  await until(() => next.closed, "the failed query after a clear");
  await core.request("prompt", { ...PROMPT, message: "m3" });
  const third = queries[2]!;
  await third.submit("s1", "Changed elsewhere");
  third.say(init("u3"));
  await until(() => !!core.event((e) => e["turn"] === "s1:u3"), "the resume after a clear");
  assert.deepEqual(sessionTitles(core), [undefined, "First", "Changed elsewhere", undefined]);
  third.fail(new Error("stopped again"));
  await until(() => third.closed, "the next failed query");
  await core.request("prompt", { ...PROMPT, message: "m4" });
  const fourth = queries[3]!;
  await fourth.submit("s1", "New topic");
  fourth.say(init("u4"));
  await until(() => !!core.event((e) => e["turn"] === "s1:u4"), "the resume with a different title");
  await done();
  assert.deepEqual(sessionTitles(core), [undefined, "First", "Changed elsewhere", undefined, "New topic"]);
});

test("a delayed save reports no change after a reset, native edit or query failure", async () => {
  for (const outcome of ["reset", "edit", "failure"]) {
    const hold = Promise.withResolvers<void>();
    const { core, queries, done } = await start("/nowhere", false, () => hold.promise);
    const { q } = await turn(core, queries);
    await q.submit("s1");
    const saving = q.setTitle("Old");
    assert.deepEqual(await q.submit("s1"), {}, "no second naming request while the save is pending");
    assert.equal(await q.setTitle("Second"), false);
    if (outcome === "reset") {
      q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
      q.say({ ...init("u2"), session_id: "s2" });
      await until(() => !!core.event((e) => e["turn"] === "s2:u2"), "the replacement turn");
    } else if (outcome === "edit") {
      q.say({ type: "system", subtype: "session_title_changed", session_id: "s1", title: "Manual" });
      await until(() => sessionTitles(core).includes("Manual"), "the native edit");
    } else {
      q.fail(new Error("stopped"));
      await until(() => q.closed, "the failed query");
    }
    hold.resolve();
    const changed = await saving;
    await done();
    assert.equal(changed, false, outcome);
    const expected = outcome === "failure" ? [undefined] : [undefined, outcome === "reset" ? undefined : "Manual"];
    assert.deepEqual(sessionTitles(core), expected);
  }
});

test("a late save cannot undo a native rename or clear on resume", async () => {
  const cases = [
    { outcome: "rename", saved: ["Old", "Manual"] },
    { outcome: "clear after repair", saved: ["Old", "Manual"] },
    { outcome: "clear", saved: ["Old"] },
    { outcome: "save failed", saved: ["Old"] },
    { outcome: "save failed before a rename and clear", saved: ["Old"] },
    { outcome: "clear during repair", editDuringSave: "", saved: ["Old", "Manual"] },
    { outcome: "clear during failed repair", editDuringSave: "", saved: ["Old"] },
    { outcome: "rename during repair", editDuringSave: "Manual 2", saved: ["Old", "Manual", "Manual 2"] },
  ];
  for (const { outcome, editDuringSave, saved } of cases) {
    const hold = Promise.withResolvers<void>();
    const repair = Promise.withResolvers<void>();
    let attempts = 0;
    const { core, queries, titles, warnings, done } = await start("/nowhere", false, async () => {
      if (++attempts === 1) return hold.promise;
      if (outcome.startsWith("save failed")) throw new Error("rename failed");
      if (attempts === 2 && editDuringSave !== undefined) return repair.promise;
    });
    const { q } = await turn(core, queries);
    await q.submit("s1");
    const saving = q.setTitle("Old");
    const edit = { type: "system", subtype: "session_title_changed", session_id: "s1", title: "Manual" };
    q.say(edit);
    await until(() => sessionTitles(core).includes("Manual"), "the native edit");
    if (outcome === "clear") {
      q.say({ ...edit, title: "" });
      await until(() => sessionTitles(core).length === 3, "the native clear");
    }
    q.fail(new Error("stopped"));
    await until(() => q.closed, "the failed query");
    await core.request("prompt", { ...PROMPT, message: "m2" });
    const next = queries[1]!;
    await next.submit("s1", "Old");
    next.say(init("u2"));
    await until(() => !!core.event((e) => e["turn"] === "s1:u2"), "the resumed turn");
    hold.resolve();
    if (editDuringSave !== undefined) {
      await until(() => attempts === 2, "the second save");
      next.say({ ...edit, title: editDuringSave });
      await until(() => sessionTitles(core).length === 3, "the second native edit");
      if (outcome === "clear during failed repair") repair.reject(new Error("rename failed"));
      else repair.resolve();
    }
    assert.equal(await saving, false);
    if (outcome.includes("failed")) assert.equal(warnings.at(-1), "the session title could not be saved");
    const renamed = outcome === "save failed before a rename and clear";
    if (renamed) {
      next.say({ ...edit, title: "Native" });
      next.say({ ...edit, title: "" });
      await until(() => sessionTitles(core).length === 4, "the native rename and clear");
    }
    if (outcome === "clear after repair") {
      next.say({ ...edit, title: "" });
      await until(() => sessionTitles(core).length === 3, "the clear after both writes");
    }
    next.fail(new Error("stopped again"));
    await until(() => next.closed, "the second failed query");
    await core.request("prompt", { ...PROMPT, message: "m3" });
    const third = queries[2]!;
    await third.submit("s1", renamed ? "Native" : String(titles.at(-1)![1]));
    third.say(init("u3"));
    await until(() => !!core.event((e) => e["turn"] === "s1:u3"), "the next resume");
    assert.deepEqual(await third.submit("s1"), {});
    await done();
    const expected: (string | undefined)[] = [undefined, "Manual"];
    if (outcome.startsWith("clear") || editDuringSave !== undefined) expected.push(editDuringSave || undefined);
    if (renamed) expected.push("Native", undefined);
    assert.deepEqual(sessionTitles(core), expected, outcome);
    assert.deepEqual(titles.map((args) => args[1]), saved, outcome);
  }
});

test("resuming while a title save is pending keeps the chat and transcript in sync", async () => {
  for (const succeeds of [true, false]) {
    const hold = Promise.withResolvers<void>();
    let writes = 0;
    const { core, queries, titles, done } = await start("/nowhere", false, async () => {
      if (++writes === 1) await hold.promise;
    });
    const { q } = await turn(core, queries);
    await q.submit("s1");
    const saving = q.setTitle("Old");
    q.fail(new Error("stopped"));
    await until(() => q.closed, "the failed query");
    await core.request("prompt", { ...PROMPT, message: "m2" });
    const next = queries[1]!;
    const prompt = await next.submit("s1");
    next.say(init("u2"));
    await until(() => !!core.event((e) => e["turn"] === "s1:u2"), "the resumed turn");
    const second = await next.setTitle("New");
    if (succeeds) hold.resolve();
    else hold.reject(new Error("save failed"));
    assert.equal(await saving, false, "the old query is closed");
    assert.equal(writes, 1);
    assert.deepEqual(prompt, {});
    assert.equal(second, false);
    if (!succeeds) {
      assert.deepEqual(sessionTitles(core), [undefined]);
      assert.ok((await next.submit("s1"))["hookSpecificOutput"]);
      assert.equal(await next.setTitle("Retry"), true);
    }
    await until(() => sessionTitles(core).length === 2, "the saved title");
    await done();
    assert.equal(titles.length, 1);
    assert.deepEqual(sessionTitles(core), [undefined, succeeds ? "Old" : "Retry"]);
    assert.equal(titles[0]![1], sessionTitles(core).at(-1));
  }
});

test("a background task can still finish after its turn and a resumable query failure", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const task = { type: "system", session_id: "s1", task_type: "local_bash", task_id: "x", description: "Check" };
  q.say({ ...task, subtype: "task_started", uuid: "start" });
  q.say(DONE);
  q.fail(new Error("stopped"));
  await until(() => q.closed, "the failed query");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const next = queries[1]!;
  next.say(init("u2"));
  next.say({ ...task, subtype: "task_notification", status: "completed", uuid: "end" });
  await until(() => !!core.event((e) => e["item"] === "task:x" && e["state"] === "done"), "the task result");
  assert.deepEqual(core.events.filter((e) => e["type"] === "task").map((e) => e["state"]), ["running", "done"]);
  await done();
});

test("a reset cancels the old session's tasks and ignores late replies around the next init", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const task = { type: "system", session_id: "s1", task_type: "local_bash", task_id: "x", description: "Check" };
  const late = { ...task, subtype: "task_notification", status: "completed", uuid: "late" };
  q.say({ ...task, subtype: "task_started", uuid: "start" });
  q.say(DONE);
  q.say({ type: "conversation_reset", session_id: "s1", new_conversation_id: "new" });
  q.say(late);
  q.say(DONE);
  q.say({ ...init("u2"), session_id: "s2" });
  q.say(late);
  q.say({ ...DONE, session_id: "s2" });
  await until(() => !!core.event((e) => e["session"] === "s2" && e["type"] === "turn" && e["state"] === "done"), "result");
  const tasks = core.events.filter((e) => e["type"] === "task");
  const order = core.events.map((e) => `${e["item"]}:${e["state"]}`);
  assert.ok(order.indexOf("turn:s1:u1:done") < order.indexOf("task:x:cancelled"));
  assert.ok(order.indexOf("task:x:cancelled") < order.indexOf("session:s1:done"));
  assert.deepEqual(tasks.map((e) => [e["session"], e["turn"], e["state"]]), [
    ["s1", "s1:u1", "running"], ["s1", "s1:u1", "cancelled"],
  ]);
  assert.equal(tasks[1]?.["native"] ?? null, null);
  assert.deepEqual(core.events.filter((e) => e["type"] === "turn").map((e) => e["item"]), [
    "turn:s1:u1", "turn:s1:u1", "turn:s2:u2", "turn:s2:u2",
  ]);
  await done();
});

test("the agent sends a file: the core is asked with the chat and a whole path, and the model hears how it went", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  // The tool needs nobody's approval in the chat: the core decides what may be sent (D-090).
  const input = { path: "out/notes.txt" };
  assert.deepEqual(await q.ask("mcp__marmot__send_file", input, { requestId: "r9" }), { behavior: "allow", updatedInput: input });
  assert.equal(core.event((e) => e["type"] === "approval"), undefined, "no approval is asked in the chat");
  const { send } = (q.options["mcpServers"] as Record<string, { send: SendFile }>)["marmot"]!;
  assert.deepEqual(await send("out/notes.txt"), { text: "Sent.", failed: false });
  assert.deepEqual(core.files[0], { chat: "c1", path: "/nowhere/out/notes.txt" });
  const detail = "The file is outside the folders the agent may send files from.";
  core.answerFile = () => ({ error: { code: -32000, message: "not_allowed", data: { reason: "not_allowed", detail } } });
  assert.deepEqual(await send("/elsewhere/secret.txt"), { text: `Not sent: ${detail}`, failed: true });
  assert.deepEqual(core.files[1], { chat: "c1", path: "/elsewhere/secret.txt" });
  await done();
});

test("a file named relative to a working folder given as `.` reaches the core as a whole path, its `..` kept", async () => {
  const { core, queries, done } = await start(".");
  const { q } = await turn(core, queries);
  assert.equal(q.options["cwd"], process.cwd(), "Claude Code is given the folder whole");
  const { send } = (q.options["mcpServers"] as Record<string, { send: SendFile }>)["marmot"]!;
  await send("link/../notes.txt");
  // Not shortened to `notes.txt`: if `link` leads elsewhere, `..` leads elsewhere too, and the core follows it.
  assert.deepEqual(core.files[0], { chat: "c1", path: `${process.cwd()}/link/../notes.txt` });
  await done();
});

test("an approval answered with c0 allows once, and its next event settles the answer", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const asked = q.ask("Bash", BASH, { suggestions: [SUGGESTION], toolUseID: "t1", requestId: "r1" });
  await until(() => core.event((e) => e["item"] === "approval:r1") !== undefined, "the approval");
  const answered = await core.request("answer", { request: "a1", item: "approval:r1", by: { id: "p1", name: "Alice" }, given: { choice: "c0" } });
  assert.deepEqual(answered["result"], {});
  assert.deepEqual(await asked, { behavior: "allow", updatedInput: BASH });
  await until(() => core.event((e) => e["item"] === "approval:r1" && e["state"] === "done") !== undefined, "the answer");
  const shown = core.event((e) => e["item"] === "approval:r1" && e["state"] === "done")!;
  assert.deepEqual(shown["settles"], ["a1"]);
  assert.deepEqual((shown["body"] as Json)["answer"], { choice: "c0" });
  // Answered once: the second answer is refused.
  const again = await core.request("answer", { request: "a2", item: "approval:r1", by: { id: "p1", name: "Alice" }, given: { choice: "c0" } });
  assert.equal(((again["error"] as Json)["data"] as Json)["reason"], "already_answered");
  await done();
});

test("a standing choice allows with Claude Code's suggestion, and the last choice denies", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const first = q.ask("Bash", BASH, { suggestions: [SUGGESTION], toolUseID: "t1", requestId: "r1" });
  const second = q.ask("Bash", BASH, { suggestions: [SUGGESTION], toolUseID: "t2", requestId: "r2" });
  await until(() => core.event((e) => e["item"] === "approval:r2") !== undefined, "the approvals");
  await core.request("answer", { request: "a2", item: "approval:r2", by: { id: "p1", name: "Alice" }, given: { choice: "c2" } });
  await core.request("answer", { request: "a1", item: "approval:r1", by: { id: "p1", name: "Alice" }, given: { choice: "c1" } });
  assert.deepEqual(await first, { behavior: "allow", updatedInput: BASH, updatedPermissions: [SUGGESTION] });
  assert.equal((await second).behavior, "deny");
  const denied = core.event((e) => e["item"] === "approval:r2" && e["state"] === "declined")!;
  assert.deepEqual(denied["settles"], ["a2"]);
  const allowed = core.event((e) => e["item"] === "approval:r1" && e["state"] === "done")!;
  assert.deepEqual(allowed["settles"], ["a1"]);
  assert.deepEqual((allowed["body"] as Json)["answer"], { choice: "c1" });
  await done();
});

test("the second of two distinct suggestions is the one that is applied, after a duplicate and an unoffered one", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const add = (content: string, behavior = "allow") => ({ type: "addRules", rules: [{ toolName: "Bash", ruleContent: content }], behavior, destination: "localSettings" });
  const suggestions = [add("ls"), add("ls"), add("rm *", "deny"), add("pwd")];
  const asked = q.ask("Bash", BASH, { suggestions, toolUseID: "t1", requestId: "r1" });
  await until(() => core.event((e) => e["item"] === "approval:r1") !== undefined, "the approval");
  const choices = ((core.event((e) => e["item"] === "approval:r1")!["body"] as Json)["choices"] as Json[]).map((c) => [c["id"], c["label"]]);
  assert.deepEqual(choices, [["c0", "Allow once"], ["c1", "Always allow ls"], ["c4", "Always allow pwd"], ["c5", "Deny"]]);
  await core.request("answer", { request: "a1", item: "approval:r1", by: { id: "p1", name: "Alice" }, given: { choice: "c4" } });
  assert.deepEqual(await asked, { behavior: "allow", updatedInput: BASH, updatedPermissions: [suggestions[3]] });
  await done();
});

test("the last choice denies when suggestions were left out", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const suggestions = [{ type: "addRules", rules: [{ toolName: "Bash", ruleContent: "rm *" }], behavior: "deny", destination: "localSettings" }];
  const asked = q.ask("Bash", BASH, { suggestions, toolUseID: "t1", requestId: "r1" });
  await until(() => core.event((e) => e["item"] === "approval:r1") !== undefined, "the approval");
  const choices = ((core.event((e) => e["item"] === "approval:r1")!["body"] as Json)["choices"] as Json[]).map((c) => c["id"]);
  assert.deepEqual(choices, ["c0", "c2"]);
  await core.request("answer", { request: "a1", item: "approval:r1", by: { id: "p1", name: "Alice" }, given: { choice: "c2" } });
  assert.equal((await asked).behavior, "deny");
  await done();
});

test("an interrupt reaches Claude Code and settles on the event that ends the turn", async () => {
  const { core, queries, done } = await start();
  const { q, turn: id } = await turn(core, queries);
  const taken = await core.request("control", { request: "i1", by: { id: "p1", name: "Alice" }, action: { type: "interrupt", turn: id } });
  assert.deepEqual(taken["result"], {});
  assert.equal(q.interrupts, 1);
  q.say({ ...DONE, subtype: "error_during_execution", is_error: true });
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "cancelled") !== undefined, "the turn's end");
  assert.deepEqual(core.event((e) => e["type"] === "turn" && e["state"] === "cancelled")!["settles"], ["i1"]);
  // With no turn running there is nothing to interrupt.
  const late = await core.request("control", { request: "i2", by: { id: "p1", name: "Alice" }, action: { type: "interrupt", turn: id } });
  assert.equal(((late["error"] as Json)["data"] as Json)["reason"], "nothing_to_do");
  await done();
});

test("an interrupt is taken once Claude Code has it, not once Claude Code answers", async () => {
  const { core, queries, done } = await start();
  const { q, turn: id } = await turn(core, queries);
  let answer!: (value: unknown) => void;
  q.interruptHold = new Promise((r) => (answer = r));
  const taken = core.request("control", { request: "i1", by: { id: "p1", name: "Alice" }, action: { type: "interrupt", turn: id } });
  const first = await Promise.race([taken, new Promise((r) => setTimeout(() => r("still waiting"), 3000))]);
  assert.deepEqual((first as Json)["result"], {});
  assert.equal(q.interrupts, 1);
  answer(undefined);
  q.say({ ...DONE, subtype: "error_during_execution", is_error: true });
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "cancelled") !== undefined, "the turn's end");
  assert.deepEqual(core.event((e) => e["type"] === "turn" && e["state"] === "cancelled")!["settles"], ["i1"]);
  await done();
});

test("a turn that ends on its own before Claude Code refuses a taken interrupt settles nothing", async () => {
  const { core, queries, done } = await start();
  const { q, turn: id } = await turn(core, queries);
  let refuse!: (error: Error) => void;
  q.interruptHold = new Promise((_, reject) => (refuse = reject));
  const taken = await core.request("control", { request: "i1", by: ALICE, action: { type: "interrupt", turn: id } });
  assert.deepEqual(taken["result"], {});
  // The turn finished as it would have: the interrupt had no effect, and the core settles it (D-087).
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  assert.equal("settles" in core.event((e) => e["type"] === "turn" && e["state"] === "done")!, false);
  refuse(new Error("no"));
  await done();
});

test("an interrupt Claude Code refuses at once is refused, and its turn's end settles nothing", async () => {
  const { core, queries, done } = await start();
  const { q, turn: id } = await turn(core, queries);
  const no = Promise.reject(new Error("no"));
  no.catch(() => undefined);
  q.interruptHold = no;
  const refused = await core.request("control", { request: "i1", by: { id: "p1", name: "Alice" }, action: { type: "interrupt", turn: id } });
  assert.equal(((refused["error"] as Json)["data"] as Json)["reason"], "failed");
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  assert.equal("settles" in core.event((e) => e["type"] === "turn" && e["state"] === "done")!, false);
  await done();
});

test("two approvals Claude Code names no request for, or an empty one, are two items, each answered on its own", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const first = q.ask("Bash", BASH, { toolUseID: "t1" });
  const second = q.ask("Bash", { command: "touch y" }, { toolUseID: "t2", requestId: "" });
  const approvals = () => [...new Set(core.events.filter((e) => e["type"] === "approval").map((e) => e["item"] as string))];
  await until(() => approvals().length === 2, "two approvals");
  const [one, two] = approvals();
  const answers = [
    await core.request("answer", { request: "a2", item: two, by: { id: "p1", name: "Alice" }, given: { choice: "c1" } }),
    await core.request("answer", { request: "a1", item: one, by: { id: "p1", name: "Alice" }, given: { choice: "c0" } }),
  ];
  assert.deepEqual(answers.map((a) => a["result"]), [{}, {}]);
  assert.deepEqual(await first, { behavior: "allow", updatedInput: BASH });
  assert.equal((await second).behavior, "deny");
  await done();
});

test("a new session ends the query, settles on the end of the session, and the next prompt starts afresh", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  const action = { type: "new_session", chat: { id: "c1", group: true, name: null }, session: "s1" };
  assert.deepEqual((await core.request("control", { request: "n1", by: { id: "p1", name: "Alice" }, action }))["result"], {});
  assert.equal(q.closed, true);
  const ended = core.event((e) => e["type"] === "session" && e["state"] === "done")!;
  assert.deepEqual(ended["settles"], ["n1"]);
  await core.request("prompt", { ...PROMPT, message: "m2" });
  assert.equal(queries.length, 2);
  assert.equal("resume" in queries[1]!.options, false);
  await done();
});

test("an answer to an item the connector does not know is refused, as is an unknown control", async () => {
  const { core, done } = await start();
  const answered = await core.request("answer", { request: "a1", item: "approval:nope", by: { id: "p1", name: "Alice" }, given: { choice: "c0" } });
  assert.equal(((answered["error"] as Json)["data"] as Json)["reason"], "unknown_item");
  const own = await core.request("control", { request: "o1", by: { id: "p1", name: "Alice" }, action: { type: "own", session: "s1", id: "x" } });
  assert.equal(((own["error"] as Json)["data"] as Json)["reason"], "not_supported");
  await done();
});

test("a run that fails ends its turn cancelled, and the next prompt resumes the session in a turn of its own", async () => {
  const { core, queries, done } = await start();
  const { q, turn: id } = await turn(core, queries);
  const asked = q.ask("Bash", BASH, { suggestions: [SUGGESTION], toolUseID: "t1", requestId: "r1" });
  await until(() => core.event((e) => e["item"] === "approval:r1") !== undefined, "the approval");
  // Claude Code crashes, or is killed, in the middle of the turn. The connector stays.
  q.fail(new Error("exited"));
  assert.equal((await asked).behavior, "deny");
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "cancelled") !== undefined, "the turn's end");
  assert.equal(core.event((e) => e["type"] === "turn" && e["state"] === "cancelled")!["turn"], id);
  assert.ok(core.event((e) => e["item"] === "approval:r1" && e["state"] === "cancelled"));
  // The session is not over: it is taken up again.
  assert.equal(core.event((e) => e["type"] === "session" && e["state"] === "done"), undefined);
  assert.deepEqual((await core.request("prompt", { ...PROMPT, message: "m2" }))["result"], {});
  assert.equal(queries.length, 2);
  const resumed = queries[1]!;
  assert.equal(resumed.options["resume"], "s1");
  assertQueryOptions(resumed);
  await until(() => resumed.received.length === 1, "the user message");
  // No turn is running, so the message does not try to end one.
  assert.equal(resumed.received[0]!.priority, undefined);
  resumed.say(init("u2"));
  await until(() => core.event((e) => e["type"] === "turn" && e["turn"] === "s1:u2") !== undefined, "the new turn");
  const next = core.event((e) => e["type"] === "turn" && e["turn"] === "s1:u2")!;
  assert.equal(next["state"], "running");
  assert.deepEqual(next["prompts"], ["m2"]);
  await done();
});

test("a prompt that asks to resume another chat's session is refused, even once that session is closed", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(DONE);
  const other = { ...PROMPT, message: "m2", chat: { id: "c2", group: true, name: null }, session: "s1" };
  const open = await core.request("prompt", other);
  assert.equal(((open["error"] as Json)["data"] as Json)["reason"], "invalid");
  const action = { type: "new_session", chat: { id: "c1", group: true, name: null }, session: "s1" };
  await core.request("control", { request: "n1", by: { id: "p1", name: "Alice" }, action });
  const closed = await core.request("prompt", { ...other, message: "m3" });
  assert.equal(((closed["error"] as Json)["data"] as Json)["reason"], "invalid");
  // No query was started for either.
  assert.equal(queries.length, 1);
  await done();
});

test("a resumed session gets the model and permission mode its item last showed", async () => {
  const { core, queries, done } = await start();
  await core.request("prompt", PROMPT);
  const q = queries[0]!;
  q.say({ ...init("u1"), model: "model-b", permissionMode: "acceptEdits" });
  await until(() => core.event((e) => e["type"] === "turn") !== undefined, "the turn");
  q.fail(new Error("exited"));
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "cancelled") !== undefined, "the turn's end");
  await core.request("prompt", { ...PROMPT, message: "m2" });
  const resumed = queries[1]!;
  assert.equal(resumed.options["resume"], "s1");
  assert.equal(resumed.options["model"], "model-b");
  assert.equal(resumed.options["permissionMode"], "acceptEdits");
  await done();
});

test("a session this connector has not seen is resumed with its own settings, and a fresh one gets the startup ones", async () => {
  const { core, queries, done } = await start();
  await core.request("prompt", { ...PROMPT, session: "s9" });
  const resumed = queries[0]!;
  assert.equal(resumed.options["resume"], "s9");
  assert.equal("model" in resumed.options, false);
  assert.equal("permissionMode" in resumed.options, false);
  await core.request("prompt", { ...PROMPT, message: "m2", chat: { id: "c2", group: true, name: null } });
  const fresh = queries[1]!;
  assert.equal("resume" in fresh.options, false);
  assert.equal(fresh.options["model"], "model-x");
  assert.equal(fresh.options["permissionMode"], "default");
  await done();
});

/** The value a session event shows for one setting. */
function shows(e: Json, setting: string): unknown {
  const settings = (e["body"] as Json)["settings"] as Json[];
  return settings.find((s) => s["id"] === setting)?.["value"];
}

const ALICE = { id: "p1", name: "Alice" };

test("a set settles on the session edit that shows its value, and not on an unrelated edit", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  let release!: () => void;
  q.hold = new Promise((r) => (release = r));
  const action = { type: "set", session: "s1", setting: "model", value: "model-b" };
  const taken = core.request("control", { request: "x1", by: ALICE, action });
  await until(() => q.sets.length === 1, "the switch");
  // While the switch is under way the permission mode changes: the session item is edited.
  q.say({ type: "system", subtype: "status", status: null, permissionMode: "acceptEdits", session_id: "s1", uuid: "u9" });
  const unrelated = (e: Json) => e["type"] === "session" && shows(e, "permission_mode") === "acceptEdits";
  await until(() => core.event(unrelated) !== undefined, "the unrelated edit");
  assert.equal("settles" in core.event(unrelated)!, false);
  release();
  assert.deepEqual((await taken)["result"], {});
  const switched = (e: Json) => e["type"] === "session" && shows(e, "model") === "model-b";
  await until(() => core.event(switched) !== undefined, "the switch shown");
  assert.deepEqual(core.event(switched)!["settles"], ["x1"]);
  await done();
});

test("a model switch between turns shows and settles at once", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  const action = { type: "set", session: "s1", setting: "model", value: "model-b" };
  assert.deepEqual((await core.request("control", { request: "x2", by: ALICE, action }))["result"], {});
  assert.deepEqual(q.sets, ["model=model-b"]);
  const switched = (e: Json) => e["type"] === "session" && shows(e, "model") === "model-b";
  await until(() => core.event(switched) !== undefined, "the switch shown");
  const shown = core.event(switched)!;
  assert.deepEqual(shown["settles"], ["x2"]);
  assert.equal(shown["state"], "running");
  await done();
});

test("a model switch's confirmation between turns opens no turn, and the next prompt starts the person's", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "done") !== undefined, "the turn's end");
  const action = { type: "set", session: "s1", setting: "model", value: "model-b" };
  assert.deepEqual((await core.request("control", { request: "x3", by: ALICE, action }))["result"], {});
  // Claude Code confirms the switch as local command output, and sends no result for it.
  const stdout = "<local-command-stdout>Set model to `model-b`</local-command-stdout>";
  q.say({ type: "user", message: { role: "user", content: stdout }, session_id: "s1", uuid: "u5", parent_tool_use_id: null });
  const notice = (e: Json) => e["item"] === "command-output:u5";
  await until(() => core.event(notice) !== undefined, "the confirmation");
  assert.equal(core.event(notice)!["turn"], undefined);
  const turns = () => core.events.filter((e) => e["type"] === "turn");
  assert.deepEqual(
    turns().map((e) => e["state"]),
    ["running", "done"],
    "no turn is left running",
  );
  assert.deepEqual(await core.request("prompt", { ...PROMPT, message: "m-2" }), { jsonrpc: "2.0", id: 103, result: {} });
  q.say(init("u6"));
  await until(() => turns().length === 3, "the next turn");
  assert.equal((turns()[2]!["body"] as Json)["started_by"], "user");
  assert.deepEqual(turns()[2]!["prompts"], ["m-2"]);
  await done();
});

const LIMIT = 4 * 1024 * 1024;

test("an approval too large for the socket goes without its native message, cut to fit, and can still be answered", async () => {
  const { core, queries, warnings, done } = await start();
  const { q } = await turn(core, queries);
  const huge = { command: `${"a".repeat(3 * 1024 * 1024)}${"z".repeat(3 * 1024 * 1024)}`, description: "make a file" };
  const asked = q.ask("Bash", huge, { suggestions: [SUGGESTION], toolUseID: "t1", requestId: "r1" });
  await until(() => core.event((e) => e["item"] === "approval:r1") !== undefined, "the approval");
  const waiting = core.event((e) => e["item"] === "approval:r1")!;
  assert.equal(waiting["state"], "waiting");
  assert.equal("native" in waiting, false);
  // The command is the approval's text: its start and its end are kept, with a mark where it was cut.
  const text = waiting["text"] as string;
  assert.ok(text.startsWith("aaaa") && text.endsWith("zzzz") && text.includes("cut"), "cut in the middle");
  assert.ok(text.length < huge.command.length);
  assert.equal(((waiting["body"] as Json)["choices"] as Json[]).length, 3);
  assert.ok(Math.max(...core.lines) <= LIMIT, "every line within the limit");
  assert.ok(warnings.length > 0);
  // Claude Code still gets the whole command back when it is allowed.
  await core.request("answer", { request: "a1", item: "approval:r1", by: ALICE, given: { choice: "c0" } });
  assert.deepEqual(await asked, { behavior: "allow", updatedInput: huge });
  await until(() => core.event((e) => e["item"] === "approval:r1" && e["state"] === "done") !== undefined, "the answer");
  const answered = core.event((e) => e["item"] === "approval:r1" && e["state"] === "done")!;
  assert.deepEqual(answered["settles"], ["a1"]);
  assert.equal("native" in answered, false);
  assert.ok(Math.max(...core.lines) <= LIMIT, "every line within the limit");
  await done();
});

test("a turn too large for the socket keeps its prompts and what it settles", async () => {
  const { core, queries, done } = await start();
  await core.request("prompt", PROMPT);
  const q = queries[0]!;
  // A field the translator does not read makes the native message, and nothing else, too large.
  q.say({ ...init("u1"), padding: "p".repeat(LIMIT) });
  await until(() => core.event((e) => e["type"] === "turn") !== undefined, "the turn");
  const opened = core.event((e) => e["type"] === "turn")!;
  assert.deepEqual(opened["prompts"], ["m1"]);
  assert.equal("native" in opened, false);
  await core.request("control", { request: "i1", by: ALICE, action: { type: "interrupt", turn: opened["turn"] } });
  q.say({ ...DONE, subtype: "error_during_execution", is_error: true, errors: ["e".repeat(2 * LIMIT)] });
  await until(() => core.event((e) => e["type"] === "turn" && e["state"] === "cancelled") !== undefined, "the turn's end");
  const ended = core.event((e) => e["type"] === "turn" && e["state"] === "cancelled")!;
  assert.deepEqual(ended["settles"], ["i1"]);
  assert.ok((ended["text"] as string).includes("cut"));
  assert.ok(Math.max(...core.lines) <= LIMIT, "every line within the limit");
  await done();
});

test("inbound images become image blocks and other files become path references in the prompt", async () => {
  const { core, queries, done } = await start();
  const dir = mkdtempSync(join(tmpdir(), "marmot-claude-attach-"));
  const pngPath = join(dir, "shot.png");
  const pdfPath = join(dir, "report.pdf");
  const svgPath = join(dir, "diagram.svg");
  const pngBytes = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  writeFileSync(pngPath, pngBytes);
  writeFileSync(pdfPath, "%PDF-1.4\n");
  writeFileSync(svgPath, "<svg></svg>");
  try {
    // Mixed prompt: PNG image block + PDF and SVG path references.
    const res1 = await core.request("prompt", {
      message: "m-mix",
      text: "check these",
      chat: { id: "c1", group: false, name: null },
      sender: { id: "p1", name: "Alice" },
      attachments: [
        { path: pngPath, name: "shot.png", media_type: "image/png" },
        { path: pdfPath, name: "report.pdf", media_type: "application/pdf" },
        { path: svgPath, name: "diagram.svg", media_type: "image/svg+xml" },
      ],
    });
    assert.deepEqual(res1["result"], {});
    const q = queries[0]!;
    await until(() => q.received.length === 1, "mixed prompt delivered");
    assert.deepEqual(q.received[0]!.message.content, [
      {
        type: "text",
        text: `check these\n[attached file: report.pdf (application/pdf) at ${pdfPath}]\n[attached file: diagram.svg (image/svg+xml) at ${svgPath}]`,
      },
      {
        type: "image",
        source: {
          type: "base64",
          media_type: "image/png",
          data: pngBytes.toString("base64"),
        },
      },
    ]);

    // Image-only prompt with empty text omits empty text block.
    const res2 = await core.request("prompt", {
      message: "m-img",
      text: "",
      chat: { id: "c1", group: false, name: null },
      sender: { id: "p1", name: "Alice" },
      attachments: [{ path: pngPath, name: "shot.png", media_type: "image/png" }],
    });
    assert.deepEqual(res2["result"], {});
    await until(() => q.received.length === 2, "image-only prompt delivered");
    assert.deepEqual(q.received[1]!.message.content, [
      {
        type: "image",
        source: {
          type: "base64",
          media_type: "image/png",
          data: pngBytes.toString("base64"),
        },
      },
    ]);

    // Non-image-only prompt stays a plain string with the path reference.
    const res3 = await core.request("prompt", {
      message: "m-pdf",
      text: "read the spec",
      chat: { id: "c1", group: false, name: null },
      sender: { id: "p1", name: "Alice" },
      attachments: [{ path: pdfPath, name: "report.pdf", media_type: "application/pdf" }],
    });
    assert.deepEqual(res3["result"], {});
    await until(() => q.received.length === 3, "pdf-only prompt delivered");
    assert.equal(
      q.received[2]!.message.content,
      `read the spec\n[attached file: report.pdf (application/pdf) at ${pdfPath}]`,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
    await done();
  }
});

test("invalid or unreadable attachments are refused before starting a query", async () => {
  const { core, queries, warnings, done } = await start();
  try {
    const badPath = await core.request("prompt", {
      message: "m-rel",
      text: "look",
      chat: { id: "c1", group: false, name: null },
      sender: { id: "p1", name: "Alice" },
      attachments: [{ path: "relative/shot.png", name: "shot.png", media_type: "image/png" }],
    });
    assert.equal(((badPath["error"] as Json)["data"] as Json)["reason"], "invalid");
    assert.equal(queries.length, 0, "no query started on invalid attachment");

    const missingPath = "/tmp/marmot-claude-definitely-missing-shot.png";
    const missing = await core.request("prompt", {
      message: "m-missing",
      text: "look",
      chat: { id: "c1", group: false, name: null },
      sender: { id: "p1", name: "Alice" },
      attachments: [{ path: missingPath, name: "shot.png", media_type: "image/png" }],
    });
    assert.equal(((missing["error"] as Json)["data"] as Json)["reason"], "failed");
    assert.equal(queries.length, 0, "no query started on unreadable image attachment");
    assert.ok(warnings.length > 0);
    for (const w of warnings) {
      assert.ok(!w.includes(missingPath), "warning must not log attachment path (D-071)");
    }
  } finally {
    await done();
  }
});
