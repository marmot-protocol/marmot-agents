// The transport, run against a fake OpenClaw in place of the plugin SDK's runtime, and once against a fake
// core on a real Unix socket: no network and no OpenClaw. The calls the fake makes have the shapes the
// recordings in fixtures/recordings/openclaw hold. Every value here is made up.

import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { homedir } from "node:os";
import { CAPABILITIES, Connector, type ConnectorOptions, type Port, type RunInput } from "../src/connector.ts";
import type { CoreEvent } from "../src/event.ts";
import { OWNER } from "../src/scope.ts";
import { fitEvent } from "../src/fit.ts";
import { CoreConnection, MAX_MESSAGE, notificationSize, Refusal } from "../src/socket.ts";
import { coreRequests, eventMessageProblems, eventProblems, problems, tracked, unknownReads } from "./protocol.ts";

type Json = Record<string, unknown>;
type Callback = (...args: unknown[]) => unknown;

const KEY = "agent:main:marmot:group:c-1";
/** The session of a webhook's run, which is named like a job's. OpenClaw marks it, and its scheduler knows no such job. */
const WEBHOOK = "agent:main:cron:webhook-1";

/** One run of `inbound.run`, driven by the test. */
class FakeRun {
  readonly input: RunInput;
  private finish!: (value: unknown) => void;
  private fail!: (e: Error) => void;
  readonly done: Promise<unknown>;
  constructor(input: RunInput) {
    this.input = input;
    this.done = new Promise((resolve, reject) => {
      this.finish = resolve;
      this.fail = reject;
    });
  }
  /** OpenClaw calls one of the run's progress callbacks. */
  on(name: string, ...args: unknown[]): unknown {
    return (this.input.replyOptions[name] as Callback)(...args);
  }
  deliver(payload: Json, info: Json): unknown {
    return (this.input.dispatcherOptions["deliver"] as Callback)(payload, info);
  }
  /** A turn, as OpenClaw starts one. */
  start(runId: string): void {
    this.on("onModelSelected", { provider: "p", model: "m", thinkLevel: "low" });
    this.on("onPreparedAgentRunStart", { runId, transcriptStart: { sessionKey: this.input.route["sessionKey"], sessionId: "s-1" } });
  }
  end(result: Json = { admission: "dispatch", dispatched: true }): void {
    this.finish(result);
  }
  crash(): void {
    this.fail(new Error("gone"));
  }
}

class FakeOpenClaw implements Port {
  readonly runs: FakeRun[] = [];
  readonly approvals: Json[] = [];
  readonly questions: Json[] = [];
  /** What `mayApprove` said while each approval was being resolved. */
  readonly authorized: unknown[] = [];
  readonly ingresses: Json[] = [];
  readonly contexts: Json[] = [];
  connector!: Connector;
  admission = "dispatch";
  /** Thrown by the next press, as the gateway throws "approval not found". */
  pressFails: Error | null = null;
  /** Holds the next press until it resolves, as a slow gateway does. */
  pressWait: Promise<unknown> | null = null;
  async route(peer: { kind: "group"; id: string }): Promise<Json> {
    return { agentId: "main", accountId: "default", sessionKey: `agent:main:marmot:group:${peer.id}` };
  }
  async ingress(params: Json): Promise<Json> {
    this.ingresses.push(params);
    return { ingress: { admission: this.admission, decision: "allow", reasonCode: "activation_allowed" }, commandAccess: { authorized: true } };
  }
  /** Holds the next message before its context is built, until it resolves. */
  contextWait: Promise<unknown> | null = null;
  async context(params: Json): Promise<unknown> {
    this.contexts.push(params);
    const wait = this.contextWait;
    this.contextWait = null;
    if (wait !== null) await wait;
    return { Body: params["message"] };
  }
  stageMedia: Port["stageMedia"] = async (att) => ({
    path: `/state/.openclaw/media/inbound/${att.name}`,
    contentType: att.mediaType,
  });
  async run(input: RunInput): Promise<unknown> {
    const run = new FakeRun(input);
    this.runs.push(run);
    return run.done;
  }
  private async pressed(): Promise<void> {
    const fails = this.pressFails;
    this.pressFails = null;
    const wait = this.pressWait;
    this.pressWait = null;
    if (wait !== null) await wait;
    if (fails !== null) throw fails;
  }
  async resolveApproval(params: Json): Promise<unknown> {
    this.approvals.push(params);
    await this.pressed();
    this.authorized.push(this.connector.mayApprove(params["senderId"]).authorized);
    return { applied: true, approval: { id: params["approvalId"], status: "resolved", decision: params["decision"] } };
  }
  /** The questions that wait, each with what tells the plugin that it is over. */
  private readonly waiting = new Map<unknown, (status: string) => void>();
  onQuestionOver(id: string, tell: (status: string) => void): void {
    this.waiting.set(id, tell);
  }
  /** A question is over, however it ended. OpenClaw takes no answer to it any more. */
  questionOver(id: unknown, status: string): void {
    const tell = this.waiting.get(id);
    this.waiting.delete(id);
    tell?.(status);
  }
  /** OpenClaw says that the question is over before it gives back what came of the answer. That names it as the agent did. */
  async resolveQuestion(params: Json): Promise<unknown> {
    this.questions.push(params);
    await this.pressed();
    const { questionId, optionValue } = params;
    if (!this.waiting.has(questionId)) return { status: "already-terminal", reason: "already-terminal" };
    this.questionOver(questionId, `Answered: ${optionValue}`);
    await tick();
    return { status: "answered", questionId: "colour", optionValue };
  }
  /** The stored session entry, as the last command left it. */
  entry: Json = { sessionId: "s-1" };
  async sessionEntry({ sessionKey }: Json): Promise<unknown> {
    return sessionKey === WEBHOOK ? { sessionId: "s-2", hookExternalContentSource: "webhook" } : this.entry;
  }
  /** The session each scheduled job was made in. Its operator made the first in none. */
  readonly jobs: Record<string, string> = { "job-1": "", "job-2": KEY, "job-old": "agent:main:marmot:group:0b7f" };
  async jobMaker(job: string): Promise<string | undefined> {
    return this.jobs[job];
  }
  forbidden(reason: string): Error {
    return Object.assign(new Error(reason), { forbidden: true });
  }
  hasControlCommand(text: string): boolean {
    return text.startsWith("/");
  }
  mayHoldCommand(text: string): boolean {
    return /(?:^|\s)[/!][a-z]/i.test(text);
  }
  startsSession(text: string): boolean {
    return /^(@Pip )?\/(new|reset)(\s|$)/i.test(text);
  }
  stops(text: string): boolean {
    return /^(@Pip )?\/?stop$/.test(text);
  }
  /** The levels to think at depend on the session's model. */
  async commands(): Promise<unknown> {
    const choices = this.entry["modelOverride"] === "m2" ? ["off", "ultra"] : ["off", "low", "high"];
    return [
      { key: "think", description: "Set the thinking level.", textAliases: ["/think"], args: [{ name: "level", choices }] },
      { key: "new", description: "Start a new session.", textAliases: ["/new"] },
    ];
  }
  async models(): Promise<unknown> {
    return { byProvider: { p: ["m", "m2"] }, providers: ["p"], resolvedDefault: { provider: "p", model: "m" } };
  }
  last(): FakeRun {
    return this.runs.at(-1)!;
  }
  /** Tells the plugin that a session is over, as OpenClaw does before it answers the command that ended it. */
  ends(reason: string | undefined, sessionKey = KEY, more: Json = {}): void {
    this.connector.sessionEnded({ sessionId: "s-1", sessionKey, messageCount: 0, reason, nextSessionId: "s-1", ...more }, { sessionId: "s-1", sessionKey, agentId: "main" });
  }
}

/** What `inbound.run` gives back for a message OpenClaw answered, or for one it dropped: it does not say why. */
function result(answered: boolean): Json {
  const counts = { tool: 0, block: 0, final: answered ? 1 : 0 };
  return { admission: { kind: "dispatch" }, dispatched: true, dispatchResult: { queuedFinal: answered, counts, settledReceipt: { anyVisibleDelivered: answered } } };
}

/**
 * OpenClaw as its gateway takes what is typed in a session (`docs/reference/openclaw-messages.md`, "A new session"): one
 * message at a time, in order, and the rest wait. A command that starts a new session drops all that waits once its turn
 * comes. A Stop comes at once, ends the turn that runs, and drops all that waits. A dropped message ends with no word.
 * "a long turn" goes on until `finish`; every other message is answered as soon as its turn comes, and `/model` sets it.
 */
class BusyOpenClaw extends FakeOpenClaw {
  /** The message each session is at, and those that wait behind it. */
  private readonly lines = new Map<unknown, FakeRun[]>();
  override async run(input: RunInput): Promise<unknown> {
    const run = new FakeRun(input);
    this.runs.push(run);
    const session = input.route["sessionKey"];
    const line = this.lines.get(session) ?? [];
    this.lines.set(session, line);
    if (this.stops(input.text)) {
      for (const dropped of line.splice(0)) dropped.end(result(false));
      this.reply(run, "Agent was aborted.");
    } else if (line.push(run) === 1) void this.take(line);
    return run.done;
  }
  /** The long turn a session is at ends. */
  finish(session = KEY): void {
    const line = this.lines.get(session)!;
    this.answer(line[0]!);
    line.shift();
    void this.take(line);
  }
  private async take(line: FakeRun[]): Promise<void> {
    for (let run = line[0]; run !== undefined; run = line[0]) {
      const { text, messageId } = run.input;
      if (this.startsSession(text)) {
        const dropped = line.splice(1);
        await tick();
        this.ends("new", String(run.input.route["sessionKey"]));
        this.reply(run, "New session started.", { isStatusNotice: true });
        for (const other of dropped) other.end(result(false));
      } else if (text.startsWith("/")) {
        const [, providerOverride, modelOverride] = /^\/model (\w+)\/(\w+)$/.exec(text) ?? [];
        if (modelOverride !== undefined) this.entry = { ...this.entry, providerOverride, modelOverride };
        this.reply(run, `${text} is done.`);
      } else {
        run.start(`turn-${messageId}`);
        if (text === "a long turn") return;
        this.answer(run);
      }
      line.shift();
    }
  }
  private answer(run: FakeRun): void {
    run.deliver({ text: `answer to ${run.input.text}` }, { kind: "final", assistantMessageIndex: 0 });
    run.on("onAgentRunTerminalOutcome", "completed");
    run.end(result(true));
  }
  private reply(run: FakeRun, text: string, more: Json = {}): void {
    run.deliver({ text, ...more }, { kind: "final" });
    run.end(result(true));
  }
}

/**
 * What was not as the core's types say (`fixtures/socket`): a request the tests served as the core's, an
 * event the plugin sent, or a line on a fake core's socket. Every test ends by finding it empty.
 */
const invalid: string[] = [];
afterEach(() => {
  assert.deepEqual(invalid.splice(0), [], "every message either way is as the core's types say");
});

function check(def: "FromCore" | "FromConnector", m: unknown, what: string): void {
  const event = def === "FromConnector" && (m as Json)["method"] === "event";
  const found = event ? eventMessageProblems(m as Json) : problems(def, m);
  for (const p of found) invalid.push(`${what}: ${p}`);
}

/** A line a fake core writes, checked as the core's. */
function line(m: Json): string {
  check("FromCore", m, "from the core");
  return JSON.stringify(m) + "\n";
}

function setUp<T extends FakeOpenClaw = FakeOpenClaw>(
  generations: [string, number][] = [],
  more: Partial<ConnectorOptions> = {},
  openclaw: T = new FakeOpenClaw() as T,
) {
  const events: CoreEvent[] = [];
  const saved: [string, number][][] = [];
  const connector = new Connector({
    port: openclaw,
    channel: "marmot",
    accountId: "default",
    version: "2026.11.5",
    boot: "b0",
    generations,
    saveGenerations: (g) => saved.push(g),
    send: (e) => {
      for (const p of eventProblems(e)) invalid.push(`an event: ${p}`);
      events.push(e);
      return true;
    },
    ...more,
  });
  // What the tests serve as the core's requests is checked as the core's.
  const serve = connector.serve.bind(connector);
  connector.serve = (method, params) => {
    check("FromCore", { jsonrpc: "2.0", id: 1, method, params }, `a ${method} as the core's`);
    return serve(method, params);
  };
  openclaw.connector = connector;
  return { openclaw, events, connector, saved };
}

const alice = { id: "u-1", name: "Alice" };
const chat = { id: "c-1", group: true, name: "Family" };

function prompt(message: string, text: string): Json {
  return { message, text, chat, sender: alice, attachments: [] };
}

async function tick(): Promise<void> {
  await new Promise((r) => setTimeout(r, 0));
}

async function refused(p: Promise<void>, reason: string): Promise<void> {
  await assert.rejects(p, (e: unknown) => e instanceof Refusal && e.reason === reason);
}

test("a prompt reaches OpenClaw with an open policy, as a group, and its turn names it", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const [ingress] = openclaw.ingresses;
  // The core decided who may prompt: OpenClaw lets in what it sends (Q-22, provisional).
  assert.equal(ingress!["dmPolicy"], "open");
  assert.equal(ingress!["groupPolicy"], "open");
  assert.deepEqual(ingress!["groupAllowFrom"], ["*"]);
  assert.deepEqual(openclaw.contexts[0]!["sender"], alice);
  assert.deepEqual(openclaw.contexts[0]!["conversation"], { kind: "group", id: "c-1", label: "Family" });
  const run = openclaw.last();
  assert.equal(run.input.text, "hello");
  run.start("r-1");
  run.deliver({ text: "Hi Alice" }, { kind: "block", assistantMessageIndex: 0 });
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();
  assert.deepEqual(
    events.map((e) => [e.type, e.state]),
    [["session", "running"], ["turn", "running"], ["message", "done"], ["turn", "done"]],
  );
  assert.deepEqual(events[1]!.prompts, ["m-1"]);
  for (const e of events) {
    assert.equal(e.chat, "c-1");
    assert.ok(!("harness" in e) && !("seq" in e));
  }
  // An id made up from a count carries this start's mark, so a restart never uses it again.
  assert.match(events[2]!.item, /^message:b0\.1\.\d+$/);
  // The first session item carries OpenClaw's commands, and the choices of the model and the thinking level.
  const first = events[0]!.body;
  assert.equal(first["harness_version"], "2026.11.5");
  assert.deepEqual((first["commands"] as Json[]).map((c) => c["name"]), ["/think", "/new"]);
  const options = new Map((first["settings"] as Json[]).map((s) => [s["id"], s["options"]]));
  assert.deepEqual(options.get("model"), ["p/m", "p/m2"]);
  assert.deepEqual(options.get("think"), ["off", "low", "high"]);
});

