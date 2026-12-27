/**
 * The translation half of the OpenClaw plugin: what OpenClaw hands a channel plugin, turned into Marmot
 * agent events, as the core reads them over the socket (D-034).
 *
 * It is tested by replaying the recordings in `fixtures/recordings/openclaw`, each of which must give its
 * expected events (`fixtures/recordings/openclaw/expected`, D-074), by the rules of the event model
 * (`docs/design/event-model.md`). It does no I/O: the plugin writes down each call in both directions as a
 * {@link Line}, exactly as the recorder in `tools/record/openclaw` does, and sends the events it gets back.
 *
 * OpenClaw hands a plugin structured callbacks about tools, and two formatted copies of the same
 * activity. Tool items are built from the structured callbacks. The copies are not sent, except where a
 * copy holds something the callbacks lack: a question, and the result of a tool that is not a command.
 * Where a recording does not say which run a call belongs to, the rules go by order, as the comments
 * beside them say.
 */

/** What an agent item is. */
export type ItemType =
  | "turn"
  | "message"
  | "reasoning"
  | "tool"
  | "approval"
  | "question"
  | "plan"
  | "task"
  | "notice"
  | "error"
  | "session";

/** Where an item stands. */
export type State = "running" | "waiting" | "done" | "failed" | "declined" | "cancelled";

/**
 * One call, as the recordings hold it (`tools/record/openclaw/plugin/index.js`): `dir` is `in` for what
 * OpenClaw handed the plugin and `out` for what the plugin handed OpenClaw, and `via` says how:
 * `inbound`, `hook`, `result`, `call`, `plugin_hook`, `press` or `note`.
 */
export interface Line {
  dir: "in" | "out";
  via?: string;
  msg: unknown;
  /**
   * The message id of the run of `inbound.run` whose callback this is, when the plugin knows it. The
   * recordings do not hold it: a replay takes a reply as the answer to the oldest command waiting.
   */
  run?: string;
}

/** The harness's own message: its kind, and the message itself as it was handed over (D-059). */
export interface Native {
  kind: string;
  payload: unknown;
}

/**
 * An agent event, in the shape `marmot-agent-events` reads: a field with no value is left out, and so
 * is a flag that is false. `body` holds the item type's own fields
 * (`crates/marmot-agent-events/src/body.rs`).
 */
export interface AgentEvent {
  harness: string;
  session?: string;
  turn?: string;
  item: string;
  seq: number;
  state: State;
  title: string;
  text: string;
  type: ItemType;
  body: Record<string, unknown>;
  native?: Native;
}

type Json = Record<string, unknown>;

/** An event as the translator keeps it, before the fields with no value are left out. */
interface Kept {
  session: string | null;
  turn: string | null;
  item: string;
  seq: number;
  type: ItemType;
  state: State;
  title: string;
  text: string;
  body: Json;
  native: Native | null;
}

// How a field of a message is read: the harness can leave any out, or hold any kind of value in it (D-243).

function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function object(value: unknown): Json {
  return isObject(value) ? value : {};
}

function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/** A value as a part of an id or of a text, `None` when there is none. */
function word(value: unknown): string {
  return value === null || value === undefined ? "None" : String(value);
}

/** Text as an event carries it. Nothing is cut: the core applies the size limit (D-057). */
function plain(value: unknown): string {
  return value === null || value === undefined ? "" : String(value);
}

/**
 * The chat that a target of OpenClaw's names. OpenClaw also writes a chat as `marmot:<id>`, as `group:<id>`, and
 * as `channel:<id>`, which is how it keeps a chat that it has sent something to.
 */
export function chatOf(target: unknown): string {
  return plain(target).trim().replace(/^(marmot:)?((channel|group):)?/i, "");
}

/** The words of a text, with the white space around them left out. */
function words(text: string): string[] {
  return text.split(/\s+/).filter(Boolean);
}

const LEFT_OUT_WHEN_FALSE = new Set(["secret", "approve"]);
const LEFT_OUT_WHEN_EMPTY = new Set(["changes", "entries"]);

/** An event as `marmot-agent-events` writes it. The harness's own JSON is kept as it is. */
function crateShape(value: unknown, key?: string): unknown {
  if (Array.isArray(value)) return value.map((v) => crateShape(v, key));
  if (!isObject(value)) return value;
  const out: Json = {};
  for (const [k, v] of Object.entries(value)) {
    if ((key === "native" && k === "payload") || (key === "body" && k === "input")) {
      out[k] = v;
      continue;
    }
    const empty = Array.isArray(v) && v.length === 0;
    if (v === null || v === undefined) continue;
    if (LEFT_OUT_WHEN_FALSE.has(k) && v === false) continue;
    if (LEFT_OUT_WHEN_EMPTY.has(k) && empty) continue;
    if (key === "answer" && k === "options" && empty) continue;
    out[k] = crateShape(v, k);
  }
  return out;
}

/** A slash command: always a name and a hint, the hint empty when it takes nothing (D-045). */
function command(name: unknown, description: unknown = null, hint: unknown = null): Json {
  return { name: asText(name), description: asText(description), hint: asText(hint || "") };
}

const VERBS = new Map<unknown, [string, string]>([
  ["command", ["Running a command", "Ran a command"]],
  ["edit", ["Editing a file", "Edited a file"]],
  ["read", ["Reading a file", "Read a file"]],
  ["search", ["Searching", "Searched"]],
  ["fetch", ["Fetching", "Fetched"]],
  ["mcp", ["Using a tool", "Used a tool"]],
  ["subagent", ["Starting a subagent", "Started a subagent"]],
  ["other", ["Using a tool", "Used a tool"]],
]);

const COMMAND_TITLES: Partial<Record<State, string>> = {
  running: "Running a command",
  done: "Ran a command",
  failed: "Command failed",
  declined: "Command not allowed",
};

function toolTitle(kind: unknown, state: State): string {
  if (kind === "command") return COMMAND_TITLES[state] ?? `Running a command: ${state}`;
  const [doing, done] = VERBS.get(kind) ?? ["Using a tool", "Used a tool"];
  return state === "running" ? doing : state === "done" ? done : `${doing}: ${state}`;
}

const NOT_SENT = new Map<string, string>([
  ["dispatcher.onReplyStart", "typing signal"],
  ["onTypingController", "typing signal"],
  ["inbound.log", "receive-path log"],
  ["dispatcher.onDeliverySettled", "delivery bookkeeping"],
  ["dispatcher.onIdle", "delivery bookkeeping"],
  ["dispatcher.onSettled", "delivery bookkeeping"],
  ["dispatcher.onCleanup", "delivery bookkeeping"],
  ["onObservedReplyDelivery", "delivery bookkeeping"],
  ["onBlockReplyQueued", "delivery bookkeeping"],
  ["messaging.normalizeTarget", "address tidying"],
  ["messaging.targetResolver.looksLikeId", "address tidying"],
  ["messaging.targetResolver.resolveTarget", "address tidying"],
  ["messaging.inferTargetChatType", "address tidying"],
  ["groups.resolveRequireMention", "question to the plugin about the channel"],
  ["actions.describeMessageTool", "question to the plugin about the channel"],
  ["actions.supportsAction", "question to the plugin about the channel"],
  ["agentPrompt.messageToolHints", "question to the plugin about the channel"],
  ["approvalCapability.getActionAvailabilityState", "question to the plugin about approvals"],
  ["approvalCapability.authorizeActorAction", "question to the plugin about approvals"],
  ["gateway.startAccount", "the account started"],
  ["onAssistantMessageStart", "start of a message, before it has text"],
  ["onPartialReply", "partial text"],
  ["onToolResult", "formatted line about a tool, a copy of the tool delivery"],
]);

