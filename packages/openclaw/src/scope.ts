/**
 * What an agent may reach from a Marmot chat with OpenClaw's own tools (D-042, D-222).
 *
 * OpenClaw's session tools reach every session by default. From a Marmot chat they reach that chat alone, so
 * that nobody there gets at what was said in another. Only from the owner's own two-person chat, which the
 * core names, may the agent list, search and read its other chats, and write on the person's other messengers.
 * From no Marmot chat may it write in another, or prompt another's session. A call from anywhere else is left
 * as it is: the person's other messengers, their command line, their scheduled jobs.
 *
 * The tools, their parameters and the shapes of the session keys are those of OpenClaw 2026.11.5
 * (`docs/reference/openclaw-messages.md`).
 */

import { OPERATOR_SESSION } from "./connector.ts";

type Json = Record<string, unknown>;

/** What a tool may reach: every chat, the chat the call comes from, or nothing at all. */
type Reach = "every" | "own" | "none";

/**
 * OpenClaw's tools that reach beyond the chat a call comes from, and what each may reach from the owner's own
 * two-person chat and from any other Marmot chat. A tool that cannot be kept to one chat is off in the others.
 */
const TOOLS = new Map<string, readonly [owners: Reach, others: Reach]>([
  ["sessions_list", ["every", "none"]],
  ["conversations_list", ["every", "none"]],
  ["sessions_search", ["every", "own"]],
  ["sessions_history", ["every", "own"]],
  ["session_status", ["every", "own"]],
  ["memory_search", ["every", "own"]],
  // It also reads what other messengers hold, and writes there.
  ["message", ["every", "own"]],
  // A helper that is shown as a session of its own is known only by the session that started it.
  ["sessions_spawn", ["every", "own"]],
  // A session made on its own, and a scheduled job, belong to no chat: they would reach every one. The agent has
  // one list of standing intents and one of meeting notes for all its chats, and OpenClaw's system agent has one
  // conversation for all.
  ["sessions_create", ["every", "none"]],
  ["automations", ["every", "none"]],
  ["intent", ["every", "none"]],
  ["transcripts", ["every", "none"]],
  ["openclaw", ["every", "none"]],
  // These change a session, prompt one, or write to a chat.
  ["sessions", ["own", "own"]],
  ["sessions_send", ["own", "own"]],
  ["conversations_send", ["none", "none"]],
  ["conversations_turn", ["none", "none"]],
]);

/** The names of those tools, as OpenClaw's hook for a tool call takes them. */
export const SCOPED_TOOLS = [...TOOLS.keys()];

const LOOKING = "This works only in the owner's own two-person chat with the agent. Here the agent reaches this chat alone.";
const WRITING = "From a Marmot chat the agent can write only in that chat, and can prompt no other chat's session.";

/** The session of a Marmot chat, or one that OpenClaw keeps under it. */
const MARMOT_SESSION = /^agent:[^:]+:marmot:group:([^:]+)/;

/** What the rules ask of the plugin and of OpenClaw. */
export interface Chats {
  /** Whether the core last called this chat the owner's own two-person chat. */
  owners(chat: string): boolean;
  /** OpenClaw's stored entry of a session. */
  entry(session: { agentId: string; sessionKey: string }): Promise<unknown>;
}

function object(value: unknown): Json {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Json) : {};
}

function text(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

/** The session key a tool was given, read as OpenClaw's tools read it: in snake case too, if that is all there is. */
function sessionKey(params: Json): string {
  return text(Object.hasOwn(params, "sessionKey") ? params["sessionKey"] : params["session_key"]);
}

/**
 * The session a session goes back to: the chat, or whatever else, that started the helper which started this
 * one. A helper's own key does not say; its stored entry names the session that started it.
 */
async function origin(key: string, chats: Chats): Promise<string> {
  const seen = new Set<string>();
  let at = key;
  while (!MARMOT_SESSION.test(at) && !seen.has(at)) {
    seen.add(at);
    const agentId = /^agent:([^:]+):/.exec(at)?.[1];
    if (agentId === undefined) break;
    const entry = object(await chats.entry({ agentId, sessionKey: at }));
    const parent = text(entry["spawnedBy"]) || text(entry["parentSessionKey"]);
    if (parent === "") break;
    at = parent;
  }
  return at;
}

/** The call kept to the chat it comes from: its parameters, changed if they must be, or null if it reaches further. */
async function kept(tool: string, params: Json, own: (key: string) => Promise<boolean>): Promise<Json | null> {
  // What it sends to a Marmot chat is judged where it goes out (D-219).
  if (tool === "message") return text(params["action"]) === "send" && ["", "marmot"].includes(text(params["channel"]).toLowerCase()) ? params : null;
  // With any other corpus, or none, it may also search saved sessions.
  if (tool === "memory_search") return text(params["corpus"]) === "wiki" ? params : { ...params, corpus: "memory" };
  if (tool === "sessions_spawn") return (params["visible"] ?? false) === false || (await own("current")) ? params : null;
  const key = sessionKey(params);
  // With no session named, one searches them all, and one takes a label or an agent instead.
  if (key === "" && tool === "sessions_search") return kept(tool, { ...params, sessionKey: "current" }, own);
  if (key === "" && tool === "sessions_send") return null;
  const targets = Array.isArray(params["targets"]) ? params["targets"].map(object) : [];
  const named = [params, ...targets].flatMap((from) => [text(from["sessionKey"]), text(from["session_key"])]);
  for (const session of named) if (session !== "" && !(await own(session))) return null;
  return params;
}

/** What OpenClaw is told about a tool call before it runs: nothing to let it run, or a refusal, or other parameters. */
export async function scoped(event: unknown, context: unknown, chats: Chats): Promise<Json | undefined> {
  const tool = text(object(event)["toolName"]);
  const reach = TOOLS.get(tool);
  if (reach === undefined) return undefined;
  const params = object(object(event)["params"]);
  const from = await origin(text(object(context)["sessionKey"]), chats);
  const chat = MARMOT_SESSION.exec(from)?.[1];
  // Not from a Marmot chat, as far as anything says. One that OpenClaw calls Marmot's and that the plugin cannot
  // place, such as several chats sharing one session, is not the owner's own, and no session is known to be its own.
  const requester = object(object(context)["requester"])["channel"];
  if (chat === undefined && (OPERATOR_SESSION.test(from) || requester !== "marmot")) return undefined;
  const may = reach[chat !== undefined && chats.owners(chat) ? 0 : 1];
  if (may === "every") return undefined;
  const own = async (key: string): Promise<boolean> =>
    chat !== undefined && (key === "current" || MARMOT_SESSION.exec(await origin(key, chats))?.[1] === chat);
  const allowed = may === "own" ? await kept(tool, params, own) : null;
  if (allowed === null) return { block: true, blockReason: reach[0] === "every" ? LOOKING : WRITING };
  return allowed === params ? undefined : { params: allowed };
}