test("the owner has one id that never changes in their own two-person chat, and nobody has it anywhere else", async () => {
  const { openclaw, connector } = setUp();
  const id = async (more: Json): Promise<unknown> => {
    await connector.serve("prompt", { ...prompt(`m-${openclaw.runs.length}`, "hello"), ...more });
    const { sender } = openclaw.contexts.at(-1) as { sender: Json };
    assert.deepEqual(openclaw.ingresses.at(-1)!["subject"], { stableId: sender["id"] });
    return sender["id"];
  };
  const own = { chat: { ...chat, group: false }, owners_chat: true, from_owner: true };
  assert.equal(await id(own), OWNER);
  // The core says nothing once somebody has joined, and an older core never does.
  assert.equal(await id({}), "u-1");
  // It takes both marks. One release candidate of the core sends the first alone: whose chat it is now, and not who
  // wrote, who may have left it since.
  for (const mark of ["owners_chat", "from_owner"]) assert.equal(await id({ ...own, [mark]: undefined }), "u-1", mark);
  // A name is anybody's to choose.
  assert.equal(await id({ chat: { ...chat, id: "c-2" }, sender: { id: "u-2", name: OWNER } }), "u-2");
  assert.equal(await id(own), OWNER);
});

test("only the runs that answer the owner's messages in their own two-person chat are theirs, until somebody else writes", async () => {
  const { openclaw, connector } = setUp();
  const own = { chat: { ...chat, group: false }, owners_chat: true, from_owner: true };
  const write = async (more: Json): Promise<FakeRun> => {
    await connector.serve("prompt", { ...prompt(`m-${openclaw.runs.length}`, "hello"), ...more });
    return openclaw.last();
  };
  const theirs = (): string[] | null => {
    const runs = connector.owners("c-1");
    return runs && [...runs.keys()];
  };
  assert.equal(theirs(), null, "nothing is known of a chat before its first message");
  const first = await write(own);
  first.start("r-1");
  // The owner writes again while the first answer is under way.
  const second = await write(own);
  second.start("r-2");
  assert.deepEqual(theirs(), ["r-1", "r-2"]);
  // OpenClaw starts later runs with a message's callbacks too, such as the next turn towards a goal, whoever set that.
  first.start("r-goal");
  first.end();
  const failed = await write(own);
  failed.end();
  await settle();
  for (const over of [first, failed]) over.start("r-goal");
  // Nor is it an answer when OpenClaw does not name the run, or when the plugin typed the message.
  (await write(own)).on("onPreparedAgentRunStart", {});
  await connector.serve("control", { request: "r-1", by: alice, action: { type: "new_session", chat } });
  openclaw.last().start("r-control");
  assert.deepEqual(theirs(), ["r-2"]);
  // What is written next waits until the new session has started (D-229).
  openclaw.last().end();
  await settle();

  const waits = await write(own);
  const somebodys = await write({ sender: { id: "u-2", name: "Bob" } });
  assert.equal(theirs(), null);
  // They leave. What ran, waited or was theirs does not count once the owner writes again.
  const next = await write(own);
  waits.start("r-3");
  somebodys.start("r-4");
  next.start("r-5");
  assert.deepEqual(theirs(), ["r-5"]);
  for (const mark of ["owners_chat", "from_owner"]) {
    (await write({ ...own, [mark]: undefined })).start("r-6");
    assert.equal(theirs(), null, `without ${mark}`);
  }
});

test("an answer to the owner says whether the chat had an active goal when it started, and nothing else asks", async () => {
  const { openclaw, connector } = setUp();
  const own = { chat: { ...chat, group: false }, owners_chat: true, from_owner: true };
  const write = async (more: Json): Promise<FakeRun> => {
    await connector.serve("prompt", { ...prompt(`m-${openclaw.runs.length}`, "hello"), ...more });
    return openclaw.last();
  };
  let goal: Json | undefined;
  const asked: unknown[] = [];
  openclaw.sessionEntry = async (params?: unknown) => {
    asked.push(params);
    return { goal };
  };
  const alone: unknown[] = [];
  for (const status of [undefined, "active", "paused", "blocked", "budget_limited", "usage_limited", "complete"]) {
    goal = status === undefined ? undefined : { status };
    const run = await write(own);
    run.start("r-1");
    // The agent marks it as done in this answer, or somebody sets one: that is for the next.
    goal = { status: status === "active" ? "complete" : "active" };
    alone.push(await connector.owners("c-1")!.get("r-1"));
    run.start("r-goal");
    run.end();
    await settle();
  }
  assert.deepEqual(alone, [true, false, true, true, true, true, true]);
  assert.deepEqual(asked, Array(7).fill({ agentId: "main", sessionKey: KEY }));

  openclaw.sessionEntry = async () => {
    asked.push("failed");
    throw new Error("the store is busy");
  };
  (await write(own)).start("r-2");
  assert.equal(await connector.owners("c-1")!.get("r-2"), false, "a goal that cannot be read may be there");

  asked.length = 0;
  (await write(own)).on("onPreparedAgentRunStart", {});
  (await write({ sender: { id: "u-2", name: "Bob" } })).start("r-3");
  await connector.serve("control", { request: "r-1", by: alice, action: { type: "new_session", chat } });
  openclaw.last().start("r-control");
  assert.deepEqual(asked, []);
});

test("a message OpenClaw does not let in is refused, and no later turn claims it", async () => {
  const { openclaw, events, connector } = setUp();
  openclaw.admission = "drop";
  await refused(connector.serve("prompt", prompt("m-1", "hello")), "failed");
  assert.equal(openclaw.runs.length, 0);
  openclaw.admission = "dispatch";
  // A turn started outside the run of a person's message, here by a typed /new, responds to none.
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "new_session", chat } });
  openclaw.last().start("r-1");
  const turn = events.find((e) => e.type === "turn")!;
  assert.equal(turn.prompts, undefined);
});

test("an approval is answered through OpenClaw's gateway, for the core's approver only", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "run it"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onItemEvent", { toolCallId: "t-1", phase: "start", name: "exec", status: "running", commandBearing: true });
  run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "touch x" } });
  const request = { id: "ap-1", request: { command: "touch x", toolCallId: "t-1", allowedDecisions: ["allow-once", "allow-always", "deny"] } };
  connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "c-1" } }, null);
  // OpenClaw then sends what it rendered through the channel, naming no session. It is the same approval.
  const execApproval = { approvalId: "ap-1", approvalKind: "exec", allowedDecisions: request.request.allowedDecisions, state: "pending" };
  await connector.outbound("message.send.payload", { to: "c-1", payload: { text: "Exec approval required", channelData: { execApproval } } }, () => ({ receipt: {} }));
  assert.deepEqual(events.filter((e) => ["approval", "message"].includes(e.type)).map((e) => e.type), ["approval"]);
  const asked = events.find((e) => e.type === "approval")!;
  assert.equal(asked.state, "waiting");
  assert.equal(asked.text, "touch x");
  // Nobody may approve through OpenClaw on their own.
  assert.equal(connector.mayApprove("u-1").authorized, false);
  await connector.serve("answer", { request: "r-9", item: asked.item, by: alice, given: { choice: "c0" } });
  assert.deepEqual(openclaw.approvals, [
    { approvalId: "ap-1", decision: "allow-once", approvalKind: "exec", channel: "marmot", accountId: "default", senderId: "u-1" },
  ]);
  assert.deepEqual(openclaw.authorized, [true]);
  assert.equal(connector.mayApprove("u-1").authorized, false);
  const done = events.filter((e) => e.item === asked.item).at(-1)!;
  assert.equal(done.state, "done");
  assert.deepEqual(done.settles, ["r-9"]);
  await refused(connector.serve("answer", { request: "r-10", item: asked.item, by: alice, given: { choice: "c0" } }), "already_answered");
  await refused(connector.serve("answer", { request: "r-11", item: "approval:nope", by: alice, given: { choice: "c0" } }), "unknown_item");
});

test("an approval whose press fails waits for another answer", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "run it"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onItemEvent", { toolCallId: "t-1", phase: "start", name: "exec", status: "running", commandBearing: true });
  run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "touch x" } });
  const request = { id: "ap-1", request: { command: "touch x", toolCallId: "t-1", allowedDecisions: ["allow-once", "allow-always", "deny"] } };
  connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "c-1" } }, null);
  const asked = events.find((e) => e.type === "approval")!;
  // The gateway throws, as it does in the recording approval_press_unclaimed.
  openclaw.pressFails = new Error("approval not found");
  await refused(connector.serve("answer", { request: "r-9", item: asked.item, by: alice, given: { choice: "c0" } }), "failed");
  assert.equal(events.filter((e) => e.item === asked.item).at(-1)!.state, "waiting");
  await connector.serve("answer", { request: "r-10", item: asked.item, by: alice, given: { choice: "c2" } });
  assert.equal(openclaw.approvals.length, 2);
  const done = events.filter((e) => e.item === asked.item).at(-1)!;
  assert.deepEqual([done.state, done.settles], ["declined", ["r-10"]]);
  assert.ok(!events.some((e) => e.settles?.includes("r-9")), "the core settles a refused request");
  await refused(connector.serve("answer", { request: "r-11", item: asked.item, by: alice, given: { choice: "c0" } }), "already_answered");
});

test("a turn that ends while a press is in flight does not settle it; the press's refusal does", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "run it"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onItemEvent", { toolCallId: "t-1", phase: "start", name: "exec", status: "running", commandBearing: true });
  run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "touch x" } });
  const request = { id: "ap-1", request: { command: "touch x", toolCallId: "t-1", allowedDecisions: ["allow-once", "allow-always", "deny"] } };
  connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "c-1" } }, null);
  const asked = events.find((e) => e.type === "approval")!;
  let release!: () => void;
  openclaw.pressWait = new Promise<void>((r) => (release = r));
  openclaw.pressFails = new Error("approval not found");
  const pressed = connector.serve("answer", { request: "r-9", item: asked.item, by: alice, given: { choice: "c0" } });
  await tick();
  // The turn is stopped while the press is in flight: the approval ends, and not by this answer.
  run.crash();
  await settle();
  const ended = events.filter((e) => e.item === asked.item).at(-1)!;
  assert.notEqual(ended.state, "waiting");
  release();
  await refused(pressed, "failed");
  assert.ok(!events.some((e) => e.settles?.includes("r-9")), "only the refusal settles the press");
});

test("a typed /approve, which the core checked, lets its sender approve while it runs", async () => {
  for (const [id, more] of [["u-1", {}], [OWNER, { owners_chat: true, from_owner: true }]] as const) {
    const { openclaw, connector } = setUp();
    await connector.serve("prompt", { ...prompt("m-1", "/approve ap-1 allow-once"), ...more });
    for (const asked of ["u-1", OWNER, "u-2"]) assert.equal(connector.mayApprove(asked).authorized, asked === id, asked);
    openclaw.last().end();
    await tick();
    assert.equal(connector.mayApprove(id).authorized, false);
  }
});

test("an interrupt is /stop from the person who sent it, settled by the end of the turn", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "sleep"));
  const run = openclaw.last();
  run.start("r-1");
  const turn = events.find((e) => e.type === "turn")!.turn!;
  await connector.serve("control", { request: "r-5", by: alice, action: { type: "interrupt", turn } });
  const stop = openclaw.last();
  assert.equal(stop.input.text, "/stop");
  assert.deepEqual(openclaw.contexts.at(-1)!["sender"], alice);
  // OpenClaw is through with the stopped run first, and then answers the /stop.
  run.end(result(false));
  await settle();
  stop.deliver({ text: "Agent was aborted." }, { kind: "final" });
  const [notice, end] = events.slice(-2) as [CoreEvent, CoreEvent];
  assert.deepEqual([notice.title, notice.turn], ["Stopped", turn]);
  assert.deepEqual([end.type, end.state, end.settles], ["turn", "cancelled", ["r-5"]]);
  // It shows OpenClaw's reply to /stop, which it carries: an end the plugin made up would show no
  // effect, and could settle nothing (D-059).
  assert.equal((end as unknown as { native?: { kind: string } }).native?.kind, "deliver [final, reply to /stop]");
  await refused(connector.serve("control", { request: "r-6", by: alice, action: { type: "interrupt", turn } }), "nothing_to_do");
});

test("what OpenClaw answers to a Stop in plain words is a notice, in the turn that it ended or in none", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  for (const [message, typed] of [["m-2", "stop"], ["m-3", "@Pip stop"]] as const) {
    await connector.serve("prompt", prompt(message, typed));
    // The run that the first one stops is over before OpenClaw answers. Nothing runs when the second comes.
    run.end(result(false));
    await settle();
    openclaw.last().deliver({ text: "Agent was aborted." }, { kind: "final" });
    openclaw.last().end(result(true));
    await settle();
  }
  assert.deepEqual(
    events.slice(2).map((e) => [e.type, e.state, e.title, e.turn]),
    [["notice", "done", "Stopped", "r-1"], ["turn", "cancelled", "Interrupted", "r-1"], ["notice", "done", "Stopped", undefined]],
  );
});

test("a new session is /new, settled by the session's end, and its count outlives a restart", async () => {
  const { openclaw, events, connector, saved } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();
  // Where OpenClaw has nothing to end, it only answers.
  await connector.serve("control", { request: "r-6", by: alice, action: { type: "new_session", chat } });
  openclaw.last().deliver({ text: "New session started.", isStatusNotice: true }, { kind: "final" });
  openclaw.last().end();
  await settle();
  assert.deepEqual(settled(events), [["r-6", "notice"]]);
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "new_session", chat } });
  const typed = openclaw.last();
  assert.equal(typed.input.text, "/new");
  openclaw.ends("new");
  typed.deliver({ text: "New session started.", isStatusNotice: true }, { kind: "final" });
  const ended = events.find((e) => e.type === "session" && e.state === "done")!;
  assert.equal(ended.session, KEY);
  assert.deepEqual(ended.settles, ["r-7"]);
  assert.deepEqual(saved.at(-1), [[KEY, 2]]);

  // The plugin starts again, with the count it saved: the next turn is in the new session.
  const again = setUp(saved.at(-1));
  await again.connector.serve("prompt", prompt("m-2", "hello again"));
  again.openclaw.last().start("r-2");
  assert.equal(again.events.find((e) => e.type === "turn")!.session, `${KEY}#2`);
});

test("a chat's session count never goes down when another chat is active, so a restart brings back no old name", async () => {
  const other = { id: "c-2", group: true, name: "Work" };
  // The chat used /new once before the plugin started. Both chats are active.
  const { openclaw, connector, saved } = setUp([[KEY, 2]]);
  await connector.serve("prompt", { ...prompt("m-1", "hello"), chat: other });
  await connector.serve("prompt", prompt("m-2", "hello"));
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "new_session", chat } });
  openclaw.ends("new");
  await connector.serve("prompt", { ...prompt("m-3", "hello again"), chat: other });
  assert.deepEqual(saved.at(-1), [[KEY, 3], ["agent:main:marmot:group:c-2", 1]]);

  const again = setUp(saved.at(-1));
  await again.connector.serve("prompt", prompt("m-4", "hello again"));
  again.openclaw.last().start("r-1");
  assert.equal(again.events.find((e) => e.type === "turn")!.session, `${KEY}#3`);
});