/** Only the tool names seen in the recordings. A command is known by `commandBearing`, not by name. */
const TOOL_KINDS = new Map<unknown, string>([
  ["write", "edit"],
  ["edit", "edit"],
]);

const DECISIONS = new Map<unknown, string>([
  ["allow-once", "Allow once"],
  ["allow-always", "Always allow"],
  ["deny", "Deny"],
]);

const BY_DRIVER = "(none: closed by the driver)";

/** Typed commands that change one setting of the session, and the setting each one changes. */
const SETTING_COMMANDS = new Map<string, string>([
  ["/think", "think"],
  ["/thinking", "think"],
  ["/t", "think"],
  ["/verbose", "verbose"],
  ["/v", "verbose"],
  ["/reasoning", "reasoning"],
  ["/reason", "reasoning"],
  ["/fast", "fast"],
  ["/trace", "trace"],
  ["/usage", "usage"],
  ["/queue", "queue"],
  ["/activation", "activation"],
  ["/send", "send"],
]);

/** Fields of a stored session entry that are settings: field -> id, label, needs the right to approve. */
const ENTRY_SETTINGS: [string, string, string, boolean][] = [
  ["thinkingLevel", "think", "Thinking", false],
  ["verboseLevel", "verbose", "Verbose", false],
  ["reasoningLevel", "reasoning", "Reasoning", false],
  ["fastMode", "fast", "Fast mode", false],
  ["traceLevel", "trace", "Trace", false],
  ["sendPolicy", "send", "Send policy", false],
  ["elevatedLevel", "elevated", "Elevated", true],
  ["permissionMode", "permission_mode", "Permission mode", true],
  ["execHost", "exec_host", "Exec host", true],
  ["execNode", "exec_node", "Exec node", true],
];
const ENTRY_FIELDS = new Set(ENTRY_SETTINGS.map(([field]) => field));

/** Why OpenClaw calls its hook `session_end` when the conversation goes on. */
const GOES_ON = new Set<unknown>(["compaction", "shutdown", "restart"]);

/**
 * Whether a `session_end` says that a conversation is over. OpenClaw also calls the hook when it stops, when it shortens a
 * long conversation, and when somebody starts another session from this one.
 */
export function endsSession(event: unknown): boolean {
  const { reason, sessionKey, nextSessionKey } = object(event);
  return !GOES_ON.has(reason) && (!nextSessionKey || nextSessionKey === sessionKey);
}

const HOOKS_NOT_SENT = new Map<unknown, string>([
  ["session_start", "a session started, which the next run also says"],
  ["before_reset", "the conversation that is about to be dropped"],
]);

/** The release every OpenClaw recording was made with. OpenClaw names its version to no channel. */
export const RECORDED_VERSION = "2026.11.5";

/**
 * A value as a text field of an event's body carries it, or nothing. OpenClaw stores some settings as true or false, and
 * the core reads no event that holds anything but text in such a field (D-243).
 */
function asText(value: unknown): unknown {
  return value === null || value === undefined || typeof value === "string" ? (value ?? null) : JSON.stringify(value);
}

function nonNegInt(v: unknown): number | null {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 ? v : null;
}

interface ToolCall extends Json {
  name: unknown;
  title: unknown;
  command: boolean;
  mode: "tool" | "question" | "send";
}

interface Ending {
  tid: unknown;
  state: State;
  native: unknown;
}

interface PendingCommand {
  run: string | null;
  text: string;
  /** Whether OpenClaw starts a new session with it. */
  starts: boolean;
  /** Whether it is a Stop, which OpenClaw also takes in plain words. */
  stops: boolean;
}

export interface TranslatorOptions {
  /** The OpenClaw release, for the session item (D-044). */
  version?: string;
  /**
   * Put in every id the translator makes up from a count: a message's, a notice's, an error's. A
   * plugin that restarts counts from one again, and an item id is never used for another item, also
   * after the connector reconnects (`docs/design/socket-protocol.md`). Replays leave it empty.
   */
  ids?: string;
  /**
   * How many sessions each session key has named, as a plugin that restarted last knew it. The translator
   * counts in this map itself, so the chats of a plugin share one, and none goes on from an old number.
   */
  generations?: Map<string, number>;
}

/**
 * Translates what OpenClaw hands a plugin for one chat. Feed it every call in order; each call returns
 * the events that call made. A call it has no rule for makes no event and is counted in
 * {@link Translator.unknown}; a call left out on purpose is counted in {@link Translator.notSent}.
 */
export class Translator {
  /** Calls with no rule, by kind. */
  readonly unknown = new Map<string, number>();
  /** Calls left out on purpose, by kind. */
  readonly notSent = new Map<string, number>();

  private made: Kept[] = [];
  private readonly version: string;
  private readonly ids: string;
  private session: string | null = null;
  private turn: string | null = null;
  /** Every event this translator made; some made-up item ids use it. */
  private seq = 0;
  private readonly seqIn = new Map<string | null, number>();
  private readonly open = new Map<string, Kept>();
  /** Session item -> its body as last sent. */
  private readonly sessions = new Map<string, string>();

  private turnN = 0;
  private turnBody: Json = {};
  /** The open turn was opened by the driver, not reported by OpenClaw. */
  private driverTurn = false;
  /** The run whose end is also the open turn's, if the plugin names runs. */
  private turnRun: string | null = null;
  /** The last turn, if it failed: its error text arrives after it. */
  private failedTurn: string | null = null;
  /**
   * OpenClaw has taken up a turn that no message started, such as the next one towards a goal. Its words come after its
   * outcome, as a send of their own, so it ends only once OpenClaw has settled it.
   */
  private following = false;
  /** The outcome of such a turn, until it is settled. */
  private outcome: { state: "done" | "failed" | "cancelled"; nativeKind: string; native: unknown } | null = null;
  private routeSession: string | null = null;
  private model: string | null = null;
  private think: unknown = null;
  private modelNative: unknown = null;
  private defaultModel: string | null = null;
  /** The model's thinking so far. */
  private thinking = "";
  /** The open turn's tool calls, by id: null once a call is over and nothing more of it is needed. */
  private readonly tools = new Map<unknown, ToolCall | null>();
  /** A tool that has ended and is held for one call, for its result line. */
  private ending: Ending | null = null;
  /** The ask_user call in progress. */
  private asking: unknown = null;
  /** What the agent last asked with its question tool, if the plugin heard of the call before it ran. */
  private lastAsked: unknown = null;
  /** OpenClaw's id of the question that a press answers, which the result of the press leaves out. */
  private pressed: unknown = null;
  /** Calls of the agent's message tool in the open turn whose words have not come yet, oldest first. */
  private readonly sending = new Set<unknown>();
  /** Message id -> what the person sent, until OpenClaw is handed it. */
  private readonly inboundText = new Map<unknown, string>();
  /** Slash commands handed to OpenClaw and not yet answered, tagged with their run when known. */
  private readonly commands: PendingCommand[] = [];
  /** Approval id -> the decision the client sent. */
  private readonly decisions = new Map<unknown, unknown>();
  /**
   * Approval or question item -> OpenClaw's value for each choice or option, by its id: what an answer
   * presses, and what a resolution names. It stays with the plugin; the item shows only the ids.
   */
  private readonly natives = new Map<string, Map<string, unknown>>();
  /** Notice or error item -> the slash command it answers, which stays with the plugin too. */
  private readonly answering = new Map<string, string>();
  /** Tool calls whose approval was denied. */
  private readonly denied = new Set<unknown>();
  /** The session key of the last route OpenClaw gave. */
  private routeKey: string | null = null;
  /** Session key -> how many sessions it has named. */
  private readonly generation: Map<string, number>;
  /** Session name -> setting id -> the setting. */
  private readonly known = new Map<string, Map<string, Json>>();
  /** Sessions OpenClaw has started afresh. */
  private readonly ended = new Set<string>();
  /** Setting id -> the values OpenClaw accepts, if the plugin asked. */
  private readonly options = new Map<unknown, unknown[]>();
  /** OpenClaw's command list, if the plugin asked. */
  private commandList: Json[] = [];
  /** The session key the plugin last asked about. */
  private askedKey: string | null = null;
  /** The text of the message last handed to inbound.run, until that call returns. */
  private lastRun: string | null = null;
  /** The run the line being fed came from, if the plugin named it. */
  private lineRun: string | null = null;

