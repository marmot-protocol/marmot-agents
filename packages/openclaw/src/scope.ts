/**
 * What an agent may reach from a Marmot chat with OpenClaw's own tools (D-042, D-222, D-224).
 *
 * OpenClaw's session tools reach every session by default. From a Marmot chat they reach that chat alone, so
 * that nobody there gets at what was said in another. Only from the owner's own two-person chat, which the
 * core names, may the agent list, search and read its other chats, have a job scheduled, write on the person's other
 * messengers, and use what OpenClaw keeps to its owner, and there only while it answers the owner and has no goal to go on
 * with, or in a job that was made there. From no Marmot chat may it write in another, or prompt another's session, and nor
 * may a job that was made in one. A call from anywhere else is left as it is: the person's other messengers, their command
 * line, the jobs they made there.
 *
 * The tools, their parameters and the shapes of the session keys are those of OpenClaw 2026.11.5
 * (`docs/reference/openclaw-messages.md`).
 */

type Json = Record<string, unknown>;

/**
 * The owner's id in their own two-person chat, and nowhere else (D-224). OpenClaw takes for its owner whom its
 * settings list by id. The core's ids are not known before the first message, so the owner gets this one, which the
 * installer lists (`install/openclaw.sh`). OpenClaw shows it to the model in every Marmot chat, as a sender on its list.
 */
export const OWNER = "owner-in-own-chat";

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
  // A session made on its own belongs to no chat: it would reach every one. The agent has one list of scheduled jobs,
  // one of standing intents and one of meeting notes for all its chats, and OpenClaw's system agent has one
  // conversation for all.
  ["sessions_create", ["every", "none"]],
  ["automations", ["own", "none"]],
  ["intent", ["own", "none"]],
  ["transcripts", ["every", "none"]],
  ["openclaw", ["every", "none"]],
  // The rest of what OpenClaw keeps to its owner. OpenClaw alone would leave these open to everybody whom its settings
  // list as one, in every chat, and to what the owner started, also once somebody else has written.
  ...["computer", "gateway", "mobile_ui", "nodes", "plugins", "portal", "screen", "terminal"].map((tool) => [tool, ["every", "none"]] as const),
  // These change a session, prompt one, or write to a chat. The first has actions for the owner that name no session.
  ["sessions", ["own", "none"]],
  ["sessions_send", ["own", "own"]],
  ["conversations_send", ["none", "none"]],
  ["conversations_turn", ["none", "none"]],
]);

/** The names of those tools, as OpenClaw's hook for a tool call takes them. */
export const SCOPED_TOOLS = [...TOOLS.keys()];

const LOOKING =
  "This works only in the owner's own two-person chat with the agent, and there only in the turn that answers a message of the owner's, or in a scheduled job. Here the agent reaches this chat alone. A helper should hand the question back, so that the agent looks it up itself when it next answers the owner.";
const PURSUING =
  "While this chat has an active goal (/goal), the agent reaches this chat alone, also when it answers the owner: OpenClaw has it go on with the goal in every answer, and does not say who set it. Tell the owner to pause the goal (/goal pause) or to clear it (/goal clear), and then to ask again.";
const WRITING = "From a Marmot chat the agent can write only in that chat, and can prompt no other chat's session.";
const SCHEDULING =
  "A job made in a Marmot chat works for that chat alone. Give it a message for the agent (payload.kind agentTurn), in the current or an isolated session, and name no other Marmot chat or session.";

/**
 * The session of a Marmot chat, or one that OpenClaw keeps under it. The core's ids of chats begin with `c-` (D-036). A
 * key with another id is from the connector of before the move: no chat has it, and a job made there is its operator's.
 */
const MARMOT_SESSION = /^agent:[^:]+:marmot:group:(c-[^:]+)/;

/**
 * The session of a scheduled job or of a hook, which OpenClaw runs for its operator, in the shapes that release
 * 2026.11.5 makes. The agent's main session is not among them, although a job or a heartbeat can run in it: other
 * messengers' direct chats share it by default, so what it sends may come from any of them (D-219).
 */
const OPERATOR_SESSION = /^agent:[^:]+:(?:cron|hook):.+$/;

/**
 * A job's own part of its session's key: a run's ends in the run, and a script's in `trigger`. Unless its session is
 * persistent, a webhook's run has such a key too, with an id that OpenClaw's scheduler never hears of.
 */