test("a new session's number is saved before the core hears of the session", async () => {
  let heard: boolean | null = null;
  const { openclaw, events, connector } = setUp([], {
    saveGenerations: () => {
      heard = events.some((e) => e.session === `${KEY}#2`);
    },
  });
  await connector.serve("prompt", prompt("m-1", "hello"));
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "new_session", chat } });
  openclaw.ends("new");
  assert.equal(heard, false);
  assert.ok(events.some((e) => e.session === `${KEY}#2`));
});

/** Each session's start and end, as the chats see them. */
function sessions(events: CoreEvent[]): string[] {
  return [...new Set(events.filter((e) => e.type === "session").map((e) => `${e.chat} ${e.session} ${e.state}`))];
}

for (const [reason, more, over] of [
  ["new", {}, true],
  ["reset", {}, true],
  ["idle", {}, true],
  ["daily", {}, true],
  ["deleted", { nextSessionId: undefined }, true],
  ["unknown", {}, true],
  [undefined, {}, true],
  ["compaction", {}, false],
  ["shutdown", {}, false],
  ["restart", {}, false],
  // Somebody starts another conversation from this one in OpenClaw's own app. This one goes on.
  ["new", { nextSessionKey: "agent:main:dashboard:0b7f" }, false],
] as const) {
  test(`a session that OpenClaw ends (${reason}${"nextSessionKey" in more ? ", for another" : ""}) ${over ? "shows, once" : "goes on"}`, async () => {
    const { openclaw, events, connector, saved } = await idle();
    openclaw.ends(reason, KEY, more);
    await connector.serve("prompt", prompt("m-2", "hello again"));
    openclaw.last().start("r-2");
    assert.deepEqual(sessions(events), over ? [`c-1 ${KEY} running`, `c-1 ${KEY} done`, `c-1 ${KEY}#2 running`] : [`c-1 ${KEY} running`]);
    assert.equal(events.findLast((e) => e.type === "turn")!.session, over ? `${KEY}#2` : KEY);
    assert.deepEqual(saved, [[[KEY, 1]], ...(over ? [[[KEY, 2]]] : [])]);
  });
}

test("the end of a session counts before its chat is heard from again, and one of no Marmot chat changes nothing", async () => {
  const before = setUp();
  await before.connector.serve("prompt", prompt("m-1", "hello"));
  // A binding puts another chat into the agent's main session.
  const main = "agent:main:main";
  before.openclaw.route = async () => ({ agentId: "main", accountId: "default", sessionKey: main });
  await before.connector.serve("prompt", { ...prompt("m-2", "hello"), chat: { id: "c-2", group: true, name: "Work" } });

  // The gateway starts again, and somebody resets both sessions in OpenClaw's own app.
  const { openclaw, events, connector, saved } = setUp(before.saved.at(-1));
  openclaw.ends("reset");
  openclaw.ends("deleted", main);
  assert.deepEqual(saved.at(-1), [[KEY, 2], [main, 2]]);
  openclaw.ends("shutdown");
  openclaw.ends("new", "agent:main:telegram:group:1");
  assert.deepEqual([saved.length, events], [2, []]);
  await connector.serve("prompt", prompt("m-3", "hello"));
  openclaw.last().start("r-1");
  assert.deepEqual([sessions(events), saved.length], [[`c-1 ${KEY}#2 running`], 2]);
});

test("a session that two chats share ends in both, and counts once", async () => {
  const { openclaw, events, connector, saved } = setUp();
  // What OpenClaw answers for a chat that a binding puts into the agent's main session.
  openclaw.route = async () => ({ agentId: "main", accountId: "default", sessionKey: "agent:main:main" });
  const chats = [chat, { id: "c-2", group: true, name: "Work" }];
  for (const c of chats) await connector.serve("prompt", { ...prompt(`m-${c.id}`, "hello"), chat: c });
  await connector.serve("control", { request: "r-1", by: alice, action: { type: "new_session", chat } });
  openclaw.ends("new", "agent:main:main");
  openclaw.ends("reset", "agent:main:main");
  assert.deepEqual(sessions(events), [
    "c-1 agent:main:main#2 running",
    "c-2 agent:main:main#2 running",
    "c-1 agent:main:main#2 done",
    "c-1 agent:main:main#3 running",
    "c-2 agent:main:main#2 done",
    "c-2 agent:main:main#3 running",
  ]);
  assert.deepEqual([saved.at(-1), settled(events)], [[["agent:main:main", 3]], [["r-1", "session"]]]);
});

test("a run that OpenClaw cancels without a word ends its turn, and the next answer has one of its own", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  // Another message's run ends meanwhile, and that is not this turn's end.
  await connector.serve("prompt", prompt("m-2", "/status"));
  openclaw.last().deliver({ text: "All is well." }, { kind: "final" });
  openclaw.last().end(result(true));
  await settle();
  const turns = () => events.filter((e) => e.type === "turn").map((e) => [e.turn, e.state]);
  assert.deepEqual(turns(), [["r-1", "running"]]);
  // Somebody stops the agent in OpenClaw's own app, or resets the session there while it works.
  run.end(result(false));
  await settle();
  openclaw.ends("reset");
  await connector.serve("prompt", prompt("m-3", "hello again"));
  openclaw.last().start("r-3");
  assert.deepEqual(turns(), [["r-1", "running"], ["r-1", "cancelled"], ["r-3", "running"]]);
  assert.deepEqual(events.filter((e) => e.type === "turn").map((e) => e.session), [KEY, KEY, `${KEY}#2`]);
});

test("a turn that a Stop has ended closes with the Stop's own run, if OpenClaw never answers that", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  await connector.serve("control", { request: "r-5", by: alice, action: { type: "interrupt", turn: "r-1" } });
  run.end(result(false));
  await settle();
  const turns = () => events.filter((e) => e.type === "turn").map((e) => e.state);
  assert.deepEqual(turns(), ["running"]);
  openclaw.last().crash();
  await settle();
  assert.deepEqual([turns(), settled(events)], [["running", "cancelled"], [["r-5", "turn"]]]);
});

test("a run that fails ends its turn as cancelled, and no other run's", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  await connector.serve("prompt", prompt("m-2", "waits"));
  const turns = () => events.filter((e) => e.type === "turn").map((e) => e.state);
  openclaw.last().crash();
  await settle();
  assert.deepEqual(turns(), ["running"]);
  run.crash();
  await settle();
  assert.deepEqual(turns(), ["running", "cancelled"]);
});