  constructor(options: TranslatorOptions = {}) {
    this.version = options.version ?? RECORDED_VERSION;
    this.ids = options.ids ?? "";
    this.generation = options.generations ?? new Map();
  }

  /** The turn that is running, as the events name it, or null between turns. */
  get currentTurn(): string | null {
    return this.turn;
  }

  /** The session the events name. */
  get currentSession(): string | null {
    return this.session;
  }

  /** Whether the chat's turn is open in this session of OpenClaw's, which does one run at a time. */
  speaks(sessionKey: unknown): boolean {
    return this.turn !== null && sessionKey === this.routeKey;
  }

  feed(line: Line): AgentEvent[] {
    this.made = [];
    this.lineRun = line.run ?? null;
    this.handle(line);
    return this.shaped();
  }

  /**
   * A notice the plugin makes, outside any turn: OpenClaw answered a command with nothing. Replays never
   * call this.
   */
  notice(title: string, text: string, body: Json): AgentEvent[] {
    this.made = [];
    this.emit(this.next("notice"), "notice", "done", title, text, body, BY_DRIVER, null, [this.session, null]);
    return this.shaped();
  }

  /**
   * A person's message that OpenClaw was to have is lost, which nothing OpenClaw sends says. Named after the message, it
   * is an item of its own, outside any turn. Replays never call this.
   */
  lost(message: string): AgentEvent[] {
    return this.told(`lost:${message}`, "OpenClaw dropped a message", "A message was not passed to the agent. It is not sent again.");
  }

  /** Nobody knows whether OpenClaw took a person's message as the answer to the agent's question. */
  unsure(message: string): AgentEvent[] {
    const text = "A message may not have been passed to the agent as the answer to its question. It is not sent again.";
    return this.told(`lost:${message}`, "OpenClaw did not confirm an answer", text);
  }

  /**
   * A person's message waits until the agent's question is over, which nothing OpenClaw sends says either. `choices` says
   * whether the question has any to tap.
   */
  waits(message: string, choices: boolean): AgentEvent[] {
    const text = "The agent is waiting for an answer to its question. This message was not taken as one, so the agent gets it afterwards.";
    return this.told(`waits:${message}`, "The agent waits for an answer", choices ? `${text} Tap one of the choices to go on.` : text);
  }

  private told(item: string, title: string, text: string): AgentEvent[] {
    this.made = [];
    this.emit(item, "error", "failed", title, text, {}, BY_DRIVER, null, [this.session, null]);
    return this.shaped();
  }

  /** The agent is about to ask these questions. OpenClaw shows a channel the call itself only if it is set to. Not in a replay. */
  willAsk(questions: unknown): void {
    this.lastAsked = questions;
  }

  private shaped(): AgentEvent[] {
    const events = this.made.map(
      (e) =>
        crateShape({
          harness: "openclaw",
          session: e.session,
          turn: e.turn,
          item: e.item,
          seq: e.seq,
          type: e.type,
          state: e.state,
          title: e.title,
          text: e.text,
          body: e.body,
          native: e.native,
        }) as AgentEvent,
    );
    this.made = [];
    return events;
  }

  /** An id made up from the count of events. */
  private next(kind: string): string {
    return `${kind}:${this.ids}${this.seq + 1}`;
  }

  // -- events

  private emit(
    item: string,
    type: ItemType,
    state: State,
    title: string,
    text: unknown,
    body: Json,
    nativeKind: string,
    native: unknown,
    owner: [string | null, string | null] = [this.session, this.turn],
  ): Kept {
    const [session, turn] = owner;
    this.seq += 1;
    const seq = (this.seqIn.get(session) ?? 0) + 1;
    this.seqIn.set(session, seq);
    const event: Kept = {
      session,
      turn,
      item,
      seq,
      type,
      state,
      title,
      text: plain(text),
      body,
      // An event the driver made up carries no native message (D-059).
      native: nativeKind.startsWith("(none") ? null : { kind: nativeKind, payload: native ?? null },
    };
    this.made.push(event);
    if (state === "running" || state === "waiting") this.open.set(item, event);
    else this.open.delete(item);
    return event;
  }

  /** A turn ended. Anything still running in it will never report again, so close it. */
  private closeOpenItems(): void {
    for (const [item, e] of [...this.open]) {
      if (e.type === "turn" || e.type === "task" || e.type === "session") continue;
      this.emit(item, e.type, "cancelled", e.title, e.text, e.body, BY_DRIVER, null, [e.session, e.turn]);
    }
  }

  /** A session started, or something about it changed. Sent only when the body differs. */
  private sessionItem(sid: string, settings: Json[], nativeKind: string, native: unknown): void {
    const item = `session:${sid}`;
    const body: Json = { harness_version: this.version, settings, actions: [], commands: this.commandList };
    const key = JSON.stringify(body);
    if (this.sessions.get(item) === key) return;
    this.sessions.set(item, key);
    const text = settings
      .filter((x) => x["value"] !== null && x["value"] !== undefined)
      .map((x) => `${word(x["label"])}: ${word(x["value"])}`)
      .join(", ");
    // A session belongs to no turn.
    this.emit(item, "session", "running", "Session", text, body, nativeKind, native, [this.session, null]);
  }

  private skip(kind: string): void {
    this.notSent.set(kind, (this.notSent.get(kind) ?? 0) + 1);
  }

  private noRule(kind: string): void {
    this.unknown.set(kind, (this.unknown.get(kind) ?? 0) + 1);
  }

  private handle(line: Line): void {
    const m = object(line.msg);
    const via = line.via;
    const out = line.dir === "out";
    if (via === "note") return this.skip("recorder note");
    const method = m["method"];
    if (via === "result") return this.result(method, m);
    // A tool that is not a command reports its end, and its result arrives as text in the tool
    // delivery that follows. Any other call means no result line is coming.
    if (this.ending !== null && !(via === "hook" && (method === "onToolResult" || method === "deliver"))) {
      this.finishTool();
    }
    if (via === "inbound") return this.inbound(m);
    if (via === "press") return this.press(m);
    if (via === "plugin_hook") return this.pluginHook(m);
    if (via === "call") return out ? this.callOut(word(method), m) : this.callIn(word(method), m);
    const p = m["params"];
    const name = word(method);
    const reason = NOT_SENT.get(name);
    if (reason !== undefined) return this.skip(`${reason} (${name})`);
    switch (name) {
      case "onModelSelected":
        return this.modelSelected(p);
      case "onPreparedAgentRunStart":
        return this.runStart(name, p);
      case "onAgentRunTerminalOutcome":
        return this.runEnd(name, p);
      case "onQueuedFollowupAdmitted":
        this.following = true;
        return this.skip("onQueuedFollowupAdmitted: a turn that no message started comes next");
      case "onQueuedFollowupSettled":
        return this.settled(name, p);
      case "gateway.abort":
        return this.accountStopped(name, p);
      case "onItemEvent":
        return this.itemEvent(object(p));
      case "onToolStart":
        return this.toolStart(name, object(p));
      case "onCommandOutput":
        return this.commandOutput(name, object(p));
      case "onApprovalEvent":
        return this.approvalEvent(name, object(p));
      case "onReasoningStream":
        return this.reasoningStream(object(p));
      case "onReasoningEnd":
        return this.reasoningEnd(name);
      case "deliver":
        return this.deliver(name, p);
      case "questionGatewayRuntime.finalize":
        return this.questionOver(`question:${word(object(p)["questionId"])}`, name, object(p));
      case "message.send.text":
        return this.sent(name, object(p), object(p)["text"]);
      case "message.send.payload":
        return this.sendPayload(name, object(p));
      case "message.send.media":
        return this.sent(`${name} [caption]`, object(p), object(p)["text"]);
      case "approvalCapability.render.exec.buildPendingPayload":
        return this.approvalCard(name, p);
      case "approvalCapability.render.exec.buildResolvedPayload":
        return this.approvalCardResolved(name, object(p));
      case "actions.handleAction":
        return this.handleAction(name, object(p));
    }
    this.noRule(name);
  }

