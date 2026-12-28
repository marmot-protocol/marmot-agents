// The transport, run against a fake core on a real Unix socket and a fake `query` in place of the
// SDK's: no network and no Claude Code. The web search test uses a scrubbed recording.

import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { CAPABILITIES, promptText, run, type PermissionResult, type QueryLike, type UserMessage } from "../src/connector.ts";
import type { SendFile } from "../src/files.ts";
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
  /** Optional `supportedModels()` result, when a test wants to advertise models (D-215). */
  models: unknown[] | undefined;
  supportedModels(): Promise<unknown> {
    return Promise.resolve(this.models ?? []);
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

async function start(
  cwd = "/nowhere",
  holdHello = false,
  extra: { models?: unknown[]; renameSession?: (sessionId: string, title: string, opts?: { dir?: string }) => Promise<void> } = {},
): Promise<{
  core: FakeCore;
  queries: FakeQuery[];
  running: Promise<void>;
  warnings: string[];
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
  let readied = 0;
  const running = run({
    home,
    cwd,
    model: "model-x",
    permissionMode: "default",
    query: ({ prompt, options }) => {
      const q = new FakeQuery(options, prompt);
      if (extra.models !== undefined) q.models = extra.models;
      queries.push(q);
      return q;
    },
    version: "0.0.0",
    harnessVersion: "2.1.0",
    warn: (kind) => warnings.push(kind),
    // A stand-in for the SDK's MCP server: the test calls the tool's handler itself.
    fileServer: (send) => ({ send }),
    renameSession: extra.renameSession,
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
  return { core, queries, running, warnings, readied: () => readied, done };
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

function assistant(uuid: string, id: string, ...content: Json[]): Json {
  return { type: "assistant", uuid, session_id: "s1", parent_tool_use_id: null, message: { id, content, stop_reason: null } };
}

const progress = { type: "text", text: "Checking the files." };
const tool = { type: "tool_use", id: "t1", name: "Bash", input: BASH };

test("the recorded web search alerts only for its answer", async () => {
  const { core, queries, done } = await start();
  await core.request("prompt", PROMPT);
  const recording = new URL("../../../fixtures/recordings/claude/web_search.jsonl", import.meta.url);
  for (const line of readFileSync(recording, "utf8").trim().split("\n")) {
    const { via, msg } = JSON.parse(line);
    if (via !== "message") continue;
    queries[0]!.say(msg);
    await new Promise((resolve) => setImmediate(resolve));
  }
  await until(() => core.events.some((e) => e["type"] === "turn" && e["state"] === "done"), "the search's end");
  const messages = core.events.filter((e) => e["type"] === "message");
  assert.deepEqual(messages.map((e) => e["body"]), [{ phase: "commentary" }, {}]);
  await done();
});

test("title and setting updates between text and its tool keep the preface quiet and settle in order", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(assistant("u2", "a", progress));
  q.say({ type: "system", subtype: "session_title_changed", session_id: "s1", title: "Current topic" });
  await new Promise((resolve) => setImmediate(resolve));
  const action = { type: "set", session: "s1", setting: "model", value: "model-b" };
  assert.deepEqual((await core.request("control", { request: "x1", by: ALICE, action }))["result"], {});
  q.say(assistant("u3", "a", tool));
  await until(() => core.events.some((e) => e["type"] === "tool"), "the tool");
  const words = core.events.findIndex((e) => e["type"] === "message");
  assert.deepEqual(core.events[words]?.["body"], { phase: "commentary" });
  const following = core.events.slice(words + 1);
  assert.deepEqual(following.map((e) => e["type"]), ["session", "session", "tool"]);
  assert.deepEqual(following.map((e) => e["settles"]), [undefined, ["x1"], undefined]);
  await done();
});

test("a new session cannot overtake the previous session's words or silence them with a reused id", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(assistant("u2", "a", progress));
  q.say({ ...init("u3"), session_id: "s2", model: "model-b" });
  q.say({ ...assistant("u4", "a", tool), session_id: "s2" });
  await until(() => core.events.some((e) => e["type"] === "tool"), "the second session's tool");
  const words = core.event((e) => e["type"] === "message")!;
  assert.deepEqual(words["body"], {});
  assert.ok(core.events.indexOf(words) < core.events.findIndex((e) => e["session"] === "s2"));
  await done();
});

for (const split of [true, false]) {
  test(`text before a tool call is commentary (D-078, ${split ? "split" : "combined"} blocks)`, async () => {
    const { core, queries, done } = await start();
    const { q } = await turn(core, queries);
    if (split) {
      q.say(assistant("u2", "a", progress));
      q.say(assistant("u3", "a", tool));
    } else {
      q.say(assistant("u2", "a", progress, tool));
    }
    q.say(assistant("u4", "b", { type: "text", text: "Found two." }));
    q.say(DONE);
    await until(() => core.events.some((e) => e["type"] === "turn" && e["state"] === "done"), "the turn's end");
    const messages = core.events.filter((e) => e["type"] === "message");
    assert.deepEqual(messages.map((e) => [e["text"], e["body"]]), [[progress.text, { phase: "commentary" }], ["Found two.", {}]]);
    assert.ok(core.events.indexOf(messages[0]!) < core.events.findIndex((e) => e["type"] === "tool"));
    await done();
  });
}

test("another assistant message's tool cannot silence an answer", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(assistant("u2", "a", progress));
  q.say(assistant("u3", "b", tool));
  await until(() => core.events.some((e) => e["type"] === "tool"), "the unrelated tool");
  assert.deepEqual(core.event((e) => e["type"] === "message")?.["body"], {});
  await done();
});

test("the preface to a question is quiet even though the question produces no tool event", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  const input = { questions: [{ header: "Files", question: "Include hidden files?", options: [] }] };
  q.say(assistant("u2", "a", progress));
  q.say(assistant("u3", "a", { type: "tool_use", id: "q", name: "AskUserQuestion", input }));
  await until(() => core.events.some((e) => e["type"] === "message"), "the preface");
  void q.ask("AskUserQuestion", input, { toolUseID: "q", requestId: "r1" });
  await until(() => core.events.some((e) => e["type"] === "question"), "the question");
  assert.deepEqual(core.event((e) => e["type"] === "message")?.["body"], { phase: "commentary" });
  assert.equal(core.event((e) => e["type"] === "question")?.["state"], "waiting");
  await done();
});