test("a model is set by /model, and settled once the stored entry shows it", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();
  await refused(connector.serve("control", { request: "r-8", by: alice, action: { type: "set", session: KEY, setting: "fast", value: "on" } }), "not_supported");
  await connector.serve("control", { request: "r-8", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m2" } });
  const typed = openclaw.last();
  assert.equal(typed.input.text, "/model p/m2");
  openclaw.entry = { sessionId: "s-1", modelOverride: "m2", providerOverride: "p" };
  typed.deliver({ text: "Model set." }, { kind: "final" });
  typed.end();
  await tick();
  await tick();
  const shown = events.filter((e) => e.type === "session").at(-1)!;
  assert.deepEqual(shown.settles, ["r-8"]);
});

test("the app is offered the levels of the model that the session uses, from the start and after every switch", async () => {
  const { openclaw, events, connector } = setUp();
  /** The model that the session item names, and the levels it offers. */
  const offers = () => {
    const [model, think] = ["model", "think"].map((id) => (events.findLast((e) => e.type === "session")!.body["settings"] as Json[]).find((s) => s["id"] === id));
    return [model!["value"], think?.["options"]];
  };
  const uses = (modelOverride: string) => (openclaw.entry = { sessionId: "s-1", providerOverride: "p", modelOverride, thinkingLevel: "off" });
  const turn = async (message: string, text: string, model: string) => {
    await connector.serve("prompt", prompt(message, text));
    const run = openclaw.last();
    uses(model);
    run.on("onModelSelected", { provider: "p", model, thinkLevel: "off" });
    await settle();
    run.on("onPreparedAgentRunStart", { runId: message, transcriptStart: { sessionKey: KEY } });
    run.on("onAgentRunTerminalOutcome", "completed");
    run.end(result(true));
    await settle();
  };
  uses("m2");
  await turn("m-1", "hello", "m2");
  assert.deepEqual(offers(), ["p/m2", ["off", "ultra"]]);

  // Typed on its own, no turn follows.
  await connector.serve("prompt", prompt("m-2", "/model p/m"));
  uses("m");
  openclaw.last().deliver({ text: "Model set." }, { kind: "final" });
  openclaw.last().end(result(true));
  await settle();
  assert.deepEqual(offers(), ["p/m", ["off", "low", "high"]]);

  // Somebody switches back in OpenClaw's own app, to the model that the last turn ran on.
  await turn("m-3", "hello again", "m2");
  assert.deepEqual(offers(), ["p/m2", ["off", "ultra"]]);

  // Picked in the app: what settles the request holds both.
  await connector.serve("control", { request: "r-4", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m" } });
  uses("m");
  openclaw.last().deliver({ text: "Model set." }, { kind: "final" });
  openclaw.last().end(result(true));
  await settle();
  assert.deepEqual([events.findLast((e) => e.type === "session")!.settles, offers()], [["r-4"], ["p/m", ["off", "low", "high"]]]);

  // Inside a message.
  await turn("m-5", "go on, /model p/m2", "m2");
  assert.deepEqual(offers(), ["p/m2", ["off", "ultra"]]);
});

/** A chat with one finished turn, on model p/m at thinking level low. */
async function idle() {
  const s = setUp();
  await s.connector.serve("prompt", prompt("m-1", "hello"));
  const run = s.openclaw.last();
  run.start("r-1");
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();
  return s;
}

async function settle(): Promise<void> {
  for (let i = 0; i < 4; i += 1) await tick();
}

/** Every request settled so far, in order, and the event that settled each. */
function settled(events: CoreEvent[]): [string, string][] {
  return events.flatMap((e) => (e.settles ?? []).map((r): [string, string] => [r, e.type]));
}

test("a set that picks the value already in use is settled by OpenClaw's answer, at once", async () => {
  const { openclaw, events, connector } = await idle();
  openclaw.entry = { sessionId: "s-1", modelOverride: "m", providerOverride: "p" };
  await connector.serve("control", { request: "r-8", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m" } });
  const typed = openclaw.last();
  typed.deliver({ text: "Model already p/m." }, { kind: "final" });
  typed.end();
  await settle();
  assert.deepEqual(settled(events), [["r-8", "notice"]]);
  assert.equal(events.at(-1)!.text, "Model already p/m.");
});

test("a refused set is settled by OpenClaw's answer alone, and a later change never settles it", async () => {
  const { openclaw, events, connector } = await idle();
  const set = async (request: string, value: string, stored: string, answer: Json): Promise<void> => {
    openclaw.entry = { sessionId: "s-1", thinkingLevel: stored };
    await connector.serve("control", { request, by: alice, action: { type: "set", session: KEY, setting: "think", value } });
    openclaw.last().deliver(answer, { kind: "final" });
    openclaw.last().end();
    await settle();
  };
  await set("r-7", "lots", "low", { text: "Unrecognized thinking level." });
  // It marks this one as an error. The level is still stored from before the model changed, so the entry shows it all the same.
  await set("r-8", "high", "high", { text: "This model has no such level.", isError: true });
  assert.deepEqual(settled(events), [["r-7", "notice"], ["r-8", "error"]]);

  await set("r-9", "off", "off", { text: "Thinking level set to off." });
  // Each request is settled once, by its own command: the change by the session's edit.
  assert.deepEqual(settled(events), [["r-7", "notice"], ["r-8", "error"], ["r-9", "session"]]);
  assert.deepEqual(
    events.filter((e) => ["notice", "error"].includes(e.type)).map((e) => e.text),
    ["Unrecognized thinking level.", "This model has no such level.", "Thinking level set to off."],
    "nothing says that OpenClaw did not answer",
  );
});

test("the refusal of a command belongs to no turn, and the error of a run that a command started to that run's", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  openclaw.last().start("r-1");
  await connector.serve("prompt", prompt("m-2", "/think high"));
  openclaw.last().deliver({ text: "No such level.", isError: true }, { kind: "final" });
  openclaw.runs[0]!.on("onAgentRunTerminalOutcome", "completed");
  // No model answers what stands behind this command, and OpenClaw does not say that the run started.
  await connector.serve("prompt", prompt("m-3", "/think low and go on"));
  openclaw.last().on("onAgentRunTerminalOutcome", "failed");
  openclaw.last().deliver({ text: "No model answers.", isError: true }, { kind: "final" });
  const failed = events.findLast((e) => e.type === "turn")!;
  assert.deepEqual([failed.state, failed.prompts], ["failed", ["m-3"]]);
  assert.deepEqual(events.filter((e) => e.type === "error").map((e) => [e.text, e.turn]), [["No such level.", undefined], ["No model answers.", failed.turn]]);
});

test("a set OpenClaw drops with no answer is settled by a notice the plugin makes", async () => {
  const { openclaw, events, connector } = await idle();
  openclaw.entry = { sessionId: "s-1", modelOverride: "m", providerOverride: "p" };
  await connector.serve("control", { request: "r-8", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m3" } });
  openclaw.last().end({ admission: "dispatch", dispatched: false, dispatchResult: { beforeAgentRunBlocked: true } });
  await settle();
  assert.deepEqual(settled(events), [["r-8", "notice"]]);
  const notice = events.at(-1)!;
  assert.deepEqual([notice.title, notice.text, notice.body, notice.native ?? null], [
    "Command output",
    "OpenClaw did not answer /model.",
    { kind: "command_output" },
    null,
  ]);
});

test("the hello states every capability, and the core's requests are served over the socket", async () => {
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const path = join(dir, "s.sock");
  const lines: Json[] = [];
  const server = createServer((socket) => {
    let buffered = "";
    socket.on("data", (data) => {
      buffered += data.toString("utf8");
      let at;
      while ((at = buffered.indexOf("\n")) !== -1) {
        const m = JSON.parse(buffered.slice(0, at)) as Json;
        buffered = buffered.slice(at + 1);
        check("FromConnector", m, "from the plugin");
        lines.push(m);
        if (m["method"] === "hello") {
          socket.write(line({ jsonrpc: "2.0", id: m["id"], result: { core: { version: "0" }, agent: { name: "a" } } }));
          socket.write(line({ jsonrpc: "2.0", id: 7, method: "prompt", params: prompt("m-1", "hello") }));
        }
      }
    });
  });
  await new Promise<void>((r) => server.listen(path, r));
  try {
    const { openclaw, connector } = setUp();
    const core = await CoreConnection.open(path);
    await core.hello({ connector: { name: "c", version: "0" }, harness: { name: "openclaw" }, token: "t", capabilities: CAPABILITIES }, (method, params) =>
      connector.serve(method, params),
    );
    const deadline = Date.now() + 5000;
    while (!lines.some((m) => m["id"] === 7) && Date.now() < deadline) await new Promise((r) => setTimeout(r, 5));
    assert.deepEqual(lines.find((m) => m["id"] === 7), { jsonrpc: "2.0", id: 7, result: {} });
    assert.equal(openclaw.runs.length, 1);
    const hello = lines[0]!["params"] as Json;
    assert.deepEqual(Object.keys(hello["capabilities"] as Json).sort(), [
      "approval_commands",
      "approvals",
      "files_in",
      "interrupt",
      "mid_turn",
      "resume",
      "sessions",
    ]);
    core.close();
    await core.done;
  } finally {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("when the core restarts mid-turn, the connection's runs are cancelled and over before it reconnects", async () => {
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const path = join(dir, "s.sock");
  let drop!: () => void;
  const server = createServer((socket) => {
    drop = () => socket.destroy();
    let buffered = "";
    socket.on("data", (data) => {
      buffered += data.toString("utf8");
      let at;
      while ((at = buffered.indexOf("\n")) !== -1) {
        const m = JSON.parse(buffered.slice(0, at)) as Json;
        buffered = buffered.slice(at + 1);
        check("FromConnector", m, "from the plugin");
        if (m["method"] === "hello") {
          socket.write(line({ jsonrpc: "2.0", id: m["id"], result: { core: { version: "0" }, agent: { name: "a" } } }));
          socket.write(line({ jsonrpc: "2.0", id: 7, method: "prompt", params: prompt("m-1", "sleep") }));
        }
      }
    });
  });
  await new Promise<void>((r) => server.listen(path, r));
  let core: CoreConnection | undefined;
  try {
    const { openclaw, events, connector } = setUp();
    core = await CoreConnection.open(path);
    await core.hello({ connector: { name: "c", version: "0" }, harness: { name: "openclaw" }, token: "t", capabilities: CAPABILITIES }, (method, params) =>
      connector.serve(method, params),
    );
    const deadline = Date.now() + 5000;
    while (openclaw.runs.length === 0 && Date.now() < deadline) await new Promise((r) => setTimeout(r, 5));
    const run = openclaw.last();
    run.start("r-1");
    // OpenClaw goes on with the run until it is told to stop; then it reports and ends, a little later.
    const signal = run.input.replyOptions["abortSignal"];
    assert.ok(signal instanceof AbortSignal, "the run can be cancelled");
    let over = false;
    signal.addEventListener("abort", () =>
      setTimeout(() => {
        run.deliver({ text: "half an answer" }, { kind: "block", assistantMessageIndex: 0 });
        run.on("onAgentRunTerminalOutcome", "failed");
        run.end();
        over = true;
      }, 20),
    );
    const sent = events.length;
    // The core goes, and OpenClaw stays: the plugin's socket closes, as `connectOnce` sees it.
    drop();
    await core.done;
    await connector.stopped();
    assert.ok(signal.aborted, "the run was cancelled");
    assert.ok(over, "the run was over before another connection could take requests");
    assert.equal(events.length, sent, "nothing was sent after the socket closed");
  } finally {
    core?.close();
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a message on its way when the core goes never runs, and the plugin waits for it and for every run", async () => {
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const path = join(dir, "s.sock");
  let drop!: () => void;
  const server = createServer((socket) => {
    drop = () => socket.destroy();
    let buffered = "";
    socket.on("data", (data) => {
      buffered += data.toString("utf8");
      let at;
      while ((at = buffered.indexOf("\n")) !== -1) {
        const m = JSON.parse(buffered.slice(0, at)) as Json;
        buffered = buffered.slice(at + 1);
        check("FromConnector", m, "from the plugin");
        if (m["method"] === "hello") {
          socket.write(line({ jsonrpc: "2.0", id: m["id"], result: { core: { version: "0" }, agent: { name: "a" } } }));
          socket.write(line({ jsonrpc: "2.0", id: 7, method: "prompt", params: prompt("m-1", "hello") }));
        }
      }
    });
  });
  await new Promise<void>((r) => server.listen(path, r));
  let core: CoreConnection | undefined;
  try {
    const { openclaw, events, connector } = setUp();
    let release!: () => void;
    openclaw.contextWait = new Promise<void>((r) => (release = r));
    core = await CoreConnection.open(path);
    await core.hello({ connector: { name: "c", version: "0" }, harness: { name: "openclaw" }, token: "t", capabilities: CAPABILITIES }, (method, params) =>
      connector.serve(method, params),
    );
    const deadline = Date.now() + 5000;
    while (openclaw.contexts.length === 0 && Date.now() < deadline) await new Promise((r) => setTimeout(r, 5));
    // The core goes while OpenClaw is still building the message's context.
    drop();
    await core.done;
    let stopped = false;
    const stopping = connector.stopped().then(() => (stopped = true));
    await settle();
    assert.equal(stopped, false, "the plugin waits for the message on its way");
    const sent = events.length;
    release();
    await stopping;
    assert.equal(openclaw.runs.length, 0, "the message never ran");
    assert.equal(events.length, sent, "nothing was sent after the socket closed");
    await refused(connector.serve("prompt", prompt("m-2", "hello")), "failed");
  } finally {
    core?.close();
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a run that goes on past the wait is still waited for before the plugin connects again", async () => {
  const { openclaw, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "sleep"));
  const run = openclaw.last();
  run.start("r-1");
  let over = false;
  (run.input.replyOptions["abortSignal"] as AbortSignal).addEventListener("abort", () =>
    setTimeout(() => {
      run.end();
      over = true;
    }, 60),
  );
  await connector.stopped(10);
  assert.ok(over, "the run was over before stopped() returned");
});

test("an event still too large without its native message is cut to fit, keeping its prompts and settles", () => {
  const huge = `${"a".repeat(3 * 1024 * 1024)}${"z".repeat(3 * 1024 * 1024)}`;
  const event: CoreEvent = {
    chat: "c-1",
    session: KEY,
    item: "notice:b0.1.9",
    type: "notice",
    state: "done",
    title: "Command output",
    text: huge,
    body: { kind: "command_output", command: "/status" },
    native: { kind: "deliver", payload: huge },
    prompts: ["m-1"],
    settles: ["r-8"],
  };
  const size = (e: CoreEvent) => notificationSize("event", e);
  const fitted = fitEvent(event, size, MAX_MESSAGE)!;
  assert.equal(fitted.did, "cut to fit");
  assert.ok(size(fitted.event) <= MAX_MESSAGE);
  assert.ok(!("native" in fitted.event));
  assert.deepEqual([fitted.event.item, fitted.event.state, fitted.event.prompts, fitted.event.settles], ["notice:b0.1.9", "done", ["m-1"], ["r-8"]]);
  assert.ok(fitted.event.text.startsWith("aaa") && fitted.event.text.endsWith("zzz") && fitted.event.text.includes("cut to fit"));
  // The event given is left as it was.
  assert.equal(event.text, huge);
});

test("a live payload reaches the core whole: no entry and no level is left out", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  let deep: Json = { leaf: "bottom" };
  for (let i = 0; i < 12; i += 1) deep = { down: deep };
  const many = Array.from({ length: 250 }, (_, i) => i);
  const looped: Json = { name: "loop" };
  looped["self"] = looped;
  run.deliver(
    { text: "Hi", many, deep, bytes: new Uint8Array([1, 2, 3]), odd: Number.NaN, big: 12n, looped, apiKey: "made-up" },
    { kind: "block", assistantMessageIndex: 0 },
  );
  const message = events.find((e) => e.type === "message")!;
  const [payload] = (message.native as { payload: Json[] }).payload;
  assert.deepEqual(payload!["many"], many);
  let at = payload!["deep"] as Json;
  for (let i = 0; i < 12; i += 1) at = at["down"] as Json;
  assert.deepEqual(at, { leaf: "bottom" });
  // What JSON cannot hold gets a stand-in, and a credential is still left out.
  assert.deepEqual(payload!["bytes"], { _bytes: 3, base64: "AQID" });
  assert.deepEqual([payload!["odd"], payload!["big"], payload!["looped"], payload!["apiKey"]], ["NaN", "12", { name: "loop", self: "<repeated>" }, "<redacted>"]);
});

test("overlapping commands are each answered and settled by their own run, whatever order the replies come in", async () => {
  const { openclaw, events, connector } = await idle();
  openclaw.entry = { sessionId: "s-1", thinkingLevel: "low" };
  await connector.serve("control", { request: "r-8", by: alice, action: { type: "set", session: KEY, setting: "think", value: "lots" } });
  const think = openclaw.last();
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "new_session", chat } });
  const fresh = openclaw.last();
  // The later command is answered first.
  openclaw.ends("new");
  fresh.deliver({ text: "New session started.", isStatusNotice: true }, { kind: "final" });
  fresh.end();
  await settle();
  think.deliver({ text: "Unrecognized thinking level." }, { kind: "final" });
  think.end();
  await settle();
  assert.deepEqual(settled(events), [["r-7", "session"], ["r-8", "notice"]]);
  assert.deepEqual(
    events.filter((e) => e.type === "notice").map((e) => [e.title, e.text]),
    [["New session", "New session started."], ["Command output", "Unrecognized thinking level."]],
  );
  assert.ok(events.some((e) => e.type === "session" && e.session === KEY && e.state === "done"), "the session was replaced");
});

// -- what is typed while a new session starts (D-229)

const other = { id: "c-2", group: true, name: "Work" };
const button = (request: string): Json => ({ request, by: alice, action: { type: "new_session", chat } });

/** What the chats see, in order: which message each turn answers, in which session, and each message told as lost. */
function seen(events: CoreEvent[]): string[] {
  return events.flatMap((e) => {
    if (e.type === "error") return [`${e.item} ${e.turn === undefined ? "" : "in a turn "}${e.state}: ${e.text}`];
    if (e.type !== "turn" || e.state !== "running") return [];
    return [`${e.prompts?.join(" and ") ?? "nothing"} in ${e.session!.split("#")[1] ?? "1"}`];
  });
}

const lost = (message: string): string => `lost:${message} failed: A message was not passed to the agent. It is not sent again.`;

/** What OpenClaw was given, in order. */
const given = (openclaw: FakeOpenClaw): string[] => openclaw.runs.map((r) => r.input.text);

for (const [command, method, params] of [
  ["/new", "prompt", prompt("m-3", "/new")],
  ["/reset", "prompt", prompt("m-3", "/reset")],
  ["/NEW", "prompt", prompt("m-3", "/NEW")],
  ["@Pip /new", "prompt", prompt("m-3", "@Pip /new")],
  ["the app's New session", "control", button("r-3")],
] as const) {
  test(`what is sent after ${command} is answered in the new session, in the order it was sent`, async () => {
    const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
    await connector.serve("prompt", prompt("m-1", "a long turn"));
    await connector.serve("prompt", prompt("m-2", "waits already"));
    await connector.serve(method, params);
    // The core waits for each answer, so the plugin takes these at once, while the turn still runs.
    for (const message of ["m-4", "m-5", "m-6"]) await connector.serve("prompt", prompt(message, "after it"));
    openclaw.finish();
    await settle();
    assert.deepEqual(seen(events), ["m-1 in 1", "m-2 in 1", "m-4 in 2", "m-5 in 2", "m-6 in 2"]);
  });
}

test("a new session asked for behind another starts after what was sent before it", async () => {
  const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
  await connector.serve("prompt", prompt("m-1", "a long turn"));
  await connector.serve("prompt", prompt("m-2", "/new"));
  await connector.serve("prompt", prompt("m-3", "a long turn"));
  await connector.serve("control", button("r-4"));
  await connector.serve("prompt", prompt("m-5", "after both"));
  for (let turn = 0; turn < 2; turn += 1) {
    openclaw.finish();
    await settle();
  }
  assert.deepEqual(seen(events), ["m-1 in 1", "m-3 in 2", "m-5 in 3"]);
  assert.deepEqual(settled(events), [["r-4", "session"]]);
});

test("the chat is told once of each message OpenClaw drops", async () => {
  const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
  // A binding can put two chats into one session of OpenClaw's: a new session in one drops what waits from the other.
  openclaw.route = async () => ({ agentId: "main", accountId: "default", sessionKey: KEY });
  await connector.serve("prompt", prompt("m-1", "a long turn"));
  await connector.serve("prompt", prompt("m-2", "/new"));
  await connector.serve("prompt", { ...prompt("m-3", "hello"), chat: other });
  openclaw.finish();
  await settle();
  assert.deepEqual(seen(events), ["m-1 in 1", lost("m-3")]);
  assert.equal(events.find((e) => e.type === "error")!.chat, "c-2");

  // So does a Stop, with what waits behind the turn it stops.
  await connector.serve("prompt", prompt("m-4", "a long turn"));
  await connector.serve("prompt", prompt("m-5", "one"));
  await connector.serve("prompt", prompt("m-6", "two"));
  // A control is no message: its request is settled as it always is.
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "set", session: `${KEY}#2`, setting: "model", value: "p/m2" } });
  await connector.serve("prompt", prompt("m-8", "/stop"));
  await settle();
  assert.deepEqual(seen(events).slice(2), ["m-4 in 2", lost("m-5"), lost("m-6")]);
});

test("a message is told as lost outside the turn that runs; not one put into that turn, nor one whose own turn failed", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  openclaw.last().start("r-1");
  await connector.serve("prompt", prompt("m-2", "joins it"));
  openclaw.last().end({ ...result(false), dispatchResult: { queuedFinal: false, deferredToActiveRun: "steer" } });
  await connector.serve("prompt", prompt("m-3", "dropped"));
  openclaw.last().end(result(false));
  await settle();
  openclaw.runs[0]!.crash();
  // OpenClaw got no answer from any model, and does not say that the run started.
  await connector.serve("prompt", prompt("m-4", "hello"));
  openclaw.last().on("onAgentRunTerminalOutcome", "failed");
  openclaw.last().end(result(false));
  await settle();
  assert.deepEqual(seen(events), ["m-1 in 1", lost("m-3")]);
});

test("a later turn that no message started is not shown as the answer to a dropped one", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  openclaw.last().end(result(false));
  await settle();
  await connector.serve("control", button("r-2"));
  openclaw.last().start("r-1");
  assert.deepEqual(seen(events), [lost("m-1"), "nothing in 1"]);
});

test("a Stop, an approval's answer and another chat's message go on while a new session starts", async () => {
  const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
  await connector.serve("prompt", prompt("m-1", "a long turn"));
  const run = openclaw.last();
  run.on("onItemEvent", { toolCallId: "t-1", phase: "start", name: "exec", status: "running", commandBearing: true });
  run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "touch x" } });
  const request = { id: "ap-1", request: { command: "touch x", toolCallId: "t-1", allowedDecisions: ["allow-once", "deny"] } };
  connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "c-1" } }, null);
  await connector.serve("prompt", prompt("m-2", "/new"));
  await connector.serve("prompt", prompt("m-3", "held"));

  await connector.serve("answer", { request: "r-4", item: "approval:ap-1", by: alice, given: { choice: "c0" } });
  assert.equal(openclaw.approvals.length, 1);
  await connector.serve("prompt", prompt("m-5", "/approve ap-1 allow-once"));
  await connector.serve("prompt", { ...prompt("m-6", "elsewhere"), chat: other });
  assert.deepEqual(given(openclaw), ["a long turn", "/new", "/approve ap-1 allow-once", "elsewhere"]);
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "interrupt", turn: "turn-m-1" } });
  await settle();
  // The Stop drops the command, so no new session starts. The message held behind it is no part of the turn it stops.
  assert.deepEqual(given(openclaw).slice(4), ["/stop", "held"]);
  assert.deepEqual(seen(events), ["m-1 in 1", "m-6 in 1", lost("m-2"), "m-3 in 1"]);
});