  // -- what the plugin sends, and what its own calls return

  /** What a person typed: kept for the run it starts, and counted, by what it is, as not sent. */
  private inbound(m: Json): void {
    const text = plain(m["text"] || "").trim();
    this.inboundText.set(m["message_id"] ?? null, text);
    if (text.split(" ")[0] === "/approve") return this.skip("client: answer to an approval, as a slash command");
    this.skip(
      text.startsWith("/") ? "client: slash command" : text.startsWith("!") ? "client: host command" : "client: chat message",
    );
  }

  private press(m: Json): void {
    if ("approvalId" in m) return this.skip("client: button press on an approval");
    this.pressed = m["questionId"];
    this.skip("client: button press on a question");
  }

  private callOut(method: string, m: Json): void {
    if (method === "inbound.run") {
      // Only a message that is run can be answered. A command is answered by OpenClaw itself.
      const params = object(m["params"]);
      const messageId = params["messageId"] ?? null;
      const text = this.inboundText.get(messageId) ?? "";
      this.inboundText.delete(messageId);
      this.lastRun = text;
      // The plugin says what OpenClaw takes as a new session, such as `/NEW`, or as a Stop, such as `stop`. A recording
      // does not.
      const starts = params["startsSession"] === true || ["/new", "/reset"].includes(words(text)[0] ?? "");
      const stops = params["stops"] === true || words(text)[0] === "/stop";
      if (starts || stops || text.startsWith("/") || text.startsWith("!")) {
        this.commands.push({ run: typeof messageId === "string" ? messageId : null, text, starts, stops });
        const parts = words(text);
        if (parts[0] === "/approve" && parts.length >= 3) this.decisions.set(parts[1], parts[2]);
      }
    } else if (method === "session-store-runtime.getSessionEntryAsync") {
      const key = object(m["params"])["sessionKey"];
      this.askedKey = typeof key === "string" ? key : null;
    }
    this.skip(`client: ${method}`);
  }

  private callIn(method: string, m: Json): void {
    const result = object(m["result"]);
    if (method === "routing.resolveAgentRoute") {
      const key = result["sessionKey"];
      this.routeKey = typeof key === "string" ? key : null;
      this.routeSession = this.name(this.routeKey);
      if (this.turn === null) this.session = this.routeSession;
    } else if (method === "inbound.run") {
      const dropped = object(result["dispatchResult"])["beforeAgentRunBlocked"];
      // No reply will answer a command whose run is over, such as one from someone who may not use commands. A replay
      // cannot tell whose run it is, but for one that OpenClaw dropped.
      if (dropped || this.lineRun !== null) this.takeCommand();
      this.lastRun = null;
      if (dropped) return this.skip("result of inbound.run: OpenClaw dropped the message and sent nothing");
      if (this.driverTurn) {
        // With no run callbacks registered, the return of inbound.run is the only end there is.
        return this.closeTurn("done", "result of inbound.run", m["result"]);
      }
      if (this.turnRun !== null && this.turnRun === this.lineRun && !this.following) {
        // OpenClaw reports no outcome for a run that was cancelled, such as in its own app, or that failed as a whole.
        const stop = this.commands.find(({ stops }) => stops);
        if (stop === undefined) return this.closeTurn("cancelled", "result of inbound.run", m["error"] || m["result"]);
        // To a Stop it replies next, and that ends the turn, or else the end of that command's own run.
        this.turnRun = stop.run;
      }
    } else if (
      method.startsWith("native-command-registry.") ||
      method.startsWith("models-provider-runtime.") ||
      method.startsWith("session-store-runtime.")
    ) {
      return this.asked(method, m["result"]);
    } else if (method === "resolveApprovalOverGateway") {
      if ("error" in m) {
        const err = object(m["error"]);
        this.emit(
          this.next("error"),
          "error",
          "failed",
          "OpenClaw refused an answer",
          err["message"] || "",
          { request: method },
          `error result of ${method}`,
          m["error"],
        );
        return;
      }
      const approval = object(result["approval"]);
      if (!result["applied"]) return this.noRule(`${method} result that was not applied`);
      return this.approvalResolved(approval["id"], `result of ${method}`, result, approval["decision"]);
    } else if (method === "questionGatewayRuntime.resolveOption") {
      return this.questionAnswered(method, result);
    }
    this.skip(`result of ${method}`);
  }

  /** What the plugin returned to OpenClaw. */
  private result(method: unknown, m: Json): void {
    this.skip(`result of ${word(method)}`);
  }

  /**
   * Takes the command whose run this line belongs to, if there is one, from those that wait for an answer. The plugin
   * names the run. In a replay it is that of the message last handed to `inbound.run`, while that call has not returned.
   */
  private takeCommand(): PendingCommand | undefined {
    const at = this.commands.findIndex((c) => (this.lineRun !== null ? c.run === this.lineRun : c.text === this.lastRun));
    return at === -1 ? undefined : this.commands.splice(at, 1)[0];
  }

  /**
   * Index of the pending command that this line belongs to, or -1 if none. When the plugin named the
   * run, only that run's command matches; a replay has no run, and takes the oldest command waiting.
   */
  private pendingCommandIndex(): number {
    if (this.lineRun !== null) return this.commands.findIndex((c) => c.run === this.lineRun);
    return this.commands.length > 0 ? 0 : -1;
  }

  // -- sessions

  /**
   * OpenClaw keeps a session's key and id when it starts the session afresh. So the driver counts: the
   * second session under a key is named key#2.
   */
  private name(key: string | null): string | null {
    if (key === null) return null;
    const n = this.generation.get(key) ?? 1;
    return n === 1 ? key : `${key}#${n}`;
  }

  private put(name: string, id: string, label: string, value: unknown, approve = false): void {
    let settings = this.known.get(name);
    if (settings === undefined) {
      settings = new Map();
      this.known.set(name, settings);
    }
    settings.set(id, { id, label, value: asText(value), options: this.options.get(id) ?? null, approve });
  }

  /** Send the session item, if anything in it is new. */
  private sendSession(name: string, nativeKind: string, native: unknown): void {
    const settings = this.known.get(name);
    if (settings === undefined || this.ended.has(name)) return;
    for (const [k, x] of settings) settings.set(k, { ...x, options: this.options.get(x["id"]) ?? x["options"] ?? null });
    const session = this.session;
    this.session = name;
    this.sessionItem(name, [...settings.values()], nativeKind, native);
    this.session = session;
  }

