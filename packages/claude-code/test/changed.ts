// Every recording of a harness, changed at random and read by its translator (D-243): a field with something else in it
// or left out, a line repeated, dropped or swapped with the next, or nothing more after a line. Whatever a line holds
// then:
//
// - Nothing throws.
// - Every event is one the core reads (`fixtures/socket`): it drops any other, so the chat would lose it all the same.
// - D-007: an event's native message is what the lines held, as it was.
//
// And while each line still says what was recorded, in its order, no item but a session's opens again once it ended, and
// none is left open once the connector has ended the session, where it can. These are what the built-in drivers are held
// to (`crates/marmot-agent-conformance/tests/translators.rs`), but for the numbers of the events, which the core gives a
// connector's itself.
//
// A case is a recording's name and a number, and those two alone make it. So a test that fails names both and no value,
// and the same case is made again from them. `python/tests/changed.py` and `test_changed.py` do the same for Hermes.
//
// The packages `claude-code` and `openclaw` each have this file, the same in both, as each is installed on its own.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";
import type { AgentEvent } from "../src/event.ts";
import type { Line } from "../src/translate.ts";
import { eventProblems } from "./protocol.ts";

/** How many times each recording is changed. */
const RUNS = Number(process.env["MARMOT_AGENT_CHANGED_RUNS"] ?? 200);
assert.ok(RUNS > 0, "MARMOT_AGENT_CHANGED_RUNS is no number above 0, so nothing would be checked");

/** What a field is changed to: something of every kind JSON has. */
const VALUES: unknown[] = [null, true, 7, -1, 0.5, "", "x", [], ["x"], {}, { x: "x" }];
/** What happens to lines. After the first two, each still says what was recorded, in the order it was. */
const MOVES = ["repeat", "end", "drop", "swap"] as const;

type Holder = Record<string, unknown>;

/** Every place in a message, at any depth: what holds it, and its key there. */
function places(value: unknown, found: [Holder, string][] = []): [Holder, string][] {
  if (typeof value !== "object" || value === null) return found;
  for (const [key, inner] of Object.entries(value)) {
    found.push([value as Holder, key]);
    places(inner, found);
  }
  return found;
}

/**
 * Case `number` of the recording `name`, and whether its lines are in order: in one case of four they are only repeated or
 * cut off at the end. In the others they are dropped and swapped too, and half as many fields change as there are lines.
 */
function changed(recorded: Line[], name: string, number: number): { lines: Line[]; inOrder: boolean } {
  let thrown = 0;
  const below = (limit: number) => createHash("sha256").update(`${name} ${number} ${thrown++}`).digest().readUInt32LE() % limit;
  const lines = [...recorded];
  const inOrder = below(4) === 0;
  for (let left = below(4); left > 0 && lines.length > 0; left--) {
    const at = below(lines.length);
    const move = MOVES[below(inOrder ? 2 : 4)];
    if (move === "repeat") lines.splice(at, 0, lines[at]!);
    else if (move === "end") lines.length = at;
    else if (move === "drop") lines.splice(at, 1);
    else lines.splice(at, 2, ...lines.slice(at, at + 2).reverse());
  }
  for (let left = inOrder ? 0 : Math.ceil(lines.length / 2); left > 0; left--) {
    const at = below(lines.length);
    const line = structuredClone(lines[at]!); // the recorded line is every other case's too
    const found = places(line.msg);
    if (found.length === 0) continue;
    const [holder, key] = found[below(found.length)]!;
    const value = below(VALUES.length + 1);
    if (value < VALUES.length) holder[key] = VALUES[value];
    else if (Array.isArray(holder)) holder.splice(Number(key), 1);
    else delete holder[key];
    lines[at] = line;
  }
  return { lines, inOrder };
}

const looked = new Map<string, string[]>();

/** What is wrong with an event as the connector sends it, looked at once however many cases make it. */
function problems({ harness: _h, seq: _s, native, ...event }: AgentEvent): string[] {
  const sent = { ...event, chat: "chat", ...(native && { native: { ...native, payload: null } }) }; // the core takes any
  const key = JSON.stringify(sent);
  const wrong = looked.get(key) ?? eventProblems(sent);
  looked.set(key, wrong);
  return wrong;
}