test("a message is held no longer than a minute once nothing runs in the chat but the command", async (t) => {
  t.mock.timers.enable({ apis: ["setInterval"] });
  const { openclaw, connector } = setUp();
  const said = ["/goal", "/new", "one", "/reset", "two", "/new", "three"];
  for (const [n, words] of said.entries()) await connector.serve("prompt", prompt(`m-${n}`, words));
  const [goal, first] = openclaw.runs;
  const after = async (seconds: number): Promise<string[]> => {
    await settle();
    t.mock.timers.tick(seconds * 1000);
    await settle();
    return given(openclaw).slice(2);
  };
  // The command waits for what runs, however long that takes: a message handed on meanwhile would be dropped.
  assert.deepEqual(await after(3600), []);
  // So it does for a goal's later turns, which come with the callbacks of a message whose own run is over.
  goal!.end();
  goal!.on("onQueuedFollowupAdmitted");
  goal!.start("r-1");
  goal!.on("onAgentRunTerminalOutcome", "completed");
  assert.deepEqual(await after(3600), []);
  goal!.on("onQueuedFollowupSettled");
  assert.deepEqual(await after(59), []);
  assert.deepEqual(await after(1), ["one", "/reset"]);
  // A command whose minute is over may never end. The next one still gets no more than its own.
  openclaw.runs[2]!.end();
  assert.deepEqual(await after(60), ["one", "/reset", "two", "/new"]);
  // It ends after all. What waits for a later one still does.
  first!.end();
  assert.deepEqual(await after(0), ["one", "/reset", "two", "/new"]);
});

test("when a command that starts a new session fails, what it held goes on, and the chat is told of the command", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "/new"));
  await connector.serve("prompt", prompt("m-2", "held"));
  openclaw.last().crash();
  await settle();
  assert.deepEqual(given(openclaw), ["/new", "held"]);
  assert.deepEqual(seen(events), [lost("m-1")]);
});

test("what OpenClaw refuses once it is no longer held is told, and the rest goes on in order", async () => {
  const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
  const context = openclaw.context.bind(openclaw);
  let refuse!: (why: Error) => void;
  const refusal = new Promise<never>((_, no) => (refuse = no));
  openclaw.context = async (params) => (["m-2", "r-3"].includes(String(params["messageId"])) ? refusal : context(params));
  await connector.serve("prompt", prompt("m-1", "/new"));
  await connector.serve("prompt", prompt("m-2", "one"));
  await connector.serve("control", { request: "r-3", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m3" } });
  await connector.serve("prompt", prompt("m-4", "two"));
  await settle();
  // The new session has started, and this comes while the others are being handed on.
  await connector.serve("prompt", prompt("m-5", "three"));
  refuse(new Error("busy"));
  await settle();
  assert.deepEqual(seen(events), [lost("m-2"), "m-4 in 2", "m-5 in 2"]);
  assert.deepEqual(settled(events), [["r-3", "notice"]]);
});

test("a held message's files are stored in OpenClaw as it comes: the core may clear them for a new session", async () => {
  const { openclaw, connector } = setUp();
  const staged: string[] = [];
  const stage = openclaw.stageMedia;
  openclaw.stageMedia = async (attachment) => (staged.push(attachment.path), stage(attachment));
  await connector.serve("prompt", prompt("m-1", "/new"));
  const attachments = [{ path: "/inbox/photo.jpg", name: "photo.jpg", media_type: "image/jpeg" }];
  await connector.serve("prompt", { ...prompt("m-2", "look"), attachments });
  assert.deepEqual([staged, given(openclaw)], [["/inbox/photo.jpg"], ["/new"]]);
  openclaw.last().end(result(true));
  await settle();
  const media = openclaw.contexts.at(-1)!["media"] as Json[];
  assert.deepEqual(media.map((m) => m["path"]), ["/state/.openclaw/media/inbound/photo.jpg"]);
});

test("a setting changed while a new session starts is set there, and its request is settled", async () => {
  const { openclaw, events, connector } = setUp([], {}, new BusyOpenClaw());
  openclaw.entry = { sessionId: "s-1", providerOverride: "p", modelOverride: "m" };
  await connector.serve("prompt", prompt("m-1", "a long turn"));
  await connector.serve("control", button("r-2"));
  await connector.serve("control", { request: "r-3", by: alice, action: { type: "set", session: KEY, setting: "model", value: "p/m2" } });
  openclaw.finish();
  await settle();
  assert.deepEqual(given(openclaw), ["a long turn", "/new", "/model p/m2"]);
  assert.deepEqual(settled(events).map(([request]) => request), ["r-2", "r-3"]);
  assert.equal(events.find((e) => e.settles?.includes("r-3"))!.session, `${KEY}#2`);
  assert.equal(events.findLast((e) => e.type === "session")!.text, "Model: p/m2");
});

test("nothing that is held goes on once the connection to the core has closed", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "/new"));
  await connector.serve("prompt", prompt("m-2", "held"));
  const sent = events.length;
  await connector.stopped(0, false);
  openclaw.last().end(result(false));
  await settle();
  assert.deepEqual([given(openclaw), events.length], [["/new"], sent]);
});

// -- the agent's questions (D-241)

const bob = { id: "u-2", name: "Bob" };

/** The agent asks for a colour, as OpenClaw sends that to a channel with buttons. Gives back the item that shows it. */
function question(run: FakeRun, questionId: string, kind = "tool"): string {
  const button = (label: string, what: Json) => ({ label, action: { type: "question", questionId, ...what } });
  const colours = ["Red", "Blue"];
  const buttons = [...colours.map((colour) => button(colour, { optionValue: colour })), button("Other…", { intent: "custom-input" })];
  const how = "Reply with the number, the option text, or your own answer.";
  const blocks = [{ type: "text", text: "Which colour?" }, { type: "text", text: `- Red\n- Blue: Like the wall\n\n${how}` }, { type: "buttons", buttons }];
  const text = `Question for you:\n\nColour\nWhich colour?\n1. Red\n2. Blue - Like the wall\nOther: reply with your own answer.\n\n${how}`;
  run.deliver({ text, presentation: { blocks }, channelData: { askUser: { questionId, optionValues: colours } } }, { kind });
  return `question:${questionId}`;
}

/** The agent's call that asks it. */
const CALL = [{ id: "colour", header: "Colour", question: "Which colour?", options: [{ label: "Red" }, { label: "Blue", description: "Like the wall" }] }];

/** What a person gives with the question's own controls. */
const reply = (request: string, item: string, by: Json, picked: Json): Json => ({
  request,
  item,
  by,
  given: { questions: [{ question: "colour", options: [], ...picked }] },
});

/** A chat whose agent has asked for a colour, in the turn that answers a message. */
async function asked(more: Json = {}, openclaw = new FakeOpenClaw()) {
  const s = setUp([], {}, openclaw);
  await s.connector.serve("prompt", { ...prompt("m-1", "paint the door"), ...more });
  const run = openclaw.last();
  run.start("r-1");
  s.connector.asks("r-1", CALL);
  return { ...s, run, item: question(run, "q-1") };
}

/** How each question stands, in order: what of it was given, if it was answered. */
const questions = (events: CoreEvent[]): unknown[] =>
  events.filter((e) => e.type === "question").map((e) => [e.item, e.state, ...((e.body["answer"] as Json[]) ?? []).map((a) => a["options"] ?? a["text"])]);

const WAITS = "The agent is waiting for an answer to its question. This message was not taken as one, so the agent gets it afterwards.";
const waits = (message: string): string => `waits:${message} failed: ${WAITS} Tap one of the choices to go on.`;

test("the agent's question shows as it was asked, and is answered by one choice or in a person's own words", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "paint the door"));
  const run = openclaw.last();
  run.start("r-1");
  assert.equal(connector.asks("r-1", CALL), null);
  // OpenClaw reports the agent's tool calls to a channel only when it is set to.
  const first = question(run, "q-1");
  const shown = events.at(-1)!;
  assert.deepEqual([shown.turn, shown.text, shown.body], ["r-1", "Which colour?", {
    answer_via: "request",
    questions: [{
      id: "colour",
      header: "Colour",
      text: "Which colour?",
      multiple: false,
      allow_text: true,
      options: [{ id: "o0", label: "Red" }, { id: "o1", label: "Blue", description: "Like the wall" }],
    }],
  }]);

  for (const picked of [{ options: ["o0"], text: "Green" }, { options: ["o0", "o1"] }, { text: " " }]) {
    await refused(connector.serve("answer", reply("r-2", first, alice, picked)), "not_supported");
  }
  const colour = { question: "colour", options: [], text: "Green" };
  const size = { question: "size", options: [], text: "Big" };
  for (const replies of [[], [size], [{ ...size, options: ["o0"], text: null }], [colour, size], [{ ...colour, options: ["o2"], text: null }]]) {
    await refused(connector.serve("answer", { ...reply("r-3", first, alice, {}), given: { questions: replies } }), "invalid");
  }
  assert.deepEqual(openclaw.questions, []);
  await connector.serve("answer", reply("r-4", first, alice, { options: ["o1"] }));
  // What runs an agent inside OpenClaw can have a question tool of its own, whose questions come as a block.
  const second = question(run, "q-2", "block");
  await connector.serve("answer", reply("r-5", second, bob, { text: " Green " }));
  assert.deepEqual(openclaw.questions, [
    { questionId: "q-1", optionValue: "Blue", senderId: "u-1" },
    { questionId: "q-2", optionValue: "Green", senderId: "u-2" },
  ]);
  await settle();
  assert.deepEqual(questions(events), [[first, "waiting"], [first, "done", ["o1"]], [second, "waiting"], [second, "done", "Green"]]);
  assert.deepEqual(settled(events), [["r-4", "question"], ["r-5", "question"]]);
});

test("a question that nobody answers shows as closed once OpenClaw waits no more, and the turn goes on", async () => {
  const { openclaw, events, connector, item } = await asked();
  openclaw.questionOver("q-1", "Expired");
  await settle();
  assert.deepEqual([events.at(-1)!.item, events.at(-1)!.state, events.at(-1)!.text], [item, "cancelled", "Closed with no answer from the chat"]);
  await refused(connector.serve("answer", reply("r-2", item, alice, { options: ["o0"] })), "not_waiting");
});

test("what somebody writes in the chat while the agent's question waits is the answer to it", async () => {
  const { openclaw, events, connector, item } = await asked();
  await connector.serve("prompt", { ...prompt("m-2", "hello"), chat: other });
  await connector.serve("prompt", { ...prompt("m-3", "Green, please"), sender: bob });
  await connector.serve("prompt", prompt("m-4", "and the wall?"));
  assert.deepEqual(openclaw.questions, [{ questionId: "q-1", optionValue: "Green, please", senderId: "u-2" }]);
  assert.deepEqual(questions(events), [[item, "waiting"], [item, "done", "Green, please"]]);
  // Only the others go to OpenClaw as messages, and of none does the chat have to be told.
  assert.deepEqual(given(openclaw), ["paint the door", "hello", "and the wall?"]);
  assert.deepEqual(seen(events), ["m-1 in 1"]);
});

for (const [text, more, told] of [
  ["/status", {}, true],
  ["well, /think high", {}, true],
  ["!ls", {}, true],
  ["/new", {}, true],
  // Set in OpenClaw's settings, which its test for commands leaves out.
  ["start over", {}, true],
  ["@Pip stop", {}, false],
  ["/approve ap-1 allow-once", {}, false],
  ["this one", { attachments: [{ path: "/inbox/photo.jpg", name: "photo.jpg", media_type: "image/jpeg" }] }, true],
] as const) {
  test(`"${text}"${"attachments" in more ? " with a photo" : ""} is no answer to the agent's question${told ? ", and the chat is told that it waits" : ""}`, async () => {
    const openclaw = new FakeOpenClaw();
    openclaw.startsSession = (said) => ["/new", "start over"].includes(said);
    openclaw.stops = (said) => said === "@Pip stop";
    const { events, connector, item } = await asked({}, openclaw);
    await connector.serve("prompt", { ...prompt("m-2", text), ...more });
    assert.deepEqual([openclaw.questions, given(openclaw)], [[], ["paint the door", text]]);
    assert.deepEqual(seen(events), ["m-1 in 1", ...(told ? [waits("m-2")] : [])]);
    assert.deepEqual(questions(events), [[item, "waiting"]]);
  });
}

test("what is written after a command that starts a new session is for that one, and a tap still answers the question", async () => {
  const { openclaw, events, connector, item } = await asked();
  await connector.serve("prompt", prompt("m-2", "/new"));
  await connector.serve("prompt", prompt("m-3", "Green"));
  assert.deepEqual(openclaw.questions, []);
  assert.deepEqual(seen(events).slice(1), [waits("m-2"), waits("m-3")]);
  await connector.serve("answer", reply("r-4", item, alice, { options: ["o0"] }));
  assert.equal(openclaw.questions.length, 1);
});

test("while the agent's question waits, the app's controls are refused, but for a Stop", async () => {
  const { openclaw, connector } = await asked();
  const control = (request: string, action: Json) => connector.serve("control", { request, by: alice, action });
  await refused(control("r-2", { type: "new_session", chat }), "busy");
  await refused(control("r-3", { type: "set", session: KEY, setting: "model", value: "p/m2" }), "busy");
  await control("r-4", { type: "interrupt", turn: "r-1" });
  openclaw.questionOver("q-1", "Cancelled");
  await settle();
  await control("r-5", { type: "new_session", chat });
  assert.deepEqual(given(openclaw), ["paint the door", "/stop", "/new"]);
});

test("in a turn with the owner's rights only the owner's words answer the agent's question, and anybody's tap does", async () => {
  const { openclaw, events, connector, run, item } = await asked({ chat: { ...chat, group: false }, owners_chat: true, from_owner: true });
  // Somebody has joined who may prompt.
  await connector.serve("prompt", { ...prompt("m-2", "Green"), sender: bob });
  await refused(connector.serve("answer", reply("r-3", item, bob, { text: "Green" })), "not_supported");
  assert.deepEqual([openclaw.questions, given(openclaw)], [[], ["paint the door", "Green"]]);
  assert.deepEqual(seen(events), ["m-1 in 1", waits("m-2")]);
  // The core no longer calls the chat the owner's own, and they are still the owner.
  await connector.serve("prompt", prompt("m-4", "Yellow"));
  await connector.serve("answer", reply("r-5", question(run, "q-2"), bob, { options: ["o1"] }));
  await connector.serve("answer", reply("r-6", question(run, "q-3"), alice, { text: "White" }));
  assert.deepEqual(openclaw.questions.map((q) => [q["optionValue"], q["senderId"]]), [["Yellow", "u-1"], ["Blue", "u-2"], ["White", "u-1"]]);
});