  /** OpenClaw started this chat's session afresh. Its key and its id stay the same. */
  private sessionReplaced(key: string | null, nativeKind: string, native: unknown): void {
    if (key === null) return this.noRule("a session replaced with no session key");
    const old = (key === this.routeKey ? this.routeSession : this.name(key))!;
    const prev = this.open.get(`session:${old}`);
    if (prev !== undefined) {
      this.emit(prev.item, "session", "done", "Session ended", prev.text, prev.body, nativeKind, native, [old, null]);
    }
    this.ended.add(old);
    // Another chat that shares the session may have counted it already.
    if (old === this.name(key)) this.generation.set(key, (this.generation.get(key) ?? 1) + 1);
    const name = this.name(key)!;
    this.known.set(name, new Map());
    this.sendSession(name, nativeKind, native);
    if (key === this.routeKey) {
      this.routeSession = name;
      if (this.turn === null) this.session = name;
    }
  }

  private pluginHook(m: Json): void {
    const hook = m["hook"];
    const event = object(m["event"]);
    if (hook === "session_end") {
      const reason = word(event["reason"]);
      if (!endsSession(event)) return this.skip(`plugin hook session_end [${reason}]: the session goes on`);
      const key = event["sessionKey"];
      return this.sessionReplaced(typeof key === "string" ? key : null, `${hook} [${reason}]`, m);
    }
    const reason = HOOKS_NOT_SENT.get(hook);
    if (reason !== undefined) return this.skip(`plugin hook ${word(hook)}: ${reason}`);
    this.noRule(`plugin hook ${word(hook)}`);
  }

  /** What the plugin SDK returned when the plugin asked for something as data. */
  private asked(method: string, result: unknown): void {
    if (method.endsWith(".listChatCommands") && Array.isArray(result)) {
      this.commandList = result.map((c) => {
        const x = object(c);
        const aliases = list(x["textAliases"]);
        const name = asText(aliases[0]) ?? `/${word(x["key"])}`;
        const hint = list(x["args"])
          .map((a) => `<${word(object(a)["name"])}>`)
          .join(" ");
        return command(name, x["description"], hint);
      });
      for (const c of result) {
        const x = object(c);
        const args = list(x["args"]);
        const arg = object(args.length > 0 ? args[0] : {});
        const choices = list(arg["resolvedChoices"]).length > 0 ? arg["resolvedChoices"] : arg["choices"];
        if (Array.isArray(choices) && args.length === 1) {
          this.options.set(
            x["key"] ?? null,
            choices.map((v) => asText(isObject(v) ? v["value"] : v)).filter((v) => v !== null),
          );
        }
      }
    } else if (method.endsWith(".buildModelsProviderData") && isObject(result)) {
      const models: string[] = [];
      for (const [provider, ids] of Object.entries(object(result["byProvider"]))) {
        for (const id of list(ids)) models.push(`${provider}/${word(id)}`);
      }
      this.options.set("model", models);
      const d = result["resolvedDefault"];
      this.defaultModel = isObject(d) ? `${word(d["provider"])}/${word(d["model"])}` : null;
    } else if (method.endsWith(".getSessionEntryAsync") && isObject(result)) {
      const name = this.name(this.askedKey);
      if (name === null) return this.noRule("a stored session entry for no session");
      // The store has an entry, so there is a session to describe.
      if (!this.known.has(name)) this.known.set(name, new Map());
      if (result["providerOverride"] && result["modelOverride"]) {
        this.put(name, "model", "Model", `${word(result["providerOverride"])}/${word(result["modelOverride"])}`);
      } else if (result["modelOverrideSource"] === "default" && this.defaultModel) {
        // The session's own choice was cleared. The entry does not name the default it falls back
        // to; the model list does, if the plugin asked for it.
        this.put(name, "model", "Model", this.defaultModel);
      }
      for (const [field, id, label, approve] of ENTRY_SETTINGS) {
        if (field in result) this.put(name, id, label, result[field], approve);
      }
      this.skip(`result of ${method}`);
      const native: Json = {};
      for (const [k, v] of Object.entries(result)) if (ENTRY_FIELDS.has(k) || k.includes("verride")) native[k] = v;
      return this.sendSession(name, method, native);
    }
    // The lists belong in the item of every session still running.
    for (const name of [...this.known.keys()]) this.sendSession(name, method, { asked: method });
    this.skip(`result of ${method}`);
  }

  // -- turns

  private modelSelected(native: unknown): void {
    const p = object(native);
    this.model = `${word(p["provider"])}/${word(p["model"])}`;
    this.think = p["thinkLevel"] || this.think;
    this.modelNative = native;
    this.skip("onModelSelected, kept for the turn and the session item");
  }

  private openTurn(turn: unknown = null): void {
    // OpenClaw names the model and the thinking level before each run. It says nothing else about a
    // session unless the plugin asks.
    if (this.session) {
      this.put(this.session, "model", "Model", this.model);
      this.put(this.session, "think", "Thinking", this.think);
      this.sendSession(this.session, "onModelSelected", this.modelNative);
    }
    this.turnN += 1;
    this.turn = turn ? String(turn) : `${word(this.session)}:${this.ids}${this.turnN}`;
    this.turnRun = this.lineRun;
    this.failedTurn = null;
    this.turnBody = { started_by: "user" };
  }

  private runStart(method: string, native: unknown): void {
    if (this.turn !== null) return this.noRule("onPreparedAgentRunStart while a turn is open");
    const p = object(native);
    const key = object(p["transcriptStart"])["sessionKey"];
    if (key) this.session = this.name(String(key));
    // The message started a run, so it was a directive with a task, or a command the model answers.
    // OpenClaw sends no reply of its own for it.
    this.takeCommand();
    this.openTurn(p["runId"]);
    this.emit(`turn:${this.turn}`, "turn", "running", "Working", "", this.turnBody, method, native);
  }

  /** The agent spoke and no run was reported: no run callbacks were registered. */
  private ensureTurn(): void {
    if (this.turn !== null) return;
    this.openTurn();
    this.driverTurn = true;
    this.emit(`turn:${this.turn}`, "turn", "running", "Working", "", this.turnBody, "(none: opened by the driver)", null);
  }

  private runEnd(method: string, p: unknown): void {
    const state: State | undefined = p === "completed" ? "done" : p === "failed" ? "failed" : undefined;
    if (state === undefined) return this.noRule(`onAgentRunTerminalOutcome [${word(p)}]`);
    if (this.turn === null) {
      if (state !== "failed") return this.noRule("onAgentRunTerminalOutcome with no turn open");
      // The run failed before OpenClaw reported it as started. If a command started it, what comes next is no answer to
      // that. A replay cannot tell whose run it is.
      if (this.lineRun !== null) this.takeCommand();
      this.openTurn();
    } else if (this.following) {
      this.outcome = { state, nativeKind: method, native: p };
      return this.skip("onAgentRunTerminalOutcome, kept until the turn is settled");
    }
    this.closeTurn(state, method, p);
  }

  /** OpenClaw is through with a turn that no message started. It makes this call for each that it has taken up. */
  private settled(method: string, p: unknown): void {
    this.following = false;
    if (this.turn === null) return this.skip("onQueuedFollowupSettled: the turn never ran, or a Stop has ended it");
    // One that was cancelled has reported no outcome.
    const { state, nativeKind, native } = this.outcome ?? { state: "cancelled", nativeKind: method, native: p };
    this.closeTurn(state, nativeKind, native);
  }

