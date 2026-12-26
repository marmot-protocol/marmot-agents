// The plugin as OpenClaw loads it (src/index.ts), with the plugin SDK's modules replaced by
// test/sdk-stub.ts and a fake core on a real Unix socket: OpenClaw's calls on the channel's own
// adapters, end to end to the core. Every value here is made up.

import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { eventMessageProblems, problems } from "./protocol.ts";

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

/** How the fake core answers a `send_file`: done, refused, or by closing the socket. */
type Answer = "sent" | "refused" | "close";

/**
 * A fake core: it welcomes the plugin, keeps every line it is sent, and answers each `send_file`. Every
 * line either way is checked against the core's own schema (`fixtures/socket`); what is not as the core's
 * types say is kept in `invalid`.
 */
async function fakeCore(dir: string) {
  const lines: Json[] = [];
  const invalid: string[] = [];
  const state = { answer: "sent" as Answer, welcomed: false };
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
          reply({ result: { core: { version: "0" }, agent: { name: "a" } } });
          state.welcomed = true;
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

async function until(done: () => boolean): Promise<void> {
  const deadline = Date.now() + 5000;
  while (!done()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 5));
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
    assert.deepEqual(object(hello!["params"])["connector"], { name: "marmot-agent-openclaw", version: "0.2.0" });
    await new Promise((r) => setTimeout(r, 20));

    // The core refuses the file: the caption went first, as the agent's words, and the send fails.
    core.state.answer = "refused";
    await assert.rejects(media({ to: "marmot:c-1", text: "The chart you asked for", mediaUrl: "/work/chart.png" }));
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

    // The core goes while the file is asked for: the send fails.
    core.state.answer = "close";
    await assert.rejects(media({ to: "marmot:c-1", mediaUrl: "/work/late.png" }));
    abort.abort();
    await running;
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the agent looks its other chats up only from the chat the core last called the owner's own", async () => {
  delete process.env["MARMOT_AGENT_HOME"];
  // OpenClaw calls a hook only for the tools its matcher names.
  type Hook = (event: Json, context: Json) => Promise<Json | undefined>;
  let looks = async (_from: string): Promise<boolean> => assert.fail("the plugin registered no hook");
  const register = entry["registerFull"] as (api: unknown) => void;
  register({
    on: (name: string, hook: Hook, { matcher }: { matcher: string[] }) => {
      assert.equal(name, "before_tool_call");
      assert.ok(matcher.includes("sessions_list"));
      looks = async (from) => (await hook({ toolName: "sessions_list", params: {} }, { sessionKey: from, requester: { channel: "marmot" } })) === undefined;
    },
  });
  const chat = (id: string) => `agent:main:marmot:group:${id}`;
  const helper = "agent:main:subagent:h-1"; // test/sdk-stub.ts says that c-1 started it

  const dir = mkdtempSync(join(tmpdir(), "marmot-openclaw-"));
  const core = await fakeCore(dir);
  const abort = new AbortController();
  const hears = (id: string, owners?: true) =>
    core.ask("prompt", {
      message: `m-${core.lines.length}`,
      chat: { id, group: owners === undefined },
      sender: { id: "u-1", name: "Alice" },
      text: "Hello",
      attachments: [],
      ...(owners && { owners_chat: owners }),
    });
  try {
    assert.equal(await looks(chat("c-1")), false, "no core is connected");
    const running = startAccount({ cfg: { channels: { marmot: { home: dir } } }, accountId: "default", channelRuntime: {}, abortSignal: abort.signal });
    await until(() => core.state.welcomed);
    assert.equal(await looks(chat("c-1")), false, "the core has said nothing of the chat yet");

    await hears("c-1", true);
    await hears("c-2");
    assert.deepEqual([await looks(chat("c-1")), await looks(helper), await looks(chat("c-2"))], [true, true, false]);

    // Somebody joined the owner's chat. An older core says nothing either.
    await hears("c-1");
    assert.deepEqual([await looks(chat("c-1")), await looks(helper)], [false, false]);

    await hears("c-1", true);
    assert.equal(await looks(chat("c-1")), true);
    abort.abort();
    await running;
    assert.equal(await looks(chat("c-1")), false, "the core has gone");
    assert.deepEqual(core.invalid, [], "every line either way is as the core's types say");
  } finally {
    abort.abort();
    core.close();
    rmSync(dir, { recursive: true, force: true });
  }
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