test("somebody else's words in another turn end the owner's rights for what the owner has written before", async () => {
  const { openclaw, connector, item } = await asked({ sender: bob });
  // The owner writes while they are alone with the agent, and Bob is back before the turn that he started is over.
  await connector.serve("prompt", { ...prompt("m-2", "/status"), chat: { ...chat, group: false }, owners_chat: true, from_owner: true });
  assert.notEqual(connector.owners("c-1"), null);
  await connector.serve("answer", reply("r-3", item, bob, { text: "Green" }));
  assert.deepEqual([openclaw.questions.length, connector.owners("c-1")], [1, null]);
});

test("the agent is told to ask in words what nobody could answer with a tap", async () => {
  const { openclaw, connector } = setUp();
  const inWords = (run: string, call: unknown) => assert.match(connector.asks(run, call) ?? "", /in plain words/);
  await connector.serve("prompt", prompt("m-1", "paint the door"));
  // A scheduled job's run, or a webhook's, answers no message.
  inWords("r-1", CALL);
  const run = openclaw.last();
  run.start("r-1");
  assert.equal(connector.asks("r-1", CALL), null);
  inWords("r-1", [...CALL, ...CALL]);
  inWords("r-1", [{ ...CALL[0], multiSelect: true }]);
  // OpenClaw refuses these itself, and says what is wrong.
  for (const broken of [undefined, "Which colour?", [], [null]]) assert.equal(connector.asks("r-1", broken), null);
  // The next turn towards a goal, which comes with the callbacks of the same message.
  run.on("onAgentRunTerminalOutcome", "completed");
  run.on("onQueuedFollowupAdmitted");
  run.start("r-2");
  inWords("r-2", CALL);
  run.end();
  await settle();
  inWords("r-1", CALL);
});

test("words that come when the question has just closed go on as any other message", async () => {
  const { openclaw, events, connector } = await asked();
  openclaw.questionOver("q-1", "Expired");
  await connector.serve("prompt", prompt("m-2", "Green"));
  assert.deepEqual(given(openclaw), ["paint the door", "Green"]);
  assert.deepEqual(seen(events), ["m-1 in 1"]);
});

test("words are not sent again when OpenClaw does not say whether it took them as the answer, and the chat is told", async () => {
  const { openclaw, events, connector } = await asked();
  // It has taken them, and the call for that fails all the same.
  let fail!: () => void;
  openclaw.pressWait = new Promise<void>((now) => (fail = now));
  openclaw.pressFails = new Error("gateway timeout");
  const answered = connector.serve("prompt", prompt("m-2", "Green"));
  await tick();
  openclaw.questionOver("q-1", "Answered: Green");
  fail();
  await answered;
  await settle();
  await connector.serve("prompt", prompt("m-3", "and the wall?"));
  assert.deepEqual(given(openclaw), ["paint the door", "and the wall?"]);
  const unsure = "A message may not have been passed to the agent as the answer to its question. It is not sent again.";
  assert.deepEqual(seen(events), ["m-1 in 1", `lost:m-2 failed: ${unsure}`]);
});

test("what the agent asks for elsewhere, such as a secret, takes nothing from the chat, and shows its own words", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "paint the door"));
  const run = openclaw.last();
  run.start("r-1");
  // OpenClaw has refused this call since.
  connector.asks("r-1", CALL);
  run.deliver({ text: "Open the link to give it.", channelData: { askUser: { questionId: "q-1" } } }, { kind: "tool" });
  assert.deepEqual(events.at(-1)!.body["questions"], [{ id: "q0", text: "Open the link to give it.", multiple: false, allow_text: false, options: [] }]);
  await refused(connector.serve("answer", reply("r-2", "question:q-1", alice, { question: "q0", text: "hunter2" })), "not_supported");
  await connector.serve("prompt", prompt("m-2", "hunter2"));
  assert.deepEqual(openclaw.questions, []);
  assert.deepEqual(seen(events), ["m-1 in 1", `waits:m-2 failed: ${WAITS}`]);
});

// -- files the agent sends (D-090)

/** A connector whose core is asked to send files: what it was asked, and a refusal for any path under /etc. */
function withFiles() {
  const asked: [string, string][] = [];
  const warned: string[] = [];
  const set = setUp([], {
    sendFile: async (chat, path) => {
      asked.push([chat, path]);
      if (path.startsWith("/etc/")) throw new Refusal("not_allowed", "The file is outside the folders the agent may send files from.");
    },
    workspace: (agentId) => (agentId === "main" ? "/home/me/.openclaw/workspace" : undefined),
    warn: (kind) => warned.push(kind),
  });
  return { ...set, asked, warned };
}

test("the files in a reply go to the core, one request each, after the reply's words", async () => {
  const { openclaw, events, connector, asked } = withFiles();
  await connector.serve("prompt", prompt("m-1", "make a chart"));
  const run = openclaw.last();
  run.start("r-1");
  const order: string[] = [];
  const delivered = run.deliver(
    { text: "Here are the charts.", mediaUrl: "/work/one.png", mediaUrls: ["/work/one.png", "file:///work/two%20charts.png"] },
    { kind: "final", assistantMessageIndex: 0 },
  ) as Promise<Json>;
  order.push(...events.filter((e) => e.type === "message").map((e) => e.text));
  const receipt = await delivered;
  assert.ok(typeof receipt["messageId"] === "string");
  // The caption is the reply's text, already on its way as the agent's words when the files are asked for.
  assert.deepEqual(order, ["Here are the charts."]);
  assert.deepEqual(asked, [["c-1", "/work/one.png"], ["c-1", "/work/two charts.png"]]);
});

test("a path in a reply is made whole from the agent's workspace or the home, and one not on this machine is not sent", async () => {
  const { openclaw, connector, asked, warned } = withFiles();
  await connector.serve("prompt", prompt("m-1", "files"));
  const run = openclaw.last();
  run.start("r-1");
  await run.deliver(
    { text: "", mediaUrls: ["out/report.pdf", "~/notes.txt", "https://example.invalid/a.png", "media://inbound/abc"] },
    { kind: "final", assistantMessageIndex: 0 },
  );
  assert.deepEqual(asked, [["c-1", "/home/me/.openclaw/workspace/out/report.pdf"], ["c-1", join(homedir(), "notes.txt")]]);
  assert.deepEqual(warned.filter((w) => w.includes("file")), ["a file not on this machine was not sent", "a file not on this machine was not sent"]);
});

test("a file OpenClaw copied into its media store to send goes as the path the agent named", async () => {
  // OpenClaw copies each local file of a reply into its outbound media store and names the copy in the
  // payload; it keeps the path the agent named in its own record of the payload, as 2026.11.5 does.
  const key = Symbol.for("openclaw.replyPayloadMetadata");
  const global = globalThis as unknown as Record<symbol, unknown>;
  const had = Object.hasOwn(global, key);
  if (!had) global[key] = new WeakMap();
  try {
    const { openclaw, connector, asked } = withFiles();
    await connector.serve("prompt", prompt("m-1", "files"));
    const run = openclaw.last();
    run.start("r-1");
    const copy = "/state/.openclaw/media/outbound/report---0a1b2c3d-0000-4000-8000-000000000000.txt";
    const unknown = "/state/.openclaw/media/outbound/other---0a1b2c3d-0000-4000-8000-000000000001.txt";
    const payload = { text: "", mediaUrl: copy, mediaUrls: [copy, unknown], attachments: [{ name: "report.txt", mimeType: "text/plain" }] };
    (global[key] as WeakMap<object, unknown>).set(payload, { replyMediaSourceUrls: new Map([[copy, ["/work/report.txt"]]]) });
    await run.deliver(payload, { kind: "block", assistantMessageIndex: 0 });
    // A copy OpenClaw kept no source for goes as it is named, and the core decides on it.
    assert.deepEqual(asked, [["c-1", "/work/report.txt"], ["c-1", unknown]]);
  } finally {
    if (!had) delete global[key];
  }
});

test("a file the core refuses leaves the delivery done and the rest of the batch going", async () => {
  const { openclaw, connector, asked, warned } = withFiles();
  await connector.serve("prompt", prompt("m-1", "files"));
  const run = openclaw.last();
  run.start("r-1");
  const receipt = (await run.deliver({ text: "Two files", mediaUrls: ["/etc/passwd", "/work/b.txt"] }, { kind: "final", assistantMessageIndex: 0 })) as Json;
  assert.ok(typeof receipt["messageId"] === "string");
  assert.deepEqual(asked.map(([, p]) => p), ["/etc/passwd", "/work/b.txt"]);
  // By kind only: the core shows its own notice in the chat, naming no path.
  assert.ok(warned.includes("a file was not sent (not_allowed)"));
});

test("media on a tool's delivery is not sent again, and with no core to ask nothing is", async () => {
  const { openclaw, connector, asked } = withFiles();
  await connector.serve("prompt", prompt("m-1", "files"));
  const run = openclaw.last();
  run.start("r-1");
  await run.deliver({ text: "tool says", mediaUrl: "/work/a.png" }, { kind: "tool" });
  assert.deepEqual(asked, []);
  const bare = setUp([], {});
  await bare.connector.serve("prompt", prompt("m-1", "files"));
  bare.openclaw.last().start("r-1");
  await bare.openclaw.last().deliver({ text: "x", mediaUrl: "/work/a.png" }, { kind: "final", assistantMessageIndex: 0 });
});

// -- what OpenClaw sends through the channel's own send calls, not as a reply

/** The session of a scheduled job that was made in no chat. */
const JOB = "agent:main:cron:job-1:run:run-1";

/** OpenClaw sends a text to a chat. `sessionKey` names the session it came from, as in 2026.11.5. */
function say(connector: Connector, to: string, sessionKey: string, text: string): Promise<Json | undefined> {
  return connector.outbound("message.send.text", { to, sessionKey, text }, () => ({ receipt: {} }));
}

/** How a send fails that may never go to its chat. OpenClaw need not try it again. */
const REFUSED = { message: /only to the chat/, forbidden: true };

/** What a chat is shown, beside its session: each event's type, turn and text. */
function shown(events: CoreEvent[], chat: string): unknown[] {
  return events.filter((e) => e.chat === chat && e.type !== "session").map((e) => [e.type, e.turn, e.text]);
}

test("text nobody prompted shows once, outside any turn, in a chat the plugin knows and in a new one", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  // A turn is open, and a job's words are not its own.
  await say(connector, "c-1", JOB, "The job is done");
  run.deliver({ text: "Hi Alice" }, { kind: "block", assistantMessageIndex: 0 });
  run.on("onAgentRunTerminalOutcome", "completed");
  // A helper that the turn started ends after it. OpenClaw sends this from the chat's own session.
  await say(connector, "c-1", KEY, "The helper is done");
  assert.deepEqual(shown(events, "c-1"), [
    ["turn", "r-1", ""],
    ["message", undefined, "The job is done"],
    ["message", "r-1", "Hi Alice"],
    ["turn", "r-1", ""],
    ["message", undefined, "The helper is done"],
  ]);
  // Chats the plugin has heard nothing from since it started.
  await say(connector, "marmot:c-2", JOB, "Good morning");
  await say(connector, "c-3", "agent:main:marmot:group:c-3", "Back again");
  assert.deepEqual(shown(events, "c-2"), [["message", undefined, "Good morning"]]);
  assert.deepEqual(shown(events, "c-3"), [["message", undefined, "Back again"]]);
});

test("what the agent says in a later turn towards a goal belongs to that turn, which ends once OpenClaw has settled it", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "/goal find it"));
  const goal = openclaw.last();
  goal.start("r-1");
  goal.deliver({ text: "I begin" }, { kind: "block", assistantMessageIndex: 0 });
  goal.on("onAgentRunTerminalOutcome", "completed");
  goal.end();
  await settle();
  const seenSince = (n: number): unknown[] => events.slice(n).filter((e) => e.type !== "session").map((e) => [e.type, e.turn, e.state, e.text]);
  assert.deepEqual(seenSince(0).at(-1), ["turn", "r-1", "done", ""], "an answer ends as it always did");

  // OpenClaw makes the calls of a later turn in this order, with the callbacks of the message that set the goal. All come,
  // also when the agent says nothing. One that is cancelled reports no outcome, and one that never runs has no turn.
  const later = async (turn: string | null, outcome: string | null, text: string | null): Promise<unknown[]> => {
    const before = events.length;
    goal.on("onQueuedFollowupAdmitted");
    if (turn !== null) goal.start(turn);
    if (outcome !== null) goal.on("onAgentRunTerminalOutcome", outcome);
    if (text !== null) await say(connector, "c-1", KEY, text);
    goal.on("onQueuedFollowupSettled");
    return seenSince(before);
  };
  const starts = (turn: string): unknown[] => ["turn", turn, "running", ""];
  assert.deepEqual(await later("r-2", "completed", "I went on"), [starts("r-2"), ["message", "r-2", "done", "I went on"], ["turn", "r-2", "done", ""]]);
  assert.deepEqual(await later("r-3", "completed", null), [starts("r-3"), ["turn", "r-3", "done", ""]]);
  assert.deepEqual(await later("r-4", "failed", "No model answers"), [starts("r-4"), ["message", "r-4", "done", "No model answers"], ["turn", "r-4", "failed", ""]]);
  assert.deepEqual(await later("r-5", null, null), [starts("r-5"), ["turn", "r-5", "cancelled", ""]]);
  assert.deepEqual(await later(null, null, null), []);

  // Somebody stops one.
  const before = events.length;
  goal.on("onQueuedFollowupAdmitted");
  goal.start("r-6");
  await connector.serve("control", { request: "r-7", by: alice, action: { type: "interrupt", turn: "r-6" } });
  openclaw.last().deliver({ text: "Agent was aborted." }, { kind: "final" });
  goal.on("onQueuedFollowupSettled");
  assert.deepEqual(seenSince(before).filter((e) => (e as unknown[])[0] === "turn"), [starts("r-6"), ["turn", "r-6", "cancelled", ""]]);
  assert.deepEqual(settled(events), [["r-7", "turn"]]);

  // A person's next turn ends with its outcome again, and what comes after it belongs to none.
  await connector.serve("prompt", prompt("m-8", "hello"));
  openclaw.last().start("r-8");
  openclaw.last().on("onAgentRunTerminalOutcome", "completed");
  await say(connector, "c-1", KEY, "The helper is done");
  assert.deepEqual(seenSince(events.length - 2), [["turn", "r-8", "done", ""], ["message", undefined, "done", "The helper is done"]]);
});