  private closeTurn(state: "done" | "failed" | "cancelled", nativeKind: string, native: unknown, text = ""): void {
    if (this.thinking.trim() !== "") {
      // Thinking that never reported its end.
      this.emit(this.next("reasoning"), "reasoning", "done", "Thinking", this.thinking, {}, BY_DRIVER, null);
    }
    this.thinking = "";
    this.closeOpenItems();
    const title = state === "done" ? "Finished" : state === "failed" ? "Failed" : "Interrupted";
    this.emit(`turn:${this.turn}`, "turn", state, title, text, this.turnBody, nativeKind, native);
    this.failedTurn = state === "failed" ? this.turn : null;
    this.turn = null;
    this.turnRun = null;
    this.outcome = null;
    this.driverTurn = false;
    this.tools.clear();
    this.asking = null;
    this.sending.clear();
    this.session = this.routeSession ?? this.session;
  }

  /** OpenClaw asked the account to stop. Nothing in progress will report again. */
  private accountStopped(method: string, p: unknown): void {
    if (![...this.open.values()].some((e) => e.type !== "task")) return this.skip(method);
    if (this.turn !== null) {
      return this.closeTurn("cancelled", method, p, "The account stopped before the turn finished.");
    }
    this.closeOpenItems();
  }

  // -- tools

  /**
   * A call made through dispatch_action arrives twice: under the model's id, and again under an id built
   * from it. The second is the copy.
   */
  private isInner(tid: unknown): boolean {
    const parts = word(tid).split(":");
    return parts.length > 1 && parts[0] === "tool_call" && this.tools.has(parts[1]);
  }

  private itemEvent(p: Json): void {
    const tid = p["toolCallId"] ?? null;
    const phase = p["phase"];
    const status = p["status"];
    if (this.isInner(tid)) return this.skip("inner copy of a call made through dispatch_action");
    if (phase === "start") {
      // Starting it over would lose what `onToolStart` said of it, and its end would say neither its kind nor its name.
      if (this.open.has(word(tid))) return this.skip("onItemEvent start of a tool call already shown");
      this.tools.set(tid, { name: p["name"] ?? null, title: p["title"] ?? null, command: Boolean(p["commandBearing"]), mode: "tool" });
      return this.skip("onItemEvent start, kept until onToolStart gives the arguments");
    }
    const t = this.tools.get(tid);
    if (t === null) return this.skip("onItemEvent for a tool call that is over");
    if (t === undefined || !("body" in t)) return this.noRule("onItemEvent for a tool call that never started");
    if (phase === "update") return this.skip("onItemEvent update with nothing new");
    if (phase !== "end") return this.noRule(`onItemEvent [${word(phase)}]`);
    this.sending.delete(tid);
    const state: State | undefined =
      status === "completed" ? "done" : status === "failed" || status === "blocked" ? "failed" : undefined;
    if (state === undefined) return this.noRule(`onItemEvent end [${word(status)}]`);
    if (t.mode === "question" && t["question"]) {
      this.tools.set(tid, null);
      // The result line says how it ended, in words; the callback does not.
      return this.questionOver(String(t["question"]), "onItemEvent [end of ask_user]", p);
    }
    if (t.mode === "send" && t["message"]) {
      this.tools.set(tid, null);
      if (state === "done") return this.skip("end of a tool call that is really a message (message send)");
      const prev = t["message"] as Kept;
      this.emit(prev.item, "message", "failed", prev.title, prev.text, prev.body, "onItemEvent [end of message send]", p);
      return;
    }
    if (t.command) return this.skip("onItemEvent end of a command, which closes on onCommandOutput");
    this.ending = { tid, state, native: p }; // sent by finishTool, with the next call
  }

  private toolStart(method: string, p: Json): void {
    const tid = p["toolCallId"] ?? null;
    const phase = p["phase"];
    if (this.isInner(tid)) return this.skip("inner copy of a call made through dispatch_action");
    if (phase === "update") return this.skip("onToolStart update with no arguments");
    if (phase !== "start") return this.noRule(`onToolStart [${word(phase)}]`);
    let t = this.tools.get(tid);
    if (!t) {
      t = { name: p["name"] ?? null, title: null, command: false, mode: "tool" };
      this.tools.set(tid, t);
    }
    let name = t.name || p["name"];
    let args = object(p["args"]);
    if (p["name"] === "dispatch_action") {
      // A wrapper: the real tool and its arguments are inside.
      name = args["id"] || name;
      args = object(args["args"]);
    }
    const kind = t.command ? "command" : (TOOL_KINDS.get(name) ?? "other");
    const body: Json = { kind, name: asText(name) ?? "" };
    if (kind === "command") {
      body["command"] = asText(args["command"]);
    } else {
      if (kind === "edit") body["path"] = asText(args["path"]);
      body["input"] = args;
    }
    t.name = name;
    t["args"] = args;
    t["body"] = body;
    t["text"] = body["command"] || body["path"] || t.title || name;
    if (name === "ask_user") {
      // A question dressed as a tool call. It becomes a question when it reaches the chat. If OpenClaw
      // rejects the call first, it never does, and is sent as a failed tool.
      t.mode = "question";
      this.asking = tid;
      return this.skip("tool call that is really a question (ask_user)");
    }
    if (name === "message" && args["action"] === "send") {
      t.mode = "send";
      this.sending.add(tid);
      return this.skip("tool call that is really a message (message send)");
    }
    this.emit(word(tid), "tool", "running", toolTitle(kind, "running"), t["text"], body, `${method} [${word(name)}]`, p);
  }

  private commandOutput(method: string, p: Json): void {
    const tid = p["toolCallId"] ?? null;
    const phase = p["phase"];
    if (phase === "delta") return this.skip("partial output (onCommandOutput delta)");
    if (phase !== "end") return this.noRule(`onCommandOutput [${word(phase)}]`);
    if (!("itemId" in p)) return this.skip("onCommandOutput end with no fields; a second call carries them");
    const t = this.tools.get(tid);
    let state: State | undefined = p["status"] === "completed" ? "done" : p["status"] === "failed" ? "failed" : undefined;
    if (!t || !this.open.has(word(tid)) || state === undefined) {
      return this.noRule("onCommandOutput end for a command that is not open");
    }
    if (state === "failed" && this.denied.has(tid)) state = "declined";
    t["body"] = {
      ...object(t["body"]),
      cwd: asText(p["cwd"]),
      exit_code: Number.isInteger(p["exitCode"]) ? p["exitCode"] : null,
      duration_ms: nonNegInt(p["durationMs"]),
      output: plain(p["output"]),
    };
    this.emit(word(tid), "tool", state, toolTitle("command", state), t["text"], object(t["body"]), `${method} [end]`, p);
    // OpenClaw reports a command that was denied as failed. That it was denied, it may say later in the turn.
    if (state !== "failed") this.tools.set(tid, null);
  }

  /** Close a tool that is not a command. Its result exists only as a formatted line. */
  private finishTool(output: unknown = null, delivery: unknown = undefined): void {
    const e = this.ending!;
    this.ending = null;
    const t = this.tools.get(e.tid)!;
    this.tools.set(e.tid, null);
    if (output !== null && output !== undefined) t["body"] = { ...object(t["body"]), output: plain(output) };
    const native = delivery !== undefined ? { onItemEvent: e.native, deliver: delivery } : e.native;
    const body = object(t["body"]);
    this.emit(
      word(e.tid),
      "tool",
      e.state,
      toolTitle(body["kind"], e.state),
      t["text"],
      body,
      "onItemEvent [end]" + (delivery !== undefined ? " and its tool delivery" : ""),
      native,
    );
  }