/** Whether `sought` is `value`, or is in it at any depth: the thing itself, not one like it. */
function holds(value: unknown, sought: unknown): boolean {
  return value === sought || (typeof value === "object" && value !== null && Object.values(value).some((v) => holds(v, sought)));
}

/**
 * Whether a native message is one that these lines held, or the whole of one of its fields, or, when the translator put it
 * `together` itself, whether each part of it came. It is null when the harness gave none.
 */
function came(native: unknown, lines: Line[], together: boolean): boolean {
  if (native === null || lines.some(({ msg }) => msg === native || Object.values(msg as object).includes(native))) return true;
  return together && Object.values(native as object).every((part) => lines.some(({ msg }) => holds(msg, part)));
}

/** A translator, and what the connector has it say once the session is over for good, where it can. */
export interface Reader {
  feed(line: Line): AgentEvent[];
  end?(): AgentEvent[];
}

/** What goes wrong when the harness says these lines, by kind and place, never by value. */
function wrongWith(reader: Reader, lines: Line[], inOrder: boolean, together: RegExp): string[] {
  const wrong: string[] = [];
  const last = new Map<string, AgentEvent>();
  const isOpen = (event: AgentEvent | undefined) => event?.state === "running" || event?.state === "waiting";
  const take = (events: AgentEvent[], read: Line[]) => {
    for (const event of events) {
      wrong.push(...problems(event).map((problem) => `a ${event.type}: ${problem}`));
      if (event.native && !came(event.native.payload, read, together.test(event.native.kind))) {
        wrong.push(`the native message of a ${event.type} never came`);
      }
      if (event.type === "session") continue;
      if (inOrder && last.has(event.item) && !isOpen(last.get(event.item)) && isOpen(event)) {
        wrong.push(`a ${event.type} is ${event.state} after it ended`);
      }
      last.set(event.item, event);
    }
  };
  try {
    lines.forEach((line, n) => take(reader.feed(line), lines.slice(0, n + 1)));
    if (reader.end === undefined) return wrong;
    take(reader.end(), lines);
  } catch (error) {
    const { name, stack } = error as Error;
    return [...wrong, `${name} at ${/translate\.ts:\d+/.exec(stack ?? "")?.[0]}`];
  }
  if (inOrder) wrong.push(...[...last.values()].filter(isOpen).map((event) => `a ${event.type} is left ${event.state}`));
  return wrong;
}

/**
 * A test for each recording in `folder`, each case of it read by a translator of its own. `together` matches the kinds of
 * the native messages that the translator puts together itself.
 */
export function testChanged(folder: URL, reader: () => Reader, together = /^$/): void {
  for (const name of readdirSync(folder).filter((file) => file.endsWith(".jsonl")).sort()) {
    test(`${name}, changed at random, is read whatever it holds`, () => {
      const text = readFileSync(new URL(name, folder), "utf8");
      const all = text.split("\n").filter((line) => line.trim() !== "").map((line) => JSON.parse(line) as Line);
      // Neither translator reads the recorder's notes, or what the plugin returned to OpenClaw.
      const recorded = all.filter(({ via }) => via !== "note" && via !== "result");
      const asRecorded = JSON.stringify(recorded);
      const failed: string[] = [];
      for (let number = 0; number < RUNS; number++) {
        const { lines, inOrder } = changed(recorded, name, number);
        const wrong = wrongWith(reader(), lines, inOrder, together);
        if (wrong.length > 0) failed.push(`${name} ${number}: ${[...new Set(wrong)].join("; ")}`);
      }
      if (JSON.stringify(recorded) !== asRecorded) failed.push(`${name}: a line was changed as it was read`);
      if (failed.length > 0) assert.fail([`${failed.length} of ${RUNS} cases:`, ...failed.slice(0, 20)].join("\n"));
    });
  }
}