test("what the agent says with its message tool shows once, as a message of its turn", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  const call = { toolCallId: "t-1", name: "message" };
  run.on("onItemEvent", { ...call, phase: "start", title: "Message", status: "running" });
  run.on("onToolStart", { ...call, phase: "start", args: { action: "send", message: "Looking", final: false } });
  // A job's words that come while the tool is at work are not the tool's.
  await say(connector, "c-1", JOB, "The job is done");
  await say(connector, "c-1", KEY, "Looking");
  run.on("onItemEvent", { ...call, phase: "end", status: "completed" });
  // With its tool activity off, which is the default, OpenClaw says nothing of the call.
  await say(connector, "c-1", KEY, "Still looking");
  run.deliver({ text: "Found it" }, { kind: "block", assistantMessageIndex: 0 });
  run.on("onAgentRunTerminalOutcome", "completed");
  assert.deepEqual(shown(events, "c-1"), [
    ["turn", "r-1", ""],
    ["message", undefined, "The job is done"],
    ["message", "r-1", "Looking"],
    ["message", "r-1", "Still looking"],
    ["message", "r-1", "Found it"],
    ["turn", "r-1", ""],
  ]);
  assert.deepEqual(events.find((e) => e.text === "Looking")!.body, { phase: "commentary" });
});

test("messages the agent sends at once each take the place of their own call, whatever order they go out in", async () => {
  // Only one of the two calls names its words. Those of the other are in a card.
  const calls = [
    { toolCallId: "t-1", args: { action: "send", message: "Found it", final: true } },
    { toolCallId: "t-2", args: { action: "send", presentation: { title: "Looking" }, final: false } },
  ];
  for (const called of [calls, [...calls].reverse()]) {
    for (const said of [["Found it", "Looking"], ["Looking", "Found it"]]) {
      const { openclaw, events, connector } = setUp();
      await connector.serve("prompt", prompt("m-1", "hello"));
      const run = openclaw.last();
      run.start("r-1");
      for (const call of called) run.on("onToolStart", { ...call, name: "message", phase: "start" });
      for (const text of said) await say(connector, "c-1", KEY, text);
      assert.deepEqual(
        events.filter((e) => e.type === "message").map((e) => [e.item, e.text, e.body]).sort(),
        [["message:t-1", "Found it", { phase: "final" }], ["message:t-2", "Looking", { phase: "commentary" }]],
        `called ${called.map((c) => c.toolCallId)}, said ${said}`,
      );
    }
  }
});

test("a send from another chat's session is refused, and the agent's tool call shows as failed", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "tell them, and us"));
  const run = openclaw.last();
  run.start("r-1");
  // The agent sends to both chats at once, as OpenClaw runs the tool calls of one answer.
  const [there, here] = [{ toolCallId: "t-1", name: "message" }, { toolCallId: "t-2", name: "message" }];
  run.on("onToolStart", { ...there, phase: "start", args: { action: "send", target: "c-2", message: "Dinner at 7" } });
  run.on("onToolStart", { ...here, phase: "start", args: { action: "send", target: "marmot:c-1", message: "Dinner at 7" } });
  await assert.rejects(say(connector, "c-2", KEY, "Dinner at 7"));
  await say(connector, "c-1", KEY, "Dinner at 7");
  run.on("onItemEvent", { ...there, phase: "end", status: "failed" });
  run.on("onItemEvent", { ...here, phase: "end", status: "completed" });
  run.on("onAgentRunTerminalOutcome", "completed");
  assert.deepEqual(
    events.filter((e) => ["message", "tool"].includes(e.type)).map((e) => [e.chat, e.type, e.item, e.turn, e.state]),
    [["c-1", "message", "message:t-2", "r-1", "done"], ["c-1", "tool", "t-1", "r-1", "failed"]],
  );
  assert.deepEqual(shown(events, "c-2"), []);
});

/** How many characters of text can be reached from here, through every map, set, list and object. */
function held(root: unknown): number {
  const seen = new Set<unknown>();
  const left = [root];
  let size = 0;
  while (left.length > 0) {
    const value = left.pop();
    if (typeof value === "string") size += value.length;
    if (typeof value !== "object" || value === null || seen.has(value)) continue;
    seen.add(value);
    if (value instanceof Map) left.push(...value.keys(), ...value.values());
    else if (value instanceof Set) left.push(...value);
    else left.push(...Object.values(value));
  }
  return size;
}

/** A command, as OpenClaw reports one from its start to its end. */
function command(run: FakeRun, toolCallId: string, text: string, status: string, output: string): void {
  const call = { toolCallId, name: "exec" };
  run.on("onItemEvent", { ...call, phase: "start", status: "running", commandBearing: true });
  run.on("onToolStart", { ...call, phase: "start", args: { command: text } });
  run.on("onItemEvent", { ...call, phase: "end", status });
  run.on("onCommandOutput", { ...call, phase: "end", itemId: `command:${toolCallId}`, status, output });
}

test("the plugin lets go of a tool call once it is over, and of a failed command once its turn is", async () => {
  const { openclaw, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  const much = "x".repeat(10_000);
  const calls: Record<string, (id: string) => unknown> = {
    command: (id) => command(run, id, much, "completed", much),
    denied: (id) => {
      command(run, id, much, "failed", much);
      run.on("onApprovalEvent", { toolCallId: id, phase: "resolved", status: "denied" });
    },
    file: (id) => {
      const call = { toolCallId: id, name: "write" };
      run.on("onToolStart", { ...call, phase: "start", args: { path: "a.txt", content: much } });
      run.on("onItemEvent", { ...call, phase: "end", status: "completed" });
      run.deliver({ text: much }, { kind: "tool" });
    },
    message: async (id) => {
      const call = { toolCallId: id, name: "message" };
      run.on("onToolStart", { ...call, phase: "start", args: { action: "send", message: much } });
      await say(connector, "c-1", KEY, much);
      run.on("onItemEvent", { ...call, phase: "end", status: "completed" });
    },
    failed: (id) => command(run, id, much, "failed", much),
  };
  /** How many texts as long as `much` the plugin still holds after 50 calls of each kind. */
  const kept: Record<string, number> = {};
  for (const [kind, call] of Object.entries(calls)) {
    const before = held(connector);
    for (let n = 0; n < 50; n += 1) await call(`${kind}-${n}`);
    // The denial of a command that failed may still come, until the turn is over.
    if (kind === "failed") run.on("onAgentRunTerminalOutcome", "completed");
    kept[kind] = Math.max(0, Math.floor((held(connector) - before) / much.length));
  }
  assert.deepEqual(kept, { command: 0, denied: 0, file: 0, message: 0, failed: 0 });
});

test("the plugin lets go of what a person wrote, whether OpenClaw answers it, drops it or doesn't let it in", async () => {
  const { openclaw, connector } = setUp();
  const much = "x".repeat(10_000);
  const messages: Record<string, (id: string) => Promise<void>> = {
    answered: async (id) => {
      await connector.serve("prompt", prompt(id, much));
      openclaw.last().start(`r-${id}`);
      openclaw.last().on("onAgentRunTerminalOutcome", "completed");
      openclaw.last().end(result(true));
    },
    command: async (id) => {
      await connector.serve("prompt", prompt(id, `/think ${much}`));
      openclaw.last().deliver({ text: "Unrecognized thinking level." }, { kind: "final" });
      openclaw.last().end(result(true));
    },
    dropped: async (id) => {
      await connector.serve("prompt", prompt(id, `/think ${much}`));
      openclaw.last().end(result(false));
    },
    refused: async (id) => {
      openclaw.admission = "drop";
      await refused(connector.serve("prompt", prompt(id, much)), "failed");
    },
  };
  /** How many texts as long as `much` the plugin still holds after 50 messages of each kind. */
  const kept: Record<string, number> = {};
  for (const [kind, send] of Object.entries(messages)) {
    const before = held(connector);
    for (let n = 0; n < 50; n += 1) await send(`${kind}-${n}`);
    await settle();
    // What the fake OpenClaw noted is not the plugin's.
    for (const notes of [openclaw.runs, openclaw.contexts, openclaw.ingresses]) notes.length = 0;
    kept[kind] = Math.max(0, Math.floor((held(connector) - before) / much.length));
  }
  assert.deepEqual(kept, { answered: 0, command: 0, dropped: 0, refused: 0 });
});

test("a command that failed shows as declined once OpenClaw says that it was denied, also after other calls", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  for (const id of ["t-1", "t-2", "t-3"]) command(run, id, `touch ${id}`, "failed", `Not allowed: ${id}`);
  for (const toolCallId of ["t-1", "t-2"]) run.on("onApprovalEvent", { toolCallId, phase: "resolved", status: "denied" });
  assert.deepEqual(
    events.filter((e) => e.state === "declined").map((e) => [e.item, e.turn, e.text, e.body["output"]]),
    [["t-1", "r-1", "touch t-1", "Not allowed: t-1"], ["t-2", "r-1", "touch t-2", "Not allowed: t-2"]],
  );
});

test("while no turn is open in it, only a chat's own session, a scheduled job's and a hook's send to it", async () => {
  const { events, connector } = setUp();
  // The shapes that release 2026.11.5 makes. The first list ends with an approval's or a failed job's, which name none.
  const may = [
    KEY, "agent:other:marmot:group:c-1", "agent:main:cron:job-1", JOB, `${WEBHOOK}:run:run-1`, "agent:main:hook:box", "agent:main:hook:gmail:mail-1", "",
  ];
  const mayNot = [
    // The agent's main session, which other messengers' direct chats share and an agent in any chat can prompt.
    "agent:main:main", "agent:main:global", "global",
    // Another chat's, also of another messenger, and also when only the messenger or the kind of chat differs. The last
    // one's chat is named like a job's session.
    "agent:main:marmot:group:c-2", "agent:main:marmot:group:c-10", "agent:main:marmot:direct:c-1", "agent:main:telegram:group:c-1",
    "agent:main:telegram:group:-1001:topic:4", "agent:main:slack:channel:c-1:thread:5", "agent:main:telegram:direct:5",
    "agent:main:telegram:default:direct:5", "agent:main:direct:5", "agent:main:main:thread:5", "agent:main:slack:slash:5",
    "agent:main:irc:group:agent:main:cron:job-1",
    // What an agent in any chat can start: a visible helper, a hidden one, another program's agent.
    "agent:main:dashboard:s-1", "agent:main:subagent:s-1", "agent:main:acp:s-1", "agent:main:acp:binding:telegram:default:5",
    // One that a person named, the run of BOOT.md, and shapes this plugin does not know.
    "agent:main:explicit:s-1", "agent:main:my-project", "agent:main:boot:boot-1", "agent:main:mainland", "agent:main:cron", "main", "new:c-1",
  ];
  for (const from of may) await say(connector, "c-1", from, `From ${from}`);
  for (const from of mayNot) await assert.rejects(say(connector, "c-1", from, `From ${from}`), REFUSED, from);
  assert.deepEqual(shown(events, "c-1"), may.map((from) => ["message", undefined, `From ${from}`]));
});

test("a scheduled job that was made in a Marmot chat writes in that chat alone", async () => {
  const { events, connector } = setUp();
  const mine = ["agent:main:cron:job-2", "agent:main:cron:job-2:run:run-1", "agent:main:cron:job-2:trigger"];
  for (const from of mine) {
    await say(connector, "c-1", from, `From ${from}`);
    await assert.rejects(say(connector, "c-2", from, "Good morning"), REFUSED, from);
  }
  await assert.rejects(say(connector, "c-1", "agent:main:cron:gone:run:run-1", "Good morning"), /does not know this job/);
  assert.deepEqual(shown(events, "c-1"), mine.map((from) => ["message", undefined, `From ${from}`]));
  assert.deepEqual(shown(events, "c-2"), []);
  // Its operator says where a job goes that was made with the connector of before the move, which knew no such chat.
  await say(connector, "c-2", "agent:main:cron:job-old:run:run-1", "Good morning");
  assert.deepEqual(shown(events, "c-2"), [["message", undefined, "Good morning"]]);
});

test("a chat is the same one however OpenClaw writes its name", async () => {
  const { openclaw, events, connector } = setUp();
  // Once it has sent something to a chat, OpenClaw keeps the chat as `channel:<id>`. It takes that name for a
  // send that gives none, such as that of a job in the chat's own session.
  for (const to of ["channel:c-1", "marmot:group:c-1"]) await say(connector, to, KEY, `To ${to}`);
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.on("onToolStart", { toolCallId: "t-1", name: "message", phase: "start", args: { action: "send", target: "c-1", message: "Found it", final: true } });
  await say(connector, "channel:c-1", KEY, "Found it");
  assert.deepEqual(
    events.filter((e) => e.type === "message").map((e) => [e.chat, e.turn, e.text]),
    [["c-1", undefined, "To channel:c-1"], ["c-1", undefined, "To marmot:group:c-1"], ["c-1", "r-1", "Found it"]],
  );
  assert.equal(events.at(-1)!.item, "message:t-1");
  const request = { id: "ap-1", request: { command: "touch x", allowedDecisions: ["allow-once", "deny"] } };
  connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "channel:c-1" } }, null);
  assert.deepEqual(events.filter((e) => e.type === "approval").map((e) => [e.chat, e.state]), [["c-1", "waiting"]]);
});

test("a session that chats share sends only during a turn, and only to the chat whose turn it is", async () => {
  const { openclaw, events, connector } = setUp();
  // What OpenClaw answers for a chat that a binding puts into the agent's main session.
  const shared = "agent:main:main";
  openclaw.route = async () => ({ agentId: "main", accountId: "default", sessionKey: shared });
  await connector.serve("prompt", { ...prompt("m-2", "hello"), chat: { ...chat, id: "c-2" } });
  openclaw.last().start("r-2");
  openclaw.last().on("onAgentRunTerminalOutcome", "completed");
  await connector.serve("prompt", prompt("m-1", "tell them"));
  openclaw.last().start("r-1");
  await assert.rejects(say(connector, "c-2", shared, "Dinner at 7"), REFUSED);
  await say(connector, "c-1", shared, "I may not tell them");
  openclaw.last().on("onAgentRunTerminalOutcome", "completed");
  // With no turn open, nothing says which chat the session works for.
  await assert.rejects(say(connector, "c-2", shared, "Good morning"), REFUSED);
  assert.deepEqual(shown(events, "c-1"), [["turn", "r-1", ""], ["message", "r-1", "I may not tell them"], ["turn", "r-1", ""]]);
  assert.deepEqual(shown(events, "c-2"), [["turn", "r-2", ""], ["turn", "r-2", ""]]);
});

test("a send that names no chat may never go, and one that finds the core gone fails only if a part of it may have gone", async () => {
  const { openclaw, events, connector } = setUp();
  await assert.rejects(say(connector, "marmot:", JOB, "Good morning"), { forbidden: true });
  // The core goes while OpenClaw's scheduler says who made the job.
  openclaw.jobMaker = async () => {
    await connector.stopped();
    return "";
  };
  assert.equal(await say(connector, "c-1", JOB, "Good morning"), undefined);
  assert.deepEqual(events, []);

  // The end of the agent's tool call waits for its output, and goes to the core with the words. The core goes in between.
  let left = Infinity;
  const closing = setUp([], { send: () => left-- > 0 });
  await closing.connector.serve("prompt", prompt("m-1", "hello"));
  const run = closing.openclaw.last();
  run.start("r-1");
  run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "ls" } });
  run.on("onItemEvent", { toolCallId: "t-1", name: "exec", phase: "end", status: "completed" });
  left = 1;
  await assert.rejects(say(closing.connector, "c-1", KEY, "Good morning"), /not connected/);
  assert.equal(left, -1, "the end went, and the words didn't");
});

