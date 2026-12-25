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
  return { lines, invalid, state, close: () => (sockets.forEach((s) => s.destroy()), server.close()) };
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