const JOB_SESSION = /^agent:[^:]+:cron:(.+?)(?::run:.+|:trigger)?$/;

/** What OpenClaw knows of where a session comes from. */
export interface Sessions {
  /** The stored entry of a session. */
  entry(session: { agentId: string; sessionKey: string }): Promise<unknown>;
  /** The session a scheduled job was made in, empty if it was made in none. Nothing for a job that the scheduler does not know. */
  maker(job: string): Promise<string | undefined>;
}

/** What the rules ask of the plugin and of OpenClaw. */
export interface Chats extends Sessions {
  /**
   * The runs of OpenClaw that answer the owner's messages in this chat, their own two-person one, as the core said, each
   * with whether it answers them alone, with no goal to go on with. Null if the last prompt there was not theirs.
   */
  owners(chat: string): ReadonlyMap<string, Promise<boolean>> | null;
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
 * The session a scheduled job was made in, empty if it was made in none. Empty for a webhook's run too, which is no job.
 * The scheduler knows neither that nor a job that is gone, and such a job may have been made in a Marmot chat. What tells
 * them apart is a mark that OpenClaw keeps with the session of a webhook's run, and with no job's. Without it, this throws.
 */
async function madeIn(agentId: string, job: string, sessions: Sessions): Promise<string> {
  const made = await sessions.maker(job);
  if (made !== undefined) return made;
  const run = object(await sessions.entry({ agentId, sessionKey: `agent:${agentId}:cron:${job}` }));
  if (text(run["hookExternalContentSource"]) !== "") return "";
  throw new Error("marmot: OpenClaw's scheduler does not know this job");
}

/**
 * The Marmot chat a session goes back to, if any: its own, or that of the session which started this helper, or which
 * made this scheduled job. Neither key says: a helper's stored entry names the session that started it, and OpenClaw's
 * scheduler the one that made a job. `operator` says whether a job or a hook lies on the way.
 */
async function origin(key: string, sessions: Sessions): Promise<{ chat: string | undefined; operator: boolean }> {
  const seen = new Set<string>();
  let operator = false;
  for (let at = key; !seen.has(at); ) {
    seen.add(at);
    const chat = MARMOT_SESSION.exec(at)?.[1];
    const agentId = /^agent:([^:]+):/.exec(at)?.[1];
    if (chat !== undefined || agentId === undefined) return { chat, operator };
    operator ||= OPERATOR_SESSION.test(at);
    const job = JOB_SESSION.exec(at)?.[1];
    if (job !== undefined) at = await madeIn(agentId, job, sessions);
    else {
      const entry = object(await sessions.entry({ agentId, sessionKey: at }));
      at = text(entry["spawnedBy"]) || text(entry["parentSessionKey"]);
    }
  }
  return { chat: undefined, operator };
}

/**
 * Why what a session sends may not go to a chat, or null if it may. An agent acts only in the chat its session belongs to
 * (D-042). That is the one whose turn is open in the session (`speaking`), as several chats may share it, or else the one
 * that the session's key names. A scheduled job that was made in a Marmot chat writes in that one (D-224). Every other
 * job, a hook and a send that names no session may reach any chat. Every other session is refused, such as the agent's
 * main one, or one of a kind this plugin does not know (D-219).
 */
export async function refused(key: string, to: string, speaking: string[], sessions: Sessions): Promise<string | null> {
  if (to === "") return "marmot: a send to no chat";
  const own = key.replace(/^agent:[^:]+:/, "") === `marmot:group:${to}`.toLowerCase();
  const operators = async () => {
    const from = await origin(key, sessions);
    return from.chat === undefined || from.chat === to;
  };
  const allowed = speaking.length > 0 ? speaking.includes(to) : own || key === "" || (OPERATOR_SESSION.test(key) && (await operators()));
  return allowed ? null : "marmot: an agent may send only to the chat its session belongs to";
}

/** The texts a tool was given, each with the last part of its field's name. */
function texts(value: unknown, name = ""): [name: string, said: string][] {
  if (typeof value === "string") return [[name.replace(/^.*\./, "").trim(), value.trim()]];
  if (typeof value !== "object" || value === null) return [];
  return Object.entries(value).flatMap(([key, inner]) => texts(inner, Array.isArray(value) ? name : key));
}

/** The object in a text that is JSON. */
function parsed(json: string): Json {
  try {
    return object(JSON.parse(json));
  } catch {
    return {};
  }
}

/** The fields of a job that hold words, which may be anything. */
const WORDS = ["message", "text", "script", "name", "displayName", "description", "content", "summary"];

/**
 * Whether what is asked of the scheduler keeps to its chat. What a job's run sends is judged where it goes out, but the
 * notice of a failed job and the result of a script go out in no session's name, so their target is judged here. It is
 * known by its form, whichever field it stands in: the tool takes a job's fields nested, side by side, with dotted
 * names, or all in one text. An event for the agent's main session, which alone has a `text`, is refused too, as its
 * answer may not go to the chat (D-219).
 */
async function scheduled(params: Json, own: (key: string) => Promise<boolean>): Promise<boolean> {
  const job = typeof params["job"] === "string" ? parsed(params["job"]) : params["job"];
  for (const [name, said] of texts({ ...params, job })) {
    if (name === "text" && text(params["action"]) !== "wake") return false;
    if (WORDS.includes(name)) continue;
    const value = said.toLowerCase();
    if (value === "systemevent") return false;
    // A chat's id, or a session's key that ends in one.
    const chat = /(?:^|:)(c-[\da-z-]+)$/.exec(value)?.[1];
    if (chat !== undefined && !(await own(`agent:main:marmot:group:${chat}`))) return false;
    if (/session_?(?:key|target)/i.test(name) && !["", "isolated"].includes(value) && !(await own(value.replace(/^session:(?=agent:)/, "")))) return false;
  }
  return true;
}

/** The call kept to the chat it comes from: its parameters, changed if they must be, or null if it reaches further. */
async function kept(tool: string, params: Json, own: (key: string) => Promise<boolean>): Promise<Json | null> {
  // What it sends to a Marmot chat is judged where it goes out (D-219).
  if (tool === "message") return text(params["action"]) === "send" && ["", "marmot"].includes(text(params["channel"]).toLowerCase()) ? params : null;
  // With any other corpus, or none, it may also search saved sessions.
  if (tool === "memory_search") return text(params["corpus"]) === "wiki" ? params : { ...params, corpus: "memory" };
  if (tool === "sessions_spawn") return (params["visible"] ?? false) === false || (await own("current")) ? params : null;
  if (tool === "automations") return (await scheduled(params, own)) ? params : null;
  // It would else wait for the owner's words in every chat that is their own: they have one id in all of them.
  if (tool === "intent") return { ...params, scope: "conversation" };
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
  const { sessionKey, runId, requester } = object(context);
  const { chat, operator } = await origin(text(sessionKey), chats);
  // Not from a Marmot chat, as far as anything says. One that OpenClaw calls Marmot's and that the plugin cannot
  // place, such as several chats sharing one session, is not the owner's own, and no session is known to be its own.
  if (chat === undefined && (operator || object(requester)["channel"] !== "marmot")) return undefined;
  const job = JOB_SESSION.test(text(sessionKey));
  // Much runs in the owner's chat that is no answer to them: what somebody asked for who has left since, a helper, a turn
  // towards a goal. OpenClaw takes some of it for its owner's, so what it says of who started a call counts for nothing.
  // Only the runs that answer the owner alone reach further, and a job, which only such a run can make from a Marmot chat.
  // A job may always look after itself.
  const runs = () => (chat === undefined ? null : chats.owners(chat));
  const alone = await runs()?.get(text(runId));
  const answers = () => runs()?.has(text(runId)) === true;
  const may = (): Reach => {
    const owners = job ? runs() !== null : alone === true && answers();
    return reach[owners || (job && tool === "automations") ? 0 : 1];
  };
  if (may() === "every") return undefined;
  const own = async (key: string): Promise<boolean> => {
    if (chat === undefined || key === "current") return chat !== undefined;
    const to = await origin(key, chats);
    // A job reaches further than a chat may, so a chat does not get to prompt one.
    return to.chat === chat && (operator || !to.operator);
  };
  const allowed = await kept(tool, params, own);
  // Asked again after the last look-up: somebody else may have written meanwhile.
  if (allowed === null || may() === "none") {
    const further = tool === "automations" ? SCHEDULING : WRITING;
    return { block: true, blockReason: may() === reach[0] ? further : alone === false && answers() ? PURSUING : LOOKING };
  }
  return allowed === params ? undefined : { params: allowed };
}
