/**
 * An agent event, and the parts of one that every translator writes in the same way.
 *
 * The packages `claude-code` and `openclaw` each have this file, the same in both, as each is installed on its own.
 */

import { asText, isObject, object, word, type Json } from "./fields.ts";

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

/** The harness's own message: its kind, and the message itself as it was handed over (D-059). */
export interface Native {
  kind: string;
  payload: unknown;
}

/**
 * An agent event, in the shape `marmot-agent-events` reads: a field with no value is left out, and so
 * is a flag that is false or a list of changes or steps that is empty. `body` holds the item type's
 * own fields (`crates/marmot-agent-events/src/body.rs`).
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

/** An event as it goes to the core: the translator's, with `chat`, `prompts` and `settles` added. */
export type CoreEvent = Omit<AgentEvent, "harness" | "seq"> & {
  chat: string;
  prompts?: string[];
  settles?: string[];
};

/** An event as the translator keeps it, before the fields with no value are left out. */
export interface Kept {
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

/** The events that a translator made, as they go out: with the harness's name, and without the fields that have no value. */
export function written(harness: string, made: Kept[]): AgentEvent[] {
  return made.map((event) => crateShape({ harness, ...event }) as AgentEvent);
}

/** A slash command: always a name and a hint, the hint empty when it takes nothing (D-045). */
export function command(name: unknown, description: unknown = null, hint: unknown = null): Json {
  return { name: asText(name), description: asText(description), hint: asText(hint || "") };
}

/** A session item's text: its settings that have a value, shown by its label if it has one (D-201). */
export function settingsText(settings: Json[]): string {
  return settings
    .filter((x) => x["value"] !== null && x["value"] !== undefined)
    .map((x) => {
      const value = word(x["value"]);
      const labels = object(x["option_labels"]);
      return `${word(x["label"])}: ${Object.hasOwn(labels, value) ? word(labels[value]) : value}`;
    })
    .join(", ");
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

export function toolTitle(kind: unknown, state: State): string {
  const [doing, done] = VERBS.get(kind) ?? ["Using a tool", "Used a tool"];
  return state === "running" ? doing : state === "done" ? done : `${doing}: ${state}`;
}
