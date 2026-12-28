// The plugin as OpenClaw loads it (src/index.ts), with the plugin SDK's modules replaced by
// test/sdk-stub.ts and a fake core on a real Unix socket: OpenClaw's calls on the channel's own
// adapters, end to end to the core. Every value here is made up.

import assert from "node:assert/strict";
import { getEventListeners } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test, type TestContext } from "node:test";
import { OWNER } from "../src/scope.ts";
import { eventMessageProblems, problems } from "./protocol.ts";
import { PlatformMessageNotDispatchedError } from "./sdk-stub.ts";

registerHooks({
  resolve(specifier, context, next) {
    if (specifier.startsWith("openclaw/plugin-sdk/")) return { url: new URL("./sdk-stub.ts", import.meta.url).href, shortCircuit: true };
    return next(specifier, context);
  },
});

type Json = Record<string, unknown>;
const entry = (await import("../src/index.ts")).default as unknown as Json;
const base = object(object(entry["plugin"])["base"]);
type Send = (params: Json) => Promise<Json>;
const { text, media, payload } = object(object(base["message"])["send"]) as { text: Send; media: Send; payload: Send };
const startAccount = object(base["gateway"])["startAccount"] as (ctx: Json) => Promise<void>;

function object(value: unknown): Json {
  return typeof value === "object" && value !== null ? (value as Json) : {};
}

/** OpenClaw's home, where the plugin keeps its session counts: a new one for each test, and never the real one. */
let openclawHome: string;
beforeEach(() => {
  openclawHome = mkdtempSync(join(tmpdir(), "marmot-openclaw-home-"));
  mkdirSync(join(openclawHome, ".openclaw"));
  process.env["OPENCLAW_HOME"] = openclawHome;
});
afterEach(() => rmSync(openclawHome, { recursive: true, force: true }));

/** How the fake core answers a `send_file`: done, refused, or by closing the socket. */
type Answer = "sent" | "refused" | "close";

/** How the core refuses a hello, by its error's code (`fixtures/socket/examples.json`). */
const REFUSALS = {
  "-32001": "the core speaks marmot.agent-control.v3",
  "-32002": "not this agent's token",
  "-32602": "capabilities missing or invalid",
};

/** How the fake core answers a hello: with a welcome, a refusal, or by closing the socket. */
type Hello = "welcome" | keyof typeof REFUSALS | "close";

/**
 * A fake core: it answers the plugin's hello, keeps every line it is sent, and answers each `send_file`. Every
 * line either way is checked against the core's own schema (`fixtures/socket`); what is not as the core's
 * types say is kept in `invalid`.
 */
async function fakeCore(dir: string) {
  const lines: Json[] = [];
  const invalid: string[] = [];
  const state = { answer: "sent" as Answer, welcomed: false, hello: "welcome" as Hello };
  const sockets: Socket[] = [];
  const server = createServer((socket) => {
    sockets.push(socket);
    let buffered = "";
    socket.on("data", (data) => {
      buffered += data.toString("utf8");
      let at;
      while ((at = buffered.indexOf("\n")) !== -1) {
        const m = JSON.parse(buffered.slice(0, at)) as Json;
        buffered = buffered.slice(at + 1);
        lines.push(m);
        const found = m["method"] === "event" ? eventMessageProblems(m) : problems("FromConnector", m);
        for (const p of found) invalid.push(`from the plugin: ${p}`);
        const reply = (body: Json) => {
          const answer = { jsonrpc: "2.0", id: m["id"], ...body };
          for (const p of problems("FromCore", answer)) invalid.push(`from the core: ${p}`);
          socket.write(JSON.stringify(answer) + "\n");
        };
        if (m["method"] === "hello") {
          if (state.hello === "welcome") {
            reply({ result: { core: { version: "0" }, agent: { name: "a" } } });
            state.welcomed = true;
            continue;
          }
          // The core closes the connection of a connector it refuses.
          if (state.hello !== "close") reply({ error: { code: Number(state.hello), message: REFUSALS[state.hello] } });
          socket.end();
        } else if (m["method"] === "send_file") {
          if (state.answer === "sent") reply({ result: {} });
          else if (state.answer === "refused") {
            reply({ error: { code: -32000, message: "not_allowed", data: { reason: "not_allowed", detail: "The file is outside the folders the agent may send files from." } } });
          } else socket.destroy();
        }
      }
    });
  });
  mkdirSync(join(dir, "socket"));
  writeFileSync(join(dir, "connector.token"), "a-token\n");
  await new Promise<void>((r) => server.listen(join(dir, "socket", "marmot-agent.sock"), r));
  /** Asks the plugin something, and waits for its answer. */
  const ask = async (method: string, params: Json) => {
    const request = { jsonrpc: "2.0", id: lines.length, method, params };
    for (const p of problems("FromCore", request)) invalid.push(`from the core: ${p}`);
    sockets.at(-1)!.write(JSON.stringify(request) + "\n");
    await until(() => lines.some((m) => m["id"] === request.id && m["method"] === undefined));
  };
  return { lines, invalid, state, ask, close: () => (sockets.forEach((s) => s.destroy()), server.close()) };
}