  private approvalEvent(method: string, p: Json): void {
    const tid = p["toolCallId"] ?? null;
    const status = p["status"];
    const t = this.tools.get(tid);
    if (status === "failed") return this.skip("onApprovalEvent: the approval request failed, and the tool item already failed");
    if (status === "denied" && t === null) return this.skip("onApprovalEvent: the denial is already known from the approval");
    if (status !== "denied" || !t || !("body" in t)) return this.noRule(`onApprovalEvent [${word(status)}]`);
    // The command was reported as failed. Only this call says that it was denied.
    const body = object(t["body"]);
    this.emit(word(tid), "tool", "declined", toolTitle(body["kind"], "declined"), t["text"], body, `${method} [denied]`, p);
    this.tools.set(tid, null);
  }

  // -- the agent's message tool

  /** OpenClaw asks the plugin to carry out an action of the agent's message tool. */
  private handleAction(method: string, p: Json): void {
    const action = p["action"];
    const params = object(p["params"]);
    const key = plain(params["idempotencyKey"] || "");
    const tid = [...this.tools.keys()].find((i) => key.endsWith(`:${word(i)}`));
    const t = tid === undefined ? undefined : this.tools.get(tid);
    if (!t || !("body" in t)) return this.noRule("actions.handleAction with no tool call");
    if (action === "send" && t.mode === "send") return this.said(tid, params["message"], `${method} [send]`, p);
    // react and delete. No item type says "the agent acted on the chat", so the call stays a tool
    // item, which shows the call's arguments.
    this.skip("actions.handleAction: the plugin carries out an action that the tool item shows");
  }

  /** The agent spoke with its message tool: a message of the turn, in place of the tool call. */
  private said(tid: unknown, words: unknown, nativeKind: string, native: Json): void {
    const t = this.tools.get(tid)!;
    const final = object(t["args"])["final"];
    const body: Json = final === null || final === undefined ? {} : { phase: final ? "final" : "commentary" };
    this.sending.delete(tid);
    t["message"] = this.emit(`message:${word(tid)}`, "message", "done", "Message", words, body, nativeKind, native);
  }

  /**
   * Words OpenClaw sends through the channel, not as a reply. It names the session they come from. A session
   * does one run at a time, so while a turn is open, the chat's own session speaks for it: the agent uses its
   * message tool. OpenClaw reports that call only when it shows tool activity. Then the words take the place
   * of the call to this chat that names them, as calls made at once may end in any order. When none does, they
   * take that of one that names no words, such as a card, or else of the oldest. All other words nobody
   * prompted, such as a scheduled job's, or those of a helper that ended after its turn. They belong to no turn.
   */
  private sent(nativeKind: string, p: Json, words: unknown): void {
    if (plain(words).trim() === "") return this.skip(`${nativeKind}: no words, and its files go to the core`);
    const own = this.speaks(p["sessionKey"]);
    const calls = [...this.sending].map((id) => ({ id, args: object(this.tools.get(id)!["args"]) }));
    const toHere = calls.filter(({ args }) => !args["target"] || chatOf(args["target"]) === chatOf(p["to"]));
    const naming = (text: string) => toHere.find(({ args }) => plain(args["message"]).trim() === text);
    const call = naming(plain(words).trim()) ?? naming("") ?? toHere[0];
    if (own && call !== undefined) return this.said(call.id, words, nativeKind, p);
    this.emit(this.next("message"), "message", "done", "Message", words, {}, nativeKind, p, [this.session, own ? this.turn : null]);
  }

  // -- thinking

  private reasoningStream(p: Json): void {
    this.thinking = typeof p["text"] === "string" ? p["text"] : "";
    this.skip("partial thinking (onReasoningStream)");
  }

  private reasoningEnd(method: string): void {
    const text = this.thinking;
    this.thinking = "";
    if (text.trim() === "") return this.skip("onReasoningEnd with no thinking text");
    this.emit(this.next("reasoning"), "reasoning", "done", "Thinking", text, {}, `${method}, with the last onReasoningStream`, { text });
  }

  // -- everything that arrives through deliver

  private deliver(method: string, p: unknown): void {
    const pair = list(p);
    const payload = object(pair[0]);
    const info = object(pair[1]);
    const kind = info["kind"];
    const text = payload["text"];
    if (object(payload["channelData"])["askUser"]) return this.questionAsked(`${method} [${word(kind)}, channelData.askUser]`, payload, p);
    if (kind === "tool") {
      if (this.ending !== null) return this.finishTool(text ?? null, p);
      return this.skip("deliver [tool]: formatted line about a tool that is already an item");
    }
    if (this.ending !== null) this.finishTool();
    if (payload["isError"]) {
      // OpenClaw refuses a command like this, and that belongs to no turn. A replay cannot tell whose run it is.
      const at = this.lineRun !== null ? this.pendingCommandIndex() : -1;
      const refused = at !== -1 ? this.commands.splice(at, 1)[0]! : null;
      // A failed run reports its outcome first and its error text after.
      const turn = refused !== null ? null : (this.turn ?? this.failedTurn);
      const ev = this.emit(this.next("error"), "error", "failed", "Error", text, {}, `${method} [${word(kind)}, isError]`, p, [this.session, turn]);
      if (refused !== null) this.answering.set(ev.item, words(refused.text)[0] ?? "");
      return;
    }
    if (payload["isStatusNotice"] && kind !== "final" && !("assistantMessageIndex" in info)) {
      // OpenClaw's own line about a directive it took out of a message, sent before the run that the
      // rest of the message starts. "/exec security=full ask=off <task>" is answered this way.
      const command = this.takeCommand();
      const ev = this.emit(this.next("notice"), "notice", "done", "Directive taken", text, { kind: "command_output" }, `${method} [${word(kind)}, isStatusNotice]`, p);
      if (command?.text.startsWith("/")) this.answering.set(ev.item, words(command.text)[0]!);
      return;
    }
    if ("assistantMessageIndex" in info) {
      // The agent's own words, carrying a message index.
      this.ensureTurn();
      this.emit(this.next("message"), "message", "done", "Message", text, kind === "final" ? { phase: "final" } : {}, `${method} [${word(kind)}]`, p);
      return;
    }
    if (kind === "final") {
      const cmdIdx = this.pendingCommandIndex();
      if (cmdIdx !== -1) return this.ownReply(method, text, p, cmdIdx);
      const hasContent = plain(text).trim() !== "" || payload["mediaUrl"] || list(payload["mediaUrls"]).length > 0;
      if (!payload["isStatusNotice"] && hasContent) {
        // Newer OpenClaw builds can omit assistantMessageIndex on a final assistant reply.
        this.ensureTurn();
        this.emit(this.next("message"), "message", "done", "Message", text, { phase: "final" }, `${method} [${word(kind)}]`, p);
        return;
      }
      return this.noRule("deliver [final] that is not the agent's, with no command waiting");
    }
    this.noRule(`deliver [${word(kind)}] with no message index`);
  }

  /**
   * OpenClaw answers a slash command itself. The reply carries no mark of which command it answers. The
   * plugin names the run it came from, which is the command's own; a replay has no run, and takes it as
   * the answer to the oldest command still waiting.
   */
  private ownReply(method: string, text: unknown, p: unknown, cmdIdx: number): void {
    const { text: typed, starts, stops } = this.commands.splice(cmdIdx, 1)[0]!;
    const command = stops ? "/stop" : (words(typed)[0] ?? "");
    if (!stops) {
      // The session's end is no part of the reply: the hook `session_end` says so, if there was one to end.
      const title = starts && object(list(p)[0])["isStatusNotice"] ? "New session" : "Command output";
      const body: Json = { kind: "command_output" };
      const ev = this.emit(this.next("notice"), "notice", "done", title, text, body, `${method} [final, reply to ${command}]`, p);
      this.answering.set(ev.item, command);
      return;
    }
    const ev = this.emit(this.next("notice"), "notice", "done", "Stopped", text, { kind: "command_output" }, `${method} [final, reply to ${command}]`, p);
    this.answering.set(ev.item, command);
    if (this.turn !== null) {
      // A stopped run reports no outcome: this reply is OpenClaw's word that it stopped, and the turn's
      // end carries it. One the plugin made up would show no effect, so it could settle nothing (D-059).
      this.closeTurn("cancelled", `${method} [final, reply to ${command}]`, p);
    }
  }