test("files OpenClaw sends through the channel, one alone or several in a payload, go to the core after their words", async () => {
  const { openclaw, connector, asked, events } = withFiles();
  // A turn is open, and a job's files and their words are not its own.
  await connector.serve("prompt", prompt("m-1", "hello"));
  openclaw.last().start("r-1");
  const receipt = { receipt: { primaryPlatformMessageId: "out-1" } };
  const sent = await connector.outbound("message.send.media", { to: "marmot:c-1", sessionKey: JOB, text: "Generated", mediaUrl: "file:///work/generated.png" }, () => receipt);
  assert.equal(sent, receipt);
  await connector.outbound("message.send.payload", { to: "c-1", sessionKey: JOB, payload: { text: "Two more", mediaUrls: ["/work/a.png", "/work/b.png"] } }, () => receipt);
  assert.deepEqual(asked, [["c-1", "/work/generated.png"], ["c-1", "/work/a.png"], ["c-1", "/work/b.png"]]);
  assert.deepEqual(shown(events, "c-1"), [["turn", "r-1", ""], ["message", undefined, "Generated"], ["message", undefined, "Two more"]]);
});

test("the plugin reads nothing from the core's requests that the core does not send", async () => {
  // Every request of the core's in `fixtures/socket/examples.json`, served with every field read recorded.
  const { openclaw, events, connector } = setUp();
  const requests = coreRequests();
  const order = ["prompt", "answer", "control"];
  requests.sort((a, b) => order.indexOf(a.method) - order.indexOf(b.method));
  for (const { name, method, params } of requests) {
    const given = method === "answer" ? (params["given"] as Json) : undefined;
    if (given !== undefined) {
      // OpenClaw asks, and the example answers what it asked: the item is the plugin's own id.
      const run = openclaw.last();
      run.start("r-1");
      if ("questions" in given) {
        params["item"] = question(run, "q-1");
      } else {
        run.on("onItemEvent", { toolCallId: "t-1", phase: "start", name: "exec", status: "running", commandBearing: true });
        run.on("onToolStart", { toolCallId: "t-1", name: "exec", phase: "start", args: { command: "touch x" } });
        const request = { id: "ap-1", request: { command: "touch x", toolCallId: "t-1", allowedDecisions: ["allow-once", "deny"] } };
        connector.adapterCall("approvalCapability.render.exec.buildPendingPayload", { request, target: { channel: "marmot", to: "c-1" } }, null);
        params["item"] = events.filter((e) => e.type === "approval").at(-1)!.item;
      }
    }
    const reads = new Set<string>();
    try {
      // The plugin's own serve: the one `setUp` wraps checks the params, and would read them all.
      await Connector.prototype.serve.call(connector, method, tracked(params, reads));
    } catch (e) {
      if (!(e instanceof Refusal)) throw e;
    }
    const def = `${method[0]!.toUpperCase()}${method.slice(1)}Params`;
    assert.ok(reads.size > 0, `${name}: nothing was read`);
    assert.deepEqual(unknownReads(def, reads), [], `${name}: read, and never sent by the core`);
  }
});

test("inbound attachments are staged into OpenClaw's media store and passed in context.media", async () => {
  assert.equal(CAPABILITIES.files_in, "any");
  const { openclaw, connector } = setUp();
  const staged: Json[] = [];
  openclaw.stageMedia = async (att) => {
    staged.push({ ...att });
    return { path: `/state/.openclaw/media/inbound/${att.name}`, contentType: att.mediaType };
  };

  // Captioned image + PDF
  await connector.serve("prompt", {
    ...prompt("m-img", "Look at these"),
    attachments: [
      { path: "/tmp/inbox/000001-shot.png", name: "shot.png", media_type: "image/png" },
      { path: "/tmp/inbox/000002-spec.pdf", name: "spec.pdf", media_type: "application/pdf" },
    ],
  });
  // Uncaptioned audio attachment (empty text is allowed when attachments are present)
  await connector.serve("prompt", {
    ...prompt("m-aud", ""),
    attachments: [{ path: "/tmp/inbox/000003-note.ogg", name: "note.ogg", media_type: "audio/ogg" }],
  });

  assert.equal(staged.length, 3);
  assert.deepEqual(openclaw.contexts[0]!["media"], [
    { path: "/state/.openclaw/media/inbound/shot.png", contentType: "image/png", kind: "image", messageId: "m-img" },
    { path: "/state/.openclaw/media/inbound/spec.pdf", contentType: "application/pdf", kind: "document", messageId: "m-img" },
  ]);
  assert.deepEqual(openclaw.contexts[1]!["media"], [
    { path: "/state/.openclaw/media/inbound/note.ogg", contentType: "audio/ogg", kind: "audio", messageId: "m-aud" },
  ]);

  // Staging failure refuses the prompt clearly so the core notifies the sender.
  openclaw.stageMedia = async () => {
    throw new Error("disk full");
  };
  await assert.rejects(
    connector.serve("prompt", {
      ...prompt("m-fail", "Broken"),
      attachments: [{ path: "/tmp/inbox/bad.png", name: "bad.png", media_type: "image/png" }],
    }),
    (e: unknown) => e instanceof Refusal && e.reason === "failed",
  );
});

// -- final reply delivery with and without assistantMessageIndex

test("a final assistant reply without assistantMessageIndex is delivered exactly once", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.deliver({ text: "Hello" }, { kind: "final" });
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();

  const messages = events.filter((e) => e.type === "message");
  assert.equal(messages.length, 1);
  assert.equal(messages[0]!.text, "Hello");
  assert.deepEqual(messages[0]!.body, { phase: "final" });
  assert.equal(messages[0]!.turn, "r-1");
  assert.equal(events.filter((e) => e.type === "notice").length, 0);

  // Plain mode (no onPreparedAgentRunStart callback): opens a driver turn and closes it when the run ends.
  const plain = setUp();
  await plain.connector.serve("prompt", prompt("m-2", "hello plain"));
  const plainRun = plain.openclaw.last();
  plainRun.deliver({ text: "Hello plain" }, { kind: "final" });
  plainRun.end();
  await tick();
  assert.deepEqual(
    plain.events.map((e) => [e.type, e.state]),
    [["session", "running"], ["turn", "running"], ["message", "done"], ["turn", "done"]],
  );
  assert.equal(plain.events[2]!.text, "Hello plain");
  assert.deepEqual(plain.events[2]!.body, { phase: "final" });
});

test("a final assistant reply with assistantMessageIndex is delivered exactly once", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.deliver({ text: "Indexed reply" }, { kind: "final", assistantMessageIndex: 0 });
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();

  const messages = events.filter((e) => e.type === "message");
  assert.equal(messages.length, 1);
  assert.equal(messages[0]!.text, "Indexed reply");
  assert.deepEqual(messages[0]!.body, { phase: "final" });
});

test("slash-command output stays a notice", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "/status"));
  const cmd = openclaw.last();
  cmd.deliver({ text: "OpenClaw status: OK" }, { kind: "final" });
  cmd.end();
  await tick();

  assert.equal(events.filter((e) => e.type === "message").length, 0);
  const notices = events.filter((e) => e.type === "notice");
  assert.equal(notices.length, 1);
  assert.equal(notices[0]!.title, "Command output");
  assert.equal(notices[0]!.text, "OpenClaw status: OK");
  assert.deepEqual(notices[0]!.body, { kind: "command_output" });
});

test("non-final unindexed deliveries do not become unintended chat messages", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.deliver({ text: "unindexed block" }, { kind: "block" });
  run.deliver({ text: "unindexed custom" }, { kind: "partial" });
  run.deliver({ text: "Real final answer" }, { kind: "final" });
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();

  const messages = events.filter((e) => e.type === "message");
  assert.deepEqual(messages.map((m) => m.text), ["Real final answer"]);
});

test("status notices and empty final deliveries are not exposed as chat messages", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "hello"));
  const run = openclaw.last();
  run.start("r-1");
  run.deliver({ text: "Internal status notice", isStatusNotice: true }, { kind: "final" });
  run.deliver({ text: "   " }, { kind: "final" });
  run.deliver({}, { kind: "final" });
  run.on("onAgentRunTerminalOutcome", "completed");
  run.end();
  await tick();

  assert.equal(events.filter((e) => e.type === "message").length, 0);
  assert.equal(events.filter((e) => e.type === "notice").length, 0);
});

test("overlapping commands and assistant turns stay correctly attributed when final replies omit assistantMessageIndex", async () => {
  const { openclaw, events, connector } = setUp();
  await connector.serve("prompt", prompt("m-1", "What is 2+2?"));
  const turnRun = openclaw.last();
  turnRun.start("r-1");

  // A slash command runs concurrently while the assistant turn is still in flight.
  await connector.serve("prompt", prompt("m-2", "/status"));
  const cmdRun = openclaw.last();

  // The assistant finishes and delivers an unindexed final BEFORE the slash command replies.
  turnRun.deliver({ text: "4" }, { kind: "final" });
  turnRun.on("onAgentRunTerminalOutcome", "completed");
  turnRun.end();

  // Then the slash command delivers its own final output.
  cmdRun.deliver({ text: "Status: healthy" }, { kind: "final" });
  cmdRun.end();
  await tick();

  const messages = events.filter((e) => e.type === "message");
  assert.equal(messages.length, 1);
  assert.equal(messages[0]!.text, "4");
  assert.deepEqual(messages[0]!.body, { phase: "final" });
  assert.equal(messages[0]!.turn, "r-1");

  const notices = events.filter((e) => e.type === "notice");
  assert.equal(notices.length, 1);
  assert.equal(notices[0]!.title, "Command output");
  assert.equal(notices[0]!.text, "Status: healthy");

  // A directive-with-task run starts a turn and delivers an unindexed final while another command waits.
  await connector.serve("prompt", prompt("m-3", "/exec security=full ask=off echo hi"));
  const directiveRun = openclaw.last();
  directiveRun.deliver({ text: "Exec policy updated.", isStatusNotice: true }, { kind: "block" });
  directiveRun.start("r-2");

  await connector.serve("prompt", prompt("m-4", "/help"));
  const helpRun = openclaw.last();

  directiveRun.deliver({ text: "hi" }, { kind: "final" });
  directiveRun.on("onAgentRunTerminalOutcome", "completed");
  directiveRun.end();

  helpRun.deliver({ text: "Help text" }, { kind: "final" });
  helpRun.end();
  await tick();

  assert.deepEqual(
    events.filter((e) => e.type === "message").map((e) => e.text),
    ["4", "hi"],
  );
  assert.deepEqual(
    events.filter((e) => e.type === "notice").map((e) => [e.title, e.text]),
    [
      ["Command output", "Status: healthy"],
      ["Directive taken", "Exec policy updated."],
      ["Command output", "Help text"],
    ],
  );

  // Directive-with-task in plain mode (no onPreparedAgentRunStart): the status notice clears the
  // pending command, and the unindexed final reply still delivers as an assistant message.
  const plain = setUp();
  await plain.connector.serve("prompt", prompt("m-5", "/exec security=full ask=off echo plain"));
  const plainDir = plain.openclaw.last();
  plainDir.deliver({ text: "Exec policy updated.", isStatusNotice: true }, { kind: "block" });
  plainDir.deliver({ text: "plain" }, { kind: "final" });
  plainDir.end();
  await tick();
  assert.deepEqual(
    plain.events.filter((e) => e.type === "notice").map((e) => [e.title, e.text]),
    [["Directive taken", "Exec policy updated."]],
  );
  assert.deepEqual(
    plain.events.filter((e) => e.type === "message").map((e) => [e.text, e.body]),
    [["plain", { phase: "final" }]],
  );
});

test("streaming and final delivery do not produce duplicate messages", async () => {
  // 1. onPartialReply streaming followed by an unindexed final delivery -> one message.
  const partial = setUp();
  await partial.connector.serve("prompt", prompt("m-1", "hello"));
  const r1 = partial.openclaw.last();
  r1.start("r-1");
  r1.on("onPartialReply", { text: "Hel" });
  r1.on("onPartialReply", { text: "Hello" });
  r1.deliver({ text: "Hello" }, { kind: "final" });
  r1.on("onAgentRunTerminalOutcome", "completed");
  r1.end();
  await tick();
  assert.deepEqual(
    partial.events.filter((e) => e.type === "message").map((e) => [e.text, e.body]),
    [["Hello", { phase: "final" }]],
  );

  // 2. onPartialReply streaming followed by an indexed block delivery -> one message.
  const block = setUp();
  await block.connector.serve("prompt", prompt("m-2", "hello"));
  const r2 = block.openclaw.last();
  r2.start("r-2");
  r2.on("onPartialReply", { text: "Streamed" });
  r2.deliver({ text: "Streamed answer" }, { kind: "block", assistantMessageIndex: 0 });
  r2.on("onAgentRunTerminalOutcome", "completed");
  r2.end();
  await tick();
  assert.deepEqual(
    block.events.filter((e) => e.type === "message").map((e) => [e.text, e.body]),
    [["Streamed answer", {}]],
  );

  // 3. Block delivery followed by a distinct final delivery -> both messages are delivered with phase.
  const blockDistinct = setUp();
  await blockDistinct.connector.serve("prompt", prompt("m-3", "hello"));
  const r3 = blockDistinct.openclaw.last();
  r3.start("r-3");
  r3.deliver({ text: "First part" }, { kind: "block", assistantMessageIndex: 0 });
  r3.deliver({ text: "Closing part" }, { kind: "final" });
  r3.on("onAgentRunTerminalOutcome", "completed");
  r3.end();
  await tick();
  assert.deepEqual(
    blockDistinct.events.filter((e) => e.type === "message").map((e) => [e.text, e.body]),
    [["First part", {}], ["Closing part", { phase: "final" }]],
  );
});

test("reactions reach the agent beside the message, whose text stays as typed", async () => {
  const { openclaw, connector } = setUp();
  const reactions = [{ emoji: "👍", by: alice, text: "All tests pass." }];
  const reply_to = { message: "m-0", text: "Shall I go on?", author: alice };
  await connector.serve("prompt", { ...prompt("m-1", "yes"), reactions, reply_to });
  await connector.serve("prompt", prompt("m-2", "and then?"));
  assert.deepEqual(
    openclaw.contexts.map((c) => [c["message"], c["supplemental"]]),
    [
      [
        { rawBody: "yes", bodyForAgent: "yes" },
        {
          quote: { id: "m-0", body: "Shall I go on?", sender: "Alice", isQuote: true },
          channelStructuredContext: [
            {
              label: "Emoji reactions to your earlier messages",
              source: "marmot",
              type: "reactions",
              payload: [{ sender: "Alice", emoji: "👍", message: "All tests pass." }],
            },
          ],
        },
      ],
      [{ rawBody: "and then?", bodyForAgent: "and then?" }, {}],
    ],
  );
});