/**
 * What a send that fails tells OpenClaw: that nothing has gone, so it may try "again" or "never" need to, or "nothing" of
 * the kind, as something may have gone. Then OpenClaw doesn't try again either.
 */
async function told(send: Promise<Json>): Promise<string> {
  const error = await send.then(() => assert.fail("it was sent"), (e: unknown) => e);
  assert.ok(error instanceof Error);
  if (!(error instanceof PlatformMessageNotDispatchedError)) return "nothing";
  return error.retryable ? "again" : "never";
}

/** Waits in real time, also in a test that has set the clock itself. */
async function until(done: () => boolean): Promise<void> {
  const deadline = performance.now() + 5000;
  while (!done()) {
    if (performance.now() > deadline) throw new Error("timed out");
    await new Promise((r) => setImmediate(r));
  }
}

test("what OpenClaw sends through the channel goes to the core, a caption before its file, and fails when it cannot", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  try {
    // Not connected yet: each send fails, and OpenClaw says so.
    await assert.rejects(text({ to: "marmot:c-1", text: "Good morning" }), /not connected to the core/);
    await assert.rejects(media({ to: "marmot:c-1", text: "A chart", mediaUrl: "/work/chart.png" }), /not connected to the core/);
    await assert.rejects(payload({ to: "marmot:c-1", payload: { text: "Good morning" } }), /not connected to the core/);

    const running = startAccount({ cfg: { channels: { marmot: { home: dir } } }, accountId: "default", channelRuntime: {}, abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    await until(() => core.lines.length > 0 && core.lines.at(-1)!["method"] === "hello");
    const hello = core.lines.find((m) => m["method"] === "hello");
    assert.deepEqual(object(hello!["params"])["connector"], { name: "marmot-agent-openclaw", version: "0.3.0" });
    await new Promise((r) => setTimeout(r, 20));

    // The core refuses the file: the caption went first, as the agent's words, and the send fails.
    core.state.answer = "refused";
    assert.equal(await told(media({ to: "marmot:c-1", text: "The chart you asked for", mediaUrl: "/work/chart.png" })), "nothing");
    const asked = core.lines.findIndex((m) => m["method"] === "send_file");
    const said = core.lines.findIndex((m) => m["method"] === "event" && object(m["params"])["type"] === "message");
    assert.ok(said !== -1 && asked !== -1 && said < asked, "the caption goes before the file");
    assert.equal(object(core.lines[said]!["params"])["text"], "The chart you asked for");
    assert.deepEqual(core.lines[asked]!["params"], { chat: "c-1", path: "/work/chart.png" });

    // The core sends it: only then is there a receipt.
    core.state.answer = "sent";
    const receipt = await media({ to: "marmot:c-1", text: "", mediaUrl: "report.pdf" });
    assert.ok(typeof object(receipt["receipt"])["primaryPlatformMessageId"] === "string");
    assert.deepEqual(core.lines.filter((m) => m["method"] === "send_file").at(-1)!["params"], { chat: "c-1", path: "/workspaces/main/report.pdf" });
    assert.equal(core.lines.filter((m) => m["method"] === "event").length, 1, "no caption, no words");

    // Text alone, plain or in a payload, goes as the agent's words.
    for (const sent of [await text({ to: "marmot:c-1", text: "Good morning" }), await payload({ to: "marmot:c-1", payload: { text: "Good night" } })]) {
      assert.ok(typeof object(sent["receipt"])["primaryPlatformMessageId"] === "string");
    }
    await until(() => core.lines.filter((m) => m["method"] === "event").length === 3);
    assert.deepEqual(
      core.lines.filter((m) => m["method"] === "event").slice(1).map((m) => [object(m["params"])["chat"], object(m["params"])["type"], object(m["params"])["text"]]),
      [["c-1", "message", "Good morning"], ["c-1", "message", "Good night"]],
    );

    // The core goes while the file is asked for, and may have sent it.
    core.state.answer = "close";
    assert.equal(await told(media({ to: "marmot:c-1", mediaUrl: "/work/late.png" })), "nothing");
    abort.abort();
    await running;
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

/** The plugin while no core takes it: its home, what it says in OpenClaw's log, and a clock that the test moves on. */
function away(t: TestContext) {
  delete process.env["MARMOT_AGENT_HOME"];
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const said: string[] = [];
  t.mock.method(console, "error", (line: string) => void said.push(line.replace("marmot-agent-openclaw: ", "")));
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const abort = new AbortController();
  // A test that fails would otherwise never end, as the plugin goes on trying to connect.
  t.after(() => abort.abort());
  /** Starts the account, and gives back whether OpenClaw's call of it is over. */
  const start = () => {
    let over = false;
    const cfg = { channels: { marmot: { home: dir } } };
    void startAccount({ cfg, accountId: "default", channelRuntime: {}, abortSignal: abort.signal }).then(() => (over = true));
    return () => over;
  };
  /** Lets the time go by until a wait of the plugin's is over, and gives back how many seconds that was. */
  const wait = async () => {
    const from = Date.now();
    await until(() => (t.mock.timers.runAll(), Date.now() > from));
    return (Date.now() - from) / 1000;
  };
  return { said, dir, abort, start, wait, listeners: () => getEventListeners(abort.signal, "abort").length };
}

test("the plugin says why it cannot connect, by kind only, and again only when that changes", async (t) => {
  const { said, dir, abort, start, wait } = away(t);
  const over = start();
  let core!: Awaited<ReturnType<typeof fakeCore>>;
  t.after(() => core?.close());
  for (const [change, why] of [
    [() => undefined, "its token could not be read: ENOENT"],
    [() => writeFileSync(join(dir, "connector.token"), "a-token\n"), "its socket could not be opened: ENOENT"],
    [async () => void ((core = await fakeCore(dir)).state.hello = "-32001"), "it speaks another protocol version"],
    [() => (core.state.hello = "-32002"), "it refused the token"],
    [() => (core.state.hello = "-32602"), "it refused the hello: -32602"],
    [() => (core.state.hello = "close"), "the connection closed"],
  ] as [() => unknown, string][]) {
    await change();
    while (said.length === 0) await wait();
    // Three more waits: two more tries have failed in the same way.
    for (let n = 0; n < 3; n += 1) await wait();
    assert.deepEqual(said.splice(0), [`could not connect to the core (${why})`]);
  }

  core.state.hello = "welcome";
  await until(() => (t.mock.timers.runAll(), said.length > 0));
  assert.deepEqual(said.splice(0), ["connected to the core"]);
  core.close();
  for (let n = 0; n < 4; n += 1) await wait();
  assert.deepEqual(said.splice(0), ["the core closed the socket", "could not connect to the core (its socket could not be opened: ENOENT)"]);
  abort.abort();
  await until(over);
  assert.deepEqual(said, [], "a stop is no failure");
});

test("the longer the core is away, the less often the plugin tries, and no try leaves a listener behind", async (t) => {
  const { said, dir, abort, start, wait, listeners } = away(t);
  const core = await fakeCore(dir);
  t.after(() => core.close());
  const over = start();
  const waits = async (tries: number) => {
    const seconds: number[] = [];
    while (seconds.length < tries) {
      seconds.push(await wait());
      assert.equal(listeners(), 0, `${seconds.length} tries have left nothing behind`);
    }
    return seconds;
  };

  // The core is back from an upgrade within two minutes, and the agent answers again as soon as before.
  core.state.hello = "-32002";
  assert.deepEqual(await waits(60), Array(60).fill(2));
  assert.deepEqual(await waits(6), [4, 8, 16, 30, 30, 30]);

  // Once it has been connected, the plugin starts again with the short wait.
  core.state.hello = "welcome";
  await until(() => (t.mock.timers.runAll(), said.includes("connected to the core")));
  core.close();
  assert.deepEqual(await waits(3), [2, 2, 2]);

  // OpenClaw's stop ends a wait at once.
  await until(() => listeners() === 1);
  abort.abort();
  await until(over);
  assert.equal(listeners(), 0);
});

for (const when of ["while the plugin connects", "once it is connected"]) {
  test(`OpenClaw's stop ends the connection at once, and the account with it, ${when}`, async (t) => {
    const { said, dir, abort, start, listeners } = away(t);
    const core = await fakeCore(dir);
    t.after(() => core.close());
    const over = start();
    if (when === "once it is connected") await until(() => said.includes("connected to the core"));
    abort.abort();
    // The clock stands still: the plugin waits for nothing more.
    await until(over);
    assert.equal(listeners(), 0);
  });
}

test("half of a character arrives as a replacement character, in the native message too, and all else as it was", async (t) => {
  const { said, dir, abort, start } = away(t);
  const core = await fakeCore(dir);
  t.after(() => core.close());
  const over = start();
  await until(() => said.includes("connected to the core"));
  // Each half of an emoji, as OpenClaw can cut a text to, a whole one, and a text that names a half.
  const words = (text: string) => ({ to: "marmot:c-1", payload: { text, channelData: { [text]: true } } });
  await payload(words("\ude00 cut \ud83d, 😀, \\ud83d"));
  await until(() => core.lines.length > 1);
  const message = object(core.lines[1]!["params"]);
  assert.equal(message["text"], "\ufffd cut \ufffd, 😀, \\ud83d");
  assert.deepEqual(object(message["native"])["payload"], words("\ufffd cut \ufffd, 😀, \\ud83d"));
  assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  abort.abort();
  await until(over);
});

/**
 * The plugin as OpenClaw loads it: whether a tool call from a session runs, what it does when a session ends, and the
 * service that is given the scheduler.
 */
function loaded() {
  type Hook = (event: Json, context: Json) => Promise<Json | undefined>;
  const checks: [string[], Hook][] = [];
  let ends = (_event: Json, _context: Json): unknown => assert.fail("the plugin registered no hook");
  let serve = (_context: Json): void => assert.fail("the plugin registered no service");
  const register = entry["registerFull"] as (api: unknown) => void;
  register({
    on: (name: string, hook: Hook, { matcher }: { matcher: string[] } = { matcher: [] }) => {
      if (name === "session_end") return void (ends = hook);
      assert.equal(name, "before_tool_call");
      checks.push([matcher, hook]);
    },
    registerService: ({ start }: { start: (context: Json) => void }) => {
      serve = start;
    },
  });
  const runs = async (from: string, toolName = "sessions_list", params: Json = {}, runId = "r-1", channel = "marmot"): Promise<boolean> => {
    const [check, ...more] = checks.filter(([matcher]) => matcher.includes(toolName));
    assert.ok(check !== undefined && more.length === 0, "OpenClaw calls a hook only for the tools its matcher names");
    // OpenClaw takes every call here for its owner's.
    const requester = { channel, senderId: OWNER, senderIsOwner: true };
    return (await check[1]({ toolName, params }, { sessionKey: from, runId, requester })) === undefined;
  };
  return { runs, ends, serve };
}

const chat = (id: string) => `agent:main:marmot:group:${id}`;

/** What OpenClaw's reply dispatcher is given for a message. */
interface Dispatch {
  ctx: Json;
  dispatcherOptions: { deliver(payload: Json, info: Json): Promise<unknown> };
  replyOptions: { onPreparedAgentRunStart(start: Json): void; abortSignal: AbortSignal };
}

/**
 * OpenClaw's channel runtime. It starts a run for each message, here with the message's id, and it goes on until the core
 * has gone. `given` keeps the text of each message.
 */
const gateway = (given: unknown[] = []) => ({
  routing: { resolveAgentRoute: ({ peer }: Json) => ({ agentId: "main", accountId: "default", sessionKey: chat(String(object(peer)["id"])) }) },
  session: { resolveStorePath: () => "/state", recordInboundSession: async () => undefined },
  inbound: {
    ingress: { resolveStable: () => ({ ingress: { admission: "dispatch" } }) },
    buildContext: ({ messageId, message }: Json) => {
      given.push(object(message)["rawBody"]);
      return { messageId };
    },
    run: ({ adapter }: { adapter: { resolveTurn(): { runDispatch(): unknown } } }) => adapter.resolveTurn().runDispatch(),
  },
  reply: {
    dispatchReplyWithBufferedBlockDispatcher: ({ ctx, replyOptions }: Dispatch): Promise<unknown> => {
      replyOptions.onPreparedAgentRunStart({ runId: ctx["messageId"] });
      return new Promise((ends) => replyOptions.abortSignal.addEventListener("abort", ends, { once: true }));
    },
  },
  mentions: {
    // The agent's name, as the settings give it.
    buildMentionRegexes: (cfg: Json, agentId: string) => {
      const { list = [] } = object(cfg["agents"]) as { list?: { id: string; identity: { name: string } }[] };
      return list.filter((agent) => agent.id === agentId).map((agent) => new RegExp(`@?${agent.identity.name}`, "iu"));
    },
  },
});

test("the agent looks its other chats up only while it answers the owner, in the chat the core last called their own", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const { runs } = loaded();
  const looks = (id: string, run: string) => runs(chat(id), "sessions_list", {}, run);

  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  const hears = (message: string, id: string, owners?: true) =>
    core.ask("prompt", {
      message,
      chat: { id, group: owners === undefined },
      sender: { id: "u-1", name: "Alice" },
      text: "Hello",
      attachments: [],
      ...(owners && { owners_chat: owners, from_owner: owners }),
    });
  try {
    assert.equal(await looks("c-1", "m-1"), false, "no core is connected");
    const running = startAccount({ cfg: { channels: { marmot: { home: dir } } }, accountId: "default", channelRuntime: gateway(), abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    assert.equal(await looks("c-1", "m-1"), false, "the core has said nothing of the chat yet");

    await hears("m-1", "c-1", true);
    await hears("m-2", "c-2");
    assert.deepEqual([await looks("c-1", "m-1"), await looks("c-1", "m-2"), await looks("c-2", "m-2")], [true, false, false]);
    const helper = "agent:main:subagent:h-1"; // test/sdk-stub.ts says that c-1 started it
    assert.deepEqual([await runs(helper), await runs(helper, "sessions_history", { sessionKey: chat("c-1") })], [false, true]);

    // Somebody joined the owner's chat. An older core says nothing either.
    await hears("m-3", "c-1");
    assert.deepEqual([await looks("c-1", "m-1"), await looks("c-1", "m-3")], [false, false]);

    // They have left it again.
    await hears("m-4", "c-1", true);
    assert.deepEqual([await looks("c-1", "m-1"), await looks("c-1", "m-4")], [false, true]);
    abort.abort();
    await running;
    assert.equal(await looks("c-1", "m-4"), false, "the core has gone");
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the agent gets OpenClaw's question tool, and its question is answered in the chat by a tap or in words", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const { runs } = loaded();
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  const questions = () => core.lines.map((m) => object(m["params"])).filter((e) => e["type"] === "question");
  const call = { questions: [{ id: "colour", header: "Colour", question: "Which colour?", options: [{ label: "Red" }, { label: "Blue" }] }] };
  const given: unknown[] = [];
  const openclaw = gateway(given);
  openclaw.reply.dispatchReplyWithBufferedBlockDispatcher = async ({ ctx, dispatcherOptions, replyOptions }) => {
    const runId = String(ctx["messageId"]);
    replyOptions.onPreparedAgentRunStart({ runId });
    // OpenClaw gives the agent the tool only in a channel that says it has buttons.
    if (object(base["agentPrompt"])["questionInputMode"] !== "buttons") return;
    assert.ok(await runs(chat("c-1"), "ask_user", call, runId));
    const button = (label: string, what: Json) => ({ label, action: { type: "question", questionId: runId, ...what } });
    const buttons = [button("Red", { optionValue: "Red" }), button("Blue", { optionValue: "Blue" }), button("Other…", { intent: "custom-input" })];
    const blocks = [{ type: "text", text: "Which colour?" }, { type: "buttons", buttons }];
    await dispatcherOptions.deliver({ text: "Question for you", presentation: { blocks }, channelData: { askUser: { questionId: runId } } }, { kind: "tool" });
    // The turn goes on once its question is over. Each message starts one, and each turn asks once.
    const turn = given.length;
    await until(() => questions().filter((e) => e["state"] !== "waiting").length === turn);
  };
  // A job writes in the chat too, and nobody could tap an answer to it there. What runs for another channel is not ours.
  const job = "agent:main:cron:report:run:r-1";
  const jobs = async () => [await runs(job, "ask_user", call), await runs(job, "ask_user", call, "r-1", "telegram")];
  try {
    assert.deepEqual(await jobs(), [false, true], "no core is connected");
    const running = startAccount({ cfg: { channels: { marmot: { home: dir } } }, accountId: "default", channelRuntime: openclaw, abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    const by = { id: "u-1", name: "Alice" };
    const says = (message: string, text: string) => core.ask("prompt", { message, chat: { id: "c-1", group: true }, sender: by, text, attachments: [] });
    await says("m-1", "Paint the door");
    await until(() => questions().length === 1);
    await core.ask("answer", { request: "r-1", item: questions()[0]!["item"], by, given: { questions: [{ question: "colour", options: ["o1"], text: null }] } });
    await says("m-2", "Paint the wall");
    await until(() => questions().length === 3);
    await says("m-3", "Green");
    await until(() => questions().length === 4);
    assert.deepEqual(questions().map((e) => [e["state"], object(e["body"])["answer"]]), [
      ["waiting", undefined],
      ["done", [{ question: "colour", options: ["o1"] }]],
      ["waiting", undefined],
      ["done", [{ question: "colour", text: "Green" }]],
    ]);
    assert.deepEqual(given, ["Paint the door", "Paint the wall"], "words that answer are no message of their own");
    assert.deepEqual(await jobs(), [false, true]);
    abort.abort();
    await running;
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a session that OpenClaw ends is over in its chat, and each session offers the levels of the model it uses", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const { ends } = loaded();
  const over = () => ends({ sessionKey: chat("c-1"), reason: "idle" }, { sessionKey: chat("c-1") });
  assert.equal(over(), undefined, "no core is connected");

  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  try {
    const running = startAccount({ cfg: { channels: { marmot: { home: dir } } }, accountId: "default", channelRuntime: gateway(), abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    for (const id of ["c-1", "c-2"]) {
      await core.ask("prompt", { message: `m-${id}`, chat: { id, group: true }, sender: { id: "u-1", name: "Alice" }, text: "Hello", attachments: [] });
    }
    over();
    const sessions = () => core.lines.map((m) => object(m["params"])).filter((e) => e["type"] === "session");
    await until(() => sessions().some((e) => e["state"] === "done"));
    assert.deepEqual(sessions().map((e) => [e["session"], e["state"]]), [
      [chat("c-1"), "running"],
      [chat("c-2"), "running"],
      [chat("c-1"), "done"],
      [`${chat("c-1")}#2`, "running"],
    ]);
    assert.deepEqual(JSON.parse(readFileSync(join(openclawHome, ".openclaw", "marmot-sessions.json"), "utf8")), { [chat("c-1")]: 2, [chat("c-2")]: 1 });
    // It asks as OpenClaw's own chat menus do: for the session's model, for what runs it, and with the models known.
    const levels = (e: Json) => (object(e["body"])["settings"] as Json[]).find((setting) => setting["id"] === "think")!["options"];
    assert.deepEqual(sessions().slice(0, 2).map(levels), [
      ["p", "the model of main", `what runs the model of main in ${chat("c-1")}`, "the models in /agents/main"],
      ["p", "m2", `what runs m2 in ${chat("c-2")}`, "the models in /agents/main"],
    ]);
    abort.abort();
    await running;
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("OpenClaw's scheduler says in which chat a job was made, also after the job has gone", async () => {
  const { runs, serve } = loaded();
  const run = "agent:main:cron:0b7f:run:r-1";
  const writes = (from: string, to: string) => runs(from, "sessions_send", { sessionKey: chat(to), message: "Hello" });
  await assert.rejects(writes(run, "c-1"), /does not know this job/, "the plugin has no scheduler yet");

  let jobs: Json[] = [{ id: "0B7F", owner: { agentId: "main", sessionKey: chat("c-1") } }, { id: "by-hand" }];
  const list = async (options: Json) => (options["includeDisabled"] === true ? jobs : []);
  serve({ getCron: () => ({ list }) });
  assert.deepEqual([await writes(run, "c-1"), await writes(run, "c-2")], [true, false]);
  assert.equal(await runs(run), false, "no core has said who wrote last in the job's chat");
  assert.equal(await writes("agent:main:cron:by-hand:run:r-1", "c-2"), true, "one that was made in no chat is its operator's");
  await assert.rejects(writes("agent:main:cron:other:run:r-1", "c-2"), /does not know this job/);
  assert.equal(await writes("agent:main:cron:webhook:run:r-1", "c-2"), true, "a webhook's run is no job, and its operator's");

  // A job that runs once is taken away while its run may still go on.
  jobs = [];
  assert.deepEqual([await writes(run, "c-1"), await writes(run, "c-2")], [true, false]);
});

test("OpenClaw may try again what a job's run sent while the core was away, and that try reaches the core", async (t) => {
  const { said, dir, abort, start } = away(t);
  let jobs: Json[] = [{ id: "report" }];
  loaded().serve({ getCron: () => ({ list: async () => jobs }) });
  const job = { to: "marmot:c-1", sessionKey: "agent:main:cron:report:run:r-1" };
  const sends = [
    () => text({ ...job, text: "Good morning" }),
    () => media({ ...job, text: "A chart", mediaUrl: "/work/chart.png" }),
    () => payload({ ...job, payload: { text: "Good night" } }),
  ];
  for (const send of sends) assert.equal(await told(send()), "again");

  // OpenClaw may have deleted the job by the time it tries again.
  jobs = [];
  const core = await fakeCore(dir);
  t.after(() => core.close());
  const over = start();
  await until(() => said.includes("connected to the core"));
  for (const send of sends) await send();
  // What a webhook makes the agent say comes from a session named like a job's, and OpenClaw's scheduler never knew that job.
  await text({ to: "marmot:c-2", sessionKey: "agent:main:cron:webhook:run:r-1", text: "The build is done" });
  const words = () => core.lines.filter((m) => m["method"] === "event").map((m) => object(m["params"])["text"]);
  await until(() => words().length >= 4);
  assert.deepEqual(words(), ["Good morning", "A chart", "Good night", "The build is done"]);
  assert.equal(core.lines.filter((m) => m["method"] === "send_file").length, 1);
  // A refusal is as final with a core as without one.
  assert.equal(await told(text({ to: "marmot:c-2", sessionKey: chat("c-1"), text: "Good morning" })), "never");

  core.close();
  await until(() => said.includes("the core closed the socket"));
  assert.equal(await told(sends[0]!()), "again");
  abort.abort();
  await until(over);
});

test("of what finds no core, only what names its session is tried again, and only if it may go to its chat", async () => {
  const { serve } = loaded();
  serve({ getCron: () => ({ list: async () => [{ id: "report", owner: { sessionKey: chat("c-1") } }] }) });
  const send = (to: string, sessionKey: string) => told(text({ to, sessionKey, text: "Good morning" }));
  const run = "agent:main:cron:report:run:r-1";
  assert.deepEqual([await send("c-1", run), await send("c-2", run)], ["again", "never"]);
  assert.equal(await send("c-1", "agent:main:cron:other:run:r-1"), "again", "who made the job isn't known now, and may be later");
  assert.deepEqual([await send("c-2", chat("c-1")), await send("c-1", "agent:main:main"), await send("marmot:", "")], ["never", "never", "never"]);
  for (const from of [chat("c-1"), "agent:main:hook:mail", "agent:main:cron:report"]) assert.equal(await send("c-1", from), "again", from);
  // The notice of a failed job, an approval and `openclaw message send` name none, and could come twice or too late.
  assert.equal(await send("c-1", ""), "nothing");
});

test("each chat has a session of its own, also when OpenClaw is set to put every group into one", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const sessions: unknown[] = [];
  const channelRuntime = {
    routing: {
      // OpenClaw's own takes what the call asks for before its setting.
      resolveAgentRoute: ({ cfg, peer, groupScope }: Json) => {
        const scope = groupScope ?? object(object(cfg)["session"])["groupScope"];
        return { agentId: "main", accountId: "default", sessionKey: `agent:main:${scope === "main" ? "main" : `marmot:group:${object(peer)["id"]}`}` };
      },
    },
    inbound: {
      ingress: { resolveStable: () => ({ ingress: { admission: "dispatch" } }) },
      buildContext: ({ route }: Json) => {
        sessions.push(object(route)["routeSessionKey"]);
        throw new Error("the test needs no more than the session");
      },
    },
  };
  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  try {
    const cfg = { channels: { marmot: { home: dir } }, session: { groupScope: "main" } };
    const running = startAccount({ cfg, accountId: "default", channelRuntime, abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    for (const id of ["c-1", "c-2"]) {
      await core.ask("prompt", { message: `m-${id}`, chat: { id, group: true }, sender: { id: "u-1", name: "Alice" }, text: "Hello", attachments: [] });
    }
    assert.deepEqual(sessions, ["agent:main:marmot:group:c-1", "agent:main:marmot:group:c-2"]);
    abort.abort();
    await running;
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a message is held behind what OpenClaw takes as a new session, by default or by its settings, and never a Stop", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  const set = { session: { resetTriggers: ["/fresh", "Start over"] }, agents: { list: [{ id: "main", identity: { name: "Nova" } }] } };
  for (const [settings, chats] of [
    [{}, [["/new", "held", "/stop"], ["/RESET hello", "held", "stop"], ["/news", "goes on"]]],
    [set, [["/Fresh: hello", "held", "@nova stop"], ["Nova start over", "held", "stop"], ["/freshen up", "goes on", "/new", "goes on"]]],
  ] as [Json, string[][]][]) {
    const given: unknown[] = [];
    const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
    const core = await fakeCore(dir);
    const abort = new AbortController();
    try {
      const cfg = { ...settings, channels: { marmot: { home: dir } } };
      const running = startAccount({ cfg, accountId: "default", channelRuntime: gateway(given), abortSignal: abort.signal });
      await until(() => core.state.welcomed);
      for (const [c, said] of chats.entries()) {
        given.length = 0;
        for (const [n, text] of said.entries()) {
          await core.ask("prompt", { message: `m-${c}-${n}`, chat: { id: `c-${c}`, group: true }, sender: { id: "u-1", name: "Alice" }, text, attachments: [] });
        }
        assert.deepEqual(given, said.filter((text) => text !== "held"));
      }
      abort.abort();
      await running;
      assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
    } finally {
      abort.abort();
      core.close();
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

test("OpenClaw is given one name for a chat, however it wrote it", async () => {
  // By this name OpenClaw sees that a reply repeats what the message tool has said in the same chat, and drops it.
  const messaging = object(base["messaging"]);
  const normalize = messaging["normalizeTarget"] as (raw: string) => string | undefined;
  const resolve = object(messaging["targetResolver"])["resolveTarget"] as (params: Json) => Promise<Json | null>;
  for (const name of ["c-1", "marmot:c-1", "channel:c-1", "group:c-1"]) {
    assert.equal(normalize(name), "c-1");
    assert.equal((await resolve({ input: name }))!["to"], "c-1");
  }
  assert.equal(normalize("marmot:"), undefined);
  assert.equal(await resolve({ input: "marmot:" }), null);
});

test("conformance-sdk exports every plugin SDK symbol that sdk-stub exports", async () => {
  const stub = await import("./sdk-stub.ts");
  const conformance = await import("./conformance-sdk.ts");
  const missing = Object.keys(stub).filter((name) => !(name in conformance));
  assert.deepEqual(missing, [], "test/conformance-sdk.ts must export every openclaw/plugin-sdk symbol");
});
