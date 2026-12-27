/**
 * The OpenClaw plugin for marmot-agent: a channel named `marmot` that runs inside OpenClaw and connects
 * it to the core over the local socket (D-005, `docs/design/drivers.md`).
 *
 * This is the one file that touches OpenClaw's plugin SDK. It is modelled on the recorder in
 * `tools/record/openclaw/plugin/index.js`, whose calls the recordings hold. The rest is in
 * `connector.ts`, which OpenClaw reaches through a {@link Port}.
 *
 * The agent's home is `MARMOT_AGENT_HOME`, or the channel's `home` setting: the socket is
 * `socket/marmot-agent.sock` there and the token `connector.token` (`Endpoint::in_home` in
 * `crates/marmot-agent/src/socket.rs`). The plugin keeps how many sessions each OpenClaw session key has
 * named in `marmot-sessions.json`, in OpenClaw's state folder. It logs errors by kind only: never a
 * message, a prompt, a key or a path (D-071).
 *
 * A file OpenClaw delivers to a Marmot chat, with a reply or through the channel's outbound media send, is
 * handed to the core to send (`connector.ts`, D-090). The channel says it takes media, so OpenClaw hands
 * it over rather than leaving it out.
 */

import { readFileSync, writeFileSync, renameSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { randomBytes } from "node:crypto";

import { createChatChannelPlugin, defineChannelPluginEntry } from "openclaw/plugin-sdk/channel-core";
import { defineChannelMessageAdapter } from "openclaw/plugin-sdk/channel-outbound";
import { PlatformMessageNotDispatchedError } from "openclaw/plugin-sdk/error-runtime";
import { hasControlCommand, shouldComputeCommandAuthorized } from "openclaw/plugin-sdk/command-detection";
import { isAbortRequestText } from "openclaw/plugin-sdk/command-primitives-runtime";
import { resolveApprovalOverGateway } from "openclaw/plugin-sdk/approval-gateway-runtime";
import { questionGatewayRuntime } from "openclaw/plugin-sdk/question-gateway-runtime";
import { getSessionEntryAsync } from "openclaw/plugin-sdk/session-store-runtime";
import { resolveSessionModelRef } from "openclaw/plugin-sdk/model-session-runtime";
import { resolveEffectiveAgentRuntime } from "openclaw/plugin-sdk/command-auth-native";
import { listChatCommands, resolveCommandArgChoices } from "openclaw/plugin-sdk/native-command-registry";
import { buildModelsProviderData } from "openclaw/plugin-sdk/models-provider-runtime";
import { loadPreparedModelCatalog, resolveAgentDir, resolveAgentWorkspaceDir, resolveDefaultAgentId } from "openclaw/plugin-sdk/agent-runtime";
import { saveMediaBuffer } from "openclaw/plugin-sdk/media-store";

import { CAPABILITIES, Connector, type CoreEvent, type Port } from "./connector.ts";
import { fitEvent } from "./fit.ts";
import { redactor, secretsFrom } from "./redact.ts";
import { type Chats, refused, SCOPED_TOOLS, scoped } from "./scope.ts";
import { CoreConnection, HelloRefused, MAX_MESSAGE, notificationSize, type Hello } from "./socket.ts";
import { chatOf } from "./translate.ts";

const ID = "marmot";

function packageVersion(): string {
  try {
    const value = (JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")) as Json)["version"];
    return typeof value === "string" && value.length > 0 ? value : "0.0.0";
  } catch {
    return "0.0.0";
  }
}

const PLUGIN_VERSION = packageVersion();

type Json = Record<string, unknown>;

function say(kind: string): void {
  console.error(`marmot-agent-openclaw: ${kind}`);
}

function object(value: unknown): Json {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Json) : {};
}

function section(cfg: unknown): Json {
  return object(object(object(cfg)["channels"])[ID]);
}

/** OpenClaw's release, from the plugin API once OpenClaw has registered the plugin. */
let openclawVersion = "unknown";

/** The one connector, while connected: OpenClaw's adapter calls go to it. */
let current: Connector | null = null;

// -- the session counts, kept across restarts

function generationsFile(): string {
  return join(process.env["OPENCLAW_HOME"] ?? homedir(), ".openclaw", "marmot-sessions.json");
}

function loadGenerations(): [string, number][] {
  try {
    const read = object(JSON.parse(readFileSync(generationsFile(), "utf8")));
    return Object.entries(read).filter((e): e is [string, number] => typeof e[1] === "number");
  } catch {
    return [];
  }
}

function saveGenerations(generations: [string, number][]): void {
  try {
    const file = generationsFile();
    writeFileSync(`${file}.tmp`, JSON.stringify(Object.fromEntries(generations)) + "\n", { mode: 0o600 });
    renameSync(`${file}.tmp`, file);
  } catch {
    say("the session counts could not be saved");
  }
}

// -- the connection to the core

interface Gateway {
  cfg: Json;
  accountId: string;
  rt: Json;
  abortSignal: AbortSignal;
}

function port(gw: Gateway): Port {
  const { cfg, accountId, rt } = gw;
  /** A function of the channel runtime, by its path, such as `inbound.run`. */
  const fn = (path: string) => {
    let owner: Json = rt;
    let at: unknown = rt;
    for (const key of path.split(".")) {
      owner = object(at);
      at = owner[key];
    }
    if (typeof at !== "function") throw new Error(`OpenClaw's channel runtime has no ${path}`);
    // Called on what holds it, as `rt.inbound.run(…)` would be.
    return (at as (...args: unknown[]) => unknown).bind(owner);
  };
  /** A message without the agent's name, as OpenClaw's settings give it: that is no part of a command. */
  const unnamed = (text: string, agentId: string) =>
    (fn("mentions.buildMentionRegexes")(cfg, agentId) as RegExp[]).reduce((left, name) => left.replace(name, " "), text).trim();
  return {
    // Each chat has a session of its own (D-092, D-222), also when `session.groupScope` puts every group into the agent's
    // main one. Only a binding that says so for a Marmot chat still puts it there.
    route: async (peer) =>
      object(await fn("routing.resolveAgentRoute")({ cfg, channel: ID, accountId, peer, groupScope: "per-group" })),
    ingress: async (params) =>
      object(await fn("inbound.ingress.resolveStable")({ ...params, cfg, accessGroups: cfg["accessGroups"] })),
    context: async (params, ingress) =>
      fn("inbound.buildContext")({ ...params, channelIngress: ingress, resolveSupplementalMedia: true, suppressSelfQuoteBody: false }),
    stageMedia: async (attachment) => {
      const buffer = await readFile(attachment.path);
      return saveMediaBuffer(buffer, attachment.mediaType, "inbound", undefined, attachment.name);
    },
    run: async (t) => {
      const route = t.route;
      const storePath = fn("session.resolveStorePath")(object(cfg["session"])["store"], { agentId: route["agentId"] });
      return fn("inbound.run")({
        channel: ID,
        accountId,
        raw: { messageId: t.messageId },
        log: t.log,
        adapter: {
          ingest: () => ({ id: t.messageId, rawText: t.text, textForAgent: t.text }),
          resolveTurn: () => ({
            channel: ID,
            accountId,
            routeSessionKey: route["sessionKey"],
            storePath,
            ctxPayload: t.ctx,
            recordInboundSession: fn("session.recordInboundSession"),
            record: { groupResolution: { key: `${ID}:group:${t.chat}`, channel: ID, id: t.chat, chatType: "group" } },
            // Without an adoption lifecycle, and through this dispatcher, OpenClaw lets a message wait until the turn
            // that runs has ended. So nobody's words join a turn that has the owner's rights (D-224).
            runDispatchLifecycle: { turnAdoptionLifecycle: undefined, onDispatchSkipped: async () => undefined },
            runDispatch: () =>
              fn("reply.dispatchReplyWithBufferedBlockDispatcher")({
                ctx: t.ctx,
                cfg,
                dispatcherOptions: t.dispatcherOptions,
                replyOptions: t.replyOptions,
              }),
          }),
        },
      });
    },
    resolveApproval: (params) => resolveApprovalOverGateway({ ...params, cfg }),
    resolveQuestion: (params) => questionGatewayRuntime.resolveOption({ ...params, cfg }),
    onQuestionOver: (questionId, finalize) => questionGatewayRuntime.registerChannelDelivery({ questionId, deliveryId: ID, finalize }),
    sessionEntry: (params) => getSessionEntryAsync(params),
    jobMaker,
    forbidden,
    hasControlCommand: (text) => hasControlCommand(text, cfg),
    mayHoldCommand: (text) => shouldComputeCommandAuthorized(text, cfg),
    // As OpenClaw's `resolveSessionResetCommand` does, which the SDK does not export: the message starts with one of the
    // words set as `session.resetTriggers`, in any case.
    startsSession: (text, agentId) => {
      const set = object(cfg["session"])["resetTriggers"];
      const words: unknown[] = Array.isArray(set) && set.length > 0 ? set : ["/new", "/reset"];
      const said = unnamed(text, agentId).toLowerCase();
      return words.some((word) => {
        const start = String(word).trim().toLowerCase();
        return said.startsWith(start) && /^(\s|:|$)/.test(said.slice(start.length));
      });
    },
    stops: (text, agentId) => isAbortRequestText(unnamed(text, agentId)),
    // As OpenClaw's own chat menus ask: a command whose choices depend on the model gets them for the one that the session
    // uses, and for what runs it.
    commands: async ({ agentId: agent, sessionKey }) => {
      const agentId = String(agent);
      const sessionEntry = await getSessionEntryAsync({ agentId, sessionKey });
      const { provider, model } = resolveSessionModelRef(cfg, sessionEntry, agentId);
      const agentRuntime = resolveEffectiveAgentRuntime({ cfg, provider, modelId: model, agentId, sessionKey, sessionEntry });
      const catalog = await loadPreparedModelCatalog({ config: cfg, agentId, agentDir: resolveAgentDir(cfg, agentId), readOnly: true });
      return listChatCommands().map((command) => {
        const args = command["args"];
        if (!Array.isArray(args)) return command;
        return {
          ...command,
          args: args.map((arg: Json) =>
            typeof arg["choices"] === "function"
              ? { ...arg, choices: "<function>", resolvedChoices: resolveCommandArgChoices({ cfg, provider, model, agentRuntime, catalog, command, arg }) }
              : arg,
          ),
        };
      });
    },
    models: (agentId) => buildModelsProviderData(cfg, agentId),
  };
}

/**
 * Why the plugin could not connect, by kind only (D-071): an error's own words may name a path. In a container `run.sh`
 * passes on only letters, digits, spaces and `._:/-` of it.
 */
function why(error: unknown): string {
  const { code, syscall, name, message } = object(error);
  if (error instanceof HelloRefused) {
    if (code === -32001) return "it speaks another protocol version";
    if (code === -32002) return "it refused the token";
    return typeof code === "number" ? `it refused the hello: ${code}` : String(message);
  }
  if (typeof code !== "string") return String(name);
  return syscall === "connect" ? `its socket could not be opened: ${code}` : `its token could not be read: ${code}`;
}

/**
 * How long the plugin waits after this many tries in a row that failed, in ms. For two minutes it is two seconds, so the
 * agent is back as soon as the core is after an upgrade. Then each wait is twice the last, up to half a minute.
 */
function waitAfter(failed: number): number {
  return Math.min(2_000 * 2 ** Math.max(0, failed - 60), 30_000);
}

/** Connects to the core and serves it until the socket closes. Throws if it cannot connect. */
async function connectOnce(gw: Gateway, home: string, generations: [string, number][]): Promise<void> {
  const token = readFileSync(join(home, "connector.token"), "utf8").trim();
  const core = await CoreConnection.open(join(home, "socket", "marmot-agent.sock"));
  // The whole model key never leaves; its masked form may (D-088).
  const scrub = redactor(secretsFrom(process.env));
  const connector = new Connector({
    port: port(gw),
    channel: ID,
    accountId: gw.accountId,
    version: openclawVersion,
    boot: randomBytes(4).toString("hex"),
    generations,
    saveGenerations,
    send: (event: CoreEvent) => {
      const out: CoreEvent = scrub === null ? event : scrub(event);
      // Too large for a line of the socket: it goes without its native message, and cut if need be (D-033).
      const fitted = fitEvent(out, (e) => notificationSize("event", e), MAX_MESSAGE);
      if (fitted?.did) say(`an event over the size limit was ${fitted.did} (${event.type})`);
      const sent = fitted !== null && core.notify("event", fitted.event);
      if (!sent) say(`an event could not be sent (${event.type})`);
      return sent;
    },
    warn: say,
    sendFile: (chat, path) => core.request("send_file", { chat, path }),
    workspace: (agentId) => {
      try {
        return resolveAgentWorkspaceDir(gw.cfg, agentId ?? resolveDefaultAgentId(gw.cfg));
      } catch {
        return undefined;
      }
    },
  });
  const hello: Hello = {
    connector: { name: "marmot-agent-openclaw", version: PLUGIN_VERSION },
    harness: { name: "openclaw", version: openclawVersion },
    token,
    capabilities: CAPABILITIES,
  };
  const stop = () => core.close();
  gw.abortSignal.addEventListener("abort", stop, { once: true });
  // OpenClaw may have stopped the account while the socket was being opened.
  if (gw.abortSignal.aborted) stop();
  try {
    await core.hello(hello, (method, params) => connector.serve(method, params));
    current = connector;
    say("connected to the core");
    await core.done;
  } finally {
    gw.abortSignal.removeEventListener("abort", stop);
    if (current === connector) current = null;
    // The core ended this connection's turns. Its runs end too, before another connection takes requests:
    // until then the plugin does not connect again, so the core sends it nothing.
    await connector.stopped(10_000, !gw.abortSignal.aborted);
  }
}

async function startAccount(ctx: Json): Promise<void> {
  const gw: Gateway = {
    cfg: object(ctx["cfg"]),
    accountId: typeof ctx["accountId"] === "string" ? ctx["accountId"] : "default",
    rt: object(ctx["channelRuntime"]),
    abortSignal: ctx["abortSignal"] as AbortSignal,
  };
  const setStatus = ctx["setStatus"] as ((s: Json) => void) | undefined;
  const getStatus = ctx["getStatus"] as (() => Json) | undefined;
  setStatus?.({ ...(getStatus?.() ?? {}), accountId: gw.accountId, running: true, lastStartAt: Date.now() });
  const home = process.env["MARMOT_AGENT_HOME"] ?? (section(gw.cfg)["home"] as string | undefined);
  if (!home) throw new Error("marmot: set MARMOT_AGENT_HOME, or channels.marmot.home, to the agent's home");
  // OpenClaw keeps a channel account alive for as long as this promise is pending. The plugin connects,
  // and connects again whenever the core goes, until OpenClaw stops the account.
  let failed = 0;
  /** Why the last try failed, which the log then says already. */
  let said = "";
  while (!gw.abortSignal.aborted) {
    try {
      await connectOnce(gw, home, loadGenerations());
      say("the core closed the socket");
      failed = 0;
      said = "";
    } catch (error) {
      failed += 1;
      const kind = why(error);
      // OpenClaw's stop while the plugin connects is no failure.
      if (kind !== said && !gw.abortSignal.aborted) say(`could not connect to the core (${kind})`);
      said = kind;
    }
    if (gw.abortSignal.aborted) break;
    await new Promise<void>((resolve) => {
      const over = () => {
        clearTimeout(timer);
        gw.abortSignal.removeEventListener("abort", over);
        resolve();
      };
      const timer = setTimeout(over, waitAfter(failed));
      gw.abortSignal.addEventListener("abort", over);
    });
  }
}

// -- the channel

/** OpenClaw asks how to draw an approval: in its own way (null), as the chat it names gets an item for it. */
function drawn(method: string): (params: unknown) => null {
  return (params) => {
    current?.adapterCall(method, params, null);
    return null;
  };
}

/** The parts of the plugin's API that take hooks and services. */
interface Host {
  on(hook: "before_tool_call", handler: (event: unknown, context: unknown) => Promise<unknown>, options: { matcher: string[] }): void;
  on(hook: "session_end", handler: (event: unknown, context: unknown) => void): void;
  registerService(service: { id: string; start(context: { getCron?: () => unknown }): void }): void;
}

/** OpenClaw's scheduler, which the gateway gives to a plugin's service. */
let scheduler: (() => unknown) | undefined;

/** The session each job was made in, as last read. A job may be gone while its run still goes on. */
const makers = new Map<string, string>();

/** See {@link Chats.maker}: the scheduler's `owner` of the job, which OpenClaw's types leave out. */
async function jobMaker(job: string): Promise<string | undefined> {
  const { list } = object(scheduler?.()) as { list?(options: Json): Promise<unknown[]> };
  for (const stored of ((await list?.({ includeDisabled: true })) ?? []).map(object)) {
    makers.set(String(stored["id"]).toLowerCase(), String(object(stored["owner"])["sessionKey"] ?? ""));
  }
  return makers.get(job.toLowerCase());
}

/** With no core connected, no chat is known to be the owner's own. */
const chats: Chats = {
  owners: (chat) => current?.owners(chat) ?? null,
  entry: (session) => getSessionEntryAsync(session),
  maker: jobMaker,
};

/** The agent asks a question. OpenClaw offers the tool for that in every run for a Marmot chat, also where nobody could answer. */
async function asks(event: unknown, context: unknown): Promise<Json | undefined> {
  const { runId, requester } = object(context);
  if (object(requester)["channel"] !== ID) return undefined;
  const questions = object(object(event)["params"])["questions"];
  const blockReason = current === null ? "Not connected to the core." : current.asks(runId, questions);
  return blockReason === null ? undefined : { block: true, blockReason };
}

let outCount = 0;
function receipt(kind: string): Json {
  outCount += 1;
  const id = `marmot-out-${outCount}`;
  return {
    receipt: { primaryPlatformMessageId: id, platformMessageIds: [id], parts: [{ platformMessageId: id, kind, index: 0 }], sentAt: Date.now() },
  };
}

/** See {@link Port.forbidden}. */
const forbidden = (reason: string): Error => new PlatformMessageNotDispatchedError(reason, { cause: undefined, retryable: false });

/**
 * What OpenClaw is told of a send that finds no core, and of which nothing has gone to one. Only after an error of its own,
 * which says so, does OpenClaw send it again. The send is judged all the same: what may never go is not tried again, and
 * who made a job is known by the next try, also if OpenClaw has deleted the job by then.
 */
async function away({ to, sessionKey }: Json): Promise<Error> {
  const key = String(sessionKey ?? "");
  const reason = await refused(key, chatOf(to), [], chats).catch(() => null);
  if (reason !== null) return forbidden(reason);
  const message = "marmot: not connected to the core";
  // What names no session fails as if a part of it may have gone, as it could come twice or too late: the notice of a failed
  // job, which OpenClaw would send once for each try of its own, an approval, and what `openclaw message send` sends
  // (`docs/reference/openclaw-messages.md`, "What OpenClaw does not send again").
  return key === "" ? new Error(message) : new PlatformMessageNotDispatchedError(message, { cause: undefined });
}

/**
 * One of the channel's send calls, by which OpenClaw says what is not a reply. With no core connected, or a
 * file the core refuses, the send fails, and OpenClaw is told.
 */
function sender(method: string, kind: string): (params: unknown) => Promise<Json> {
  return async (params) => {
    const sent = await current?.outbound(method, params, () => receipt(kind));
    if (sent === undefined) throw await away(object(params));
    return sent;
  };
}

function buildPlugin(): unknown {
  const message = defineChannelMessageAdapter({
    id: ID,
    durableFinal: { capabilities: { text: true, media: true, payload: true, replyTo: true } },
    send: {
      text: sender("message.send.text", "text"),
      media: sender("message.send.media", "media"),
      payload: sender("message.send.payload", "text"),
    },
    receive: { defaultAckPolicy: "after_agent_dispatch", supportedAckPolicies: ["after_agent_dispatch", "manual"] },
  });
  const base = {
    id: ID,
    meta: {
      id: ID,
      label: "Marmot",
      selectionLabel: "Marmot",
      docsPath: "channels/marmot",
      blurb: "Marmot group chats, through marmot-agent.",
      markdownCapable: true,
    },
    capabilities: { chatTypes: ["group"], reply: true, media: true, reactions: false, edit: false, unsend: false, blockStreaming: true },
    config: {
      listAccountIds: () => ["default"],
      resolveAccount: (_cfg: unknown, accountId?: string) => ({
        accountId: accountId ?? "default",
        dmPolicy: "open",
        groupPolicy: "open",
        allowFrom: ["*"],
        groupAllowFrom: ["*"],
        requireMention: false,
      }),
      inspectAccount: () => ({ enabled: true, configured: true }),
    },
    message,
    messaging: {
      targetPrefixes: [ID],
      normalizeTarget: (raw: unknown) => chatOf(raw) || undefined,
      inferTargetChatType: () => "group",
      targetResolver: {
        hint: "<chat id>",
        looksLikeId: () => true,
        resolveTarget: async ({ input }: { input: unknown }) => {
          const to = chatOf(input);
          return to ? { to, kind: "group", source: "normalized" } : null;
        },
      },
    },
    // The chat can show choices to tap. Unless the channel says so, OpenClaw keeps its question tool from the agent (D-241).
    agentPrompt: { messageToolHints: () => [], questionInputMode: "buttons" },
    // The plugin offers the agent's message tool no action until the socket's chat section is designed
    // (`docs/design/socket-protocol.md`). OpenClaw itself lets the tool send, through `message` above.
    actions: {
      describeMessageTool: () => ({ actions: [] }),
      supportsAction: () => false,
    },
    groups: { resolveRequireMention: () => false },
    heartbeat: { sendTyping: async () => undefined, clearTyping: async () => undefined },
    gateway: { startAccount },
    // The plugin claims OpenClaw's approval capability: it gets each request with its fields, and is
    // asked who may approve, which the core decides (D-010).
    approvalCapability: {
      authorizeActorAction: (params: unknown) => {
        const p = object(params);
        return current?.mayApprove(p["senderId"]) ?? { authorized: false, reason: "Not connected to the core." };
      },
      getActionAvailabilityState: () => ({ kind: "enabled" }),
      render: {
        exec: {
          buildPendingPayload: drawn("approvalCapability.render.exec.buildPendingPayload"),
          buildResolvedPayload: drawn("approvalCapability.render.exec.buildResolvedPayload"),
        },
        plugin: { buildPendingPayload: () => null, buildResolvedPayload: () => null },
      },
    },
  };
  return createChatChannelPlugin({
    base,
    security: {
      dm: { channelKey: ID, resolvePolicy: () => "open", resolveAllowFrom: () => ["*"], defaultPolicy: "open" },
    },
    threading: { topLevelReplyToMode: "reply" },
  });
}

export default defineChannelPluginEntry({
  id: ID,
  name: "Marmot",
  description: "Marmot group chats, through marmot-agent.",
  plugin: buildPlugin(),
  registerFull(api: unknown) {
    const version = object(object(api)["runtime"])["version"];
    if (typeof version === "string" && version !== "") openclawVersion = version;
    // Without this hook every chat would reach every other, so a plugin that cannot have it does not load.
    const host = api as Host;
    host.on("before_tool_call", (event, context) => scoped(event, context, chats), { matcher: SCOPED_TOOLS });
    host.on("before_tool_call", asks, { matcher: ["ask_user"] });
    // Of a new session OpenClaw's replies tell only after a bare `/new` or `/reset`.
    host.on("session_end", (event, context) => current?.sessionEnded(event, context));
    host.registerService({ id: "marmot-jobs", start: ({ getCron }) => void (scheduler = getCron) });
  },
});