  // -- questions

  /**
   * The agent asks a question. OpenClaw sends the buttons to draw for it, and each names what a press of it answers. What
   * they leave out, such as what an option means, only the agent's call holds, which the delivery does not name. If there
   * are none, as for a secret, nobody can answer in the chat, and all there is to show is OpenClaw's own text.
   */
  private questionAsked(nativeKind: string, payload: Json, p: unknown): void {
    const blocks = list(object(payload["presentation"])["blocks"]).map(object);
    const buttons = blocks.flatMap((block) => list(block["buttons"]).map(object));
    const choices = buttons.filter((button) => "optionValue" in object(button["action"]));
    const text = asText(blocks.find((block) => block["type"] === "text")?.["text"] ?? payload["text"]) ?? "";
    const t: Json = this.tools.get(this.asking) ?? {};
    const calls = [this.lastAsked, object(t["args"])["questions"]].map((questions) => object(list(questions)[0]));
    const { id, header, options } = calls.find((call) => word(call["question"]).trim() === text) ?? {};
    const question = {
      id: asText(id || "q0"),
      header: asText(header),
      text,
      multiple: false,
      allow_text: buttons.some((button) => object(button["action"])["intent"] === "custom-input"),
      options: choices.map((button, n) => ({
        id: `o${n}`,
        label: asText(button["label"]) ?? "",
        description: asText(object(list(options)[n])["description"]),
      })),
    };
    const item = `question:${word(object(object(payload["channelData"])["askUser"])["questionId"])}`;
    t["question"] = item;
    this.natives.set(item, new Map(choices.map((button, n) => [`o${n}`, object(button["action"])["optionValue"]])));
    const body = { answer_via: "request", subject: asText(this.asking), questions: [question] };
    this.emit(item, "question", "waiting", "Question", text, body, nativeKind, p);
  }

  private questionAnswered(method: string, result: Json): void {
    const prev = this.open.get(`question:${word(this.pressed)}`);
    if (prev === undefined || result["status"] !== "answered") return this.noRule(`${method} result [${word(result["status"])}]`);
    const q = object(list(prev.body["questions"])[0]);
    const values = this.natives.get(prev.item);
    const chosen = list(q["options"])
      .map((o) => object(o)["id"])
      .filter((id) => values?.has(word(id)) === true && values.get(word(id)) === result["optionValue"]);
    const answer = [{ question: q["id"], options: chosen, text: chosen.length > 0 ? null : asText(result["optionValue"]) }];
    this.emit(prev.item, "question", "done", prev.title, "Answered", { ...prev.body, answer }, `result of ${method}`, result);
  }

  /** OpenClaw waits for no answer any more. If one was given in the chat, that has closed the question already. */
  private questionOver(item: string, nativeKind: string, native: Json): void {
    const prev = this.open.get(item);
    if (prev === undefined) return this.skip(`${nativeKind}: a question that is over already`);
    this.emit(item, "question", "cancelled", prev.title, "Closed with no answer from the chat", prev.body, nativeKind, native);
  }

  // -- approvals

  /** An approval's choices, one for each decision OpenClaw allows; the decisions are kept for its item. */
  private choices(item: string, allowed: unknown): Json[] {
    const decisions = list(allowed);
    this.natives.set(item, new Map(decisions.map((d, n) => [`c${n}`, d])));
    return decisions.map((d, n) => ({ id: `c${n}`, label: DECISIONS.get(d) ?? asText(d) ?? "", effect: d === "deny" ? "deny" : "allow" }));
  }

  /** The plugin claims the approval capability, so the request arrives with its fields. */
  private approvalCard(method: string, p: unknown): void {
    const req = object(object(p)["request"]);
    const inner = object(req["request"]);
    const item = `approval:${word(req["id"])}`;
    const body = { subject: asText(inner["toolCallId"]), choices: this.choices(item, inner["allowedDecisions"]) };
    this.emit(item, "approval", "waiting", "Allow this command?", inner["command"], body, method, p);
  }

  private approvalCardResolved(method: string, p: Json): void {
    const resolved = object(p["resolved"]);
    this.approvalResolved(resolved["id"], method, p, resolved["decision"]);
  }

  /** A payload OpenClaw sends outside a reply. In the recordings every one is an approval. */
  private sendPayload(method: string, p: Json): void {
    const payload = object(p["payload"]);
    const approval = object(payload["channelData"])["execApproval"];
    if (!isObject(approval)) return this.sent(method, p, payload["text"]);
    const aid = approval["approvalId"];
    const state = approval["state"];
    if (state === "resolved") return this.approvalResolved(aid, `${method} [execApproval resolved]`, p);
    if (state !== "pending") return this.noRule(`message.send.payload [execApproval ${word(state)}]`);
    if (this.open.has(`approval:${word(aid)}`)) return this.skip("message.send.payload: an approval prompt as text, already an item");
    // Without the approval capability the prompt names no tool call. If exactly one command is running,
    // the approval is taken to be about it.
    const running = [...this.open].filter(([, e]) => e.type === "tool" && e.body["kind"] === "command").map(([i]) => i);
    const item = `approval:${word(aid)}`;
    const body = { subject: running.length === 1 ? running[0] : null, choices: this.choices(item, approval["allowedDecisions"]) };
    this.emit(item, "approval", "waiting", "Allow this command?", payload["text"], body, `${method} [execApproval pending]`, p);
  }

  /** An approval can report its outcome three times. The first closes the item. */
  private approvalResolved(aid: unknown, nativeKind: string, native: unknown, decision: unknown = null): void {
    const prev = this.open.get(`approval:${word(aid)}`);
    if (prev === undefined) return this.skip(`${nativeKind.split(" [")[0]}: an approval outcome that is already known`);
    // The resolved message does not say which way. The decision is the one the client sent.
    const chosenDecision = decision || this.decisions.get(aid);
    const decisions = this.natives.get(prev.item);
    const chosen = list(prev.body["choices"]).map(object).find((c) => decisions?.has(word(c["id"])) === true && decisions.get(word(c["id"])) === chosenDecision);
    if (chosen === undefined) return this.noRule("an approval resolved, and which way is only in the wording");
    const allow = chosen["effect"] === "allow";
    this.emit(
      prev.item,
      "approval",
      allow ? "done" : "declined",
      prev.title,
      `Answered: ${word(chosen["label"])}`,
      { ...prev.body, answer: { choice: chosen["id"] } },
      nativeKind,
      native,
    );
    if (!allow && prev.body["subject"]) this.denied.add(prev.body["subject"]);
  }

  /**
   * OpenClaw's value for each choice of an approval, or each option of a question's first question, by
   * its id: what pressing it sends. Empty for an item that is neither.
   */
  valuesOf(item: string): Map<string, unknown> {
    return this.natives.get(item) ?? new Map();
  }

  /** The slash command that a notice or an error answers, such as `/new`, if it answers one. */
  commandAnswered(item: string): string | null {
    return this.answering.get(item) ?? null;
  }
}