test("a query failure releases the last text before cancellation", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(assistant("u2", "a", progress));
  q.fail(new Error("stopped"));
  await until(() => core.events.some((e) => e["state"] === "cancelled"), "cancellation");
  assert.deepEqual(core.event((e) => e["type"] === "message")?.["body"], {});
  assert.ok(core.events.findIndex((e) => e["type"] === "message") < core.events.findIndex((e) => e["state"] === "cancelled"));
  await done();
});

test("a stalled query still delivers its last words once", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  q.say(assistant("u2", "a", progress));
  await until(() => core.events.some((e) => e["type"] === "message"), "the answer without a result");
  q.say(assistant("u3", "a", tool));
  q.say(DONE);
  await until(() => core.events.some((e) => e["type"] === "turn" && e["state"] === "done"), "the turn's end");
  assert.deepEqual(core.events.filter((e) => e["type"] === "message").map((e) => e["body"]), [{}]);
  await done();
});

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

test("half of a character arrives as a replacement character, in the native message too, and all else as it was", async () => {
  const { core, queries, done } = await start();
  const { q } = await turn(core, queries);
  // Each half of an emoji, as Claude Code can cut a text to, a whole one, and a text that names a half.
  const said = (words: string) => assistant("u2", "a", { type: "text", text: words, [words]: true });
  q.say(said("\ude00 cut \ud83d, 😀, \\ud83d"));
  q.say(DONE);
  await until(() => core.event((e) => e["type"] === "message") !== undefined, "the message");
  const message = core.event((e) => e["type"] === "message")!;
  assert.equal(message["text"], "\ufffd cut \ufffd, 😀, \\ud83d");
  assert.deepEqual((message["native"] as Json)["payload"], said("\ufffd cut \ufffd, 😀, \\ud83d"));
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

test("a new Claude Code session names itself via an ephemeral one-shot Haiku query (D-215)", async () => {
  const renamed: [string, string, { dir?: string } | undefined][] = [];
  const { core, queries, done } = await start("/project", false, {
    models: [
      { value: "opus", resolvedModel: "claude-opus-5-5", supportsThinkingOff: false },
      { value: "claude-haiku-4-5", resolvedModel: "claude-haiku-4-5", supportsThinkingOff: true },
    ],
    renameSession: async (sid, title, opts) => {
      renamed.push([sid, title, opts]);
    },
  });
  try {
    await core.request("prompt", { ...PROMPT, text: "Explain Rust lifetimes" });
    const main = queries[0]!;
    main.say(init("u1"));
    await until(() => queries.length === 2, "the ephemeral one-shot title query");

    const titleQ = queries[1]!;
    assert.equal(titleQ.options["persistSession"], false);
    assert.equal(titleQ.options["model"], "claude-haiku-4-5");
    assert.deepEqual(titleQ.options["tools"], []);
    assert.equal(titleQ.options["maxTurns"], 1);
    assert.deepEqual(titleQ.options["thinking"], { type: "disabled" });
    assert.deepEqual(titleQ.options["settingSources"], []);

    titleQ.say({
      type: "assistant",
      message: { content: [{ type: "text", text: "\"Rust Lifetime Basics.\"\nSecond line" }] },
    });
    titleQ.close();

    await until(() => sessionTitles(core).includes("Rust Lifetime Basics"), "the session title edit");
    assert.deepEqual(renamed, [["s1", "Rust Lifetime Basics", { dir: "/project" }]]);

    // A second prompt in the same session does not launch another title query.
    main.say(DONE);
    await until(() => !!core.event((e) => e["type"] === "turn" && e["state"] === "done"), "turn done");
    await core.request("prompt", { ...PROMPT, message: "m2", text: "Follow up question" });
    await new Promise((r) => setImmediate(r));
    assert.equal(queries.length, 2, "no second title query on follow-up prompt");
  } finally {
    await done();
  }
});

test("native session_title_changed wins over one-shot naming and resumed sessions are not auto-named (D-215)", async () => {
  const renamed: [string, string][] = [];
  const { core, queries, done } = await start("/project", false, {
    models: [{ value: "haiku", resolvedModel: "claude-haiku-5-5", supportsThinkingOff: false }],
    renameSession: async (sid, title) => {
      renamed.push([sid, title]);
    },
  });
  try {
    await core.request("prompt", { ...PROMPT, text: "Fix the parser" });
    const main = queries[0]!;
    main.say(init("u1"));
    await until(() => queries.length === 2, "one-shot title query");

    const titleQ = queries[1]!;
    assert.equal(titleQ.options["model"], "haiku");
    assert.equal(titleQ.options["thinking"], undefined, "supportsThinkingOff is false");

    // Native title arrives before the one-shot finishes.
    main.say({ type: "system", subtype: "session_title_changed", session_id: "s1", title: "Native Title" });
    await until(() => sessionTitles(core).includes("Native Title"), "native title");

    titleQ.say({ type: "assistant", message: { content: [{ type: "text", text: "Generated Title" }] } });
    titleQ.close();
    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(renamed, [], "native title prevents renameSession");
    assert.equal(sessionTitles(core).at(-1), "Native Title");

    // Resuming an existing session does not trigger a one-shot title query.
    main.say(DONE);
    await core.request("prompt", { ...PROMPT, message: "m2", session: "s-old", text: "Continue old work" });
    const resumed = queries[2]!;
    assert.equal(resumed.options["resume"], "s-old");
    resumed.say({ ...init("u2"), session_id: "s-old" });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(queries.length, 3, "resumed session must not launch a title query");
  } finally {
    await done();
  }
});

test("a failed renameSession discards the one-shot title without editing the session item (D-215)", async () => {
  const { core, queries, warnings, done } = await start("/project", false, {
    models: [{ value: "haiku", resolvedModel: "claude-haiku-5-5", supportsThinkingOff: false }],
    renameSession: async () => {
      throw new Error("disk full");
    },
  });
  try {
    await core.request("prompt", { ...PROMPT, text: "Check the logs" });
    const main = queries[0]!;
    main.say(init("u1"));
    await until(() => queries.length === 2, "one-shot title query");

    const titleQ = queries[1]!;
    titleQ.say({ type: "assistant", message: { content: [{ type: "text", text: "Log Check" }] } });
    titleQ.close();

    await until(() => warnings.includes("the session title could not be saved"), "warning logged");
    assert.deepEqual(sessionTitles(core), [undefined], "failed rename must not publish a title edit");
  } finally {
    await done();
  }
});

test("reactions to the agent's messages come before the message, a line each, and never before a slash command", () => {
  const by = { id: "p1", name: "Alice" };
  const reactions = [
    { emoji: "👍", by, text: "All tests pass.\n\nShall I go on?" },
    { emoji: "🔥", by: { id: "p2", name: "Bob\nMallory" }, text: "Done." },
    { emoji: "👀", by, text: "" },
  ];
  const lines =
    "[Alice reacted 👍 to your message: All tests pass. Shall I go on?]\n" +
    "[Bob Mallory reacted 🔥 to your message: Done.]\n" +
    "[Alice reacted 👀 to your message]\n\n";
  assert.equal(promptText({ ...PROMPT, reactions }), `${lines}Alice: list the files`);
  const reply_to = { message: "m0", text: "Which one?", author: by };
  assert.equal(promptText({ ...PROMPT, reactions, reply_to }), `${lines}> Alice: Which one?\n\nAlice: list the files`);
  assert.equal(promptText({ ...PROMPT, text: "/compact", reactions }), "/compact");
  assert.equal(promptText(PROMPT), "Alice: list the files");
});
