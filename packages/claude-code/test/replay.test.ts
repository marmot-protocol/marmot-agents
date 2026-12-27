// Every Claude Code recording, replayed through the translator, gives its expected events
// (`fixtures/recordings/claude/expected`). `MARMOT_AGENT_WRITE_EXPECTED=1` writes them again, for a
// change to the translation that is meant: the recording and the event model
// (`docs/design/event-model.md`) say whether an event is right, not this test.

import assert from "node:assert/strict";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { test } from "node:test";
import type { AgentEvent } from "../src/event.ts";
import { Translator, type Line } from "../src/translate.ts";

const folder = new URL("../../../fixtures/recordings/claude/", import.meta.url);

function lines(url: URL): unknown[] {
  return readFileSync(url, "utf8")
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line) as unknown);
}

/** An event as a line of a file, with a blank after each comma and colon, as the recordings have it. */
function written(event: AgentEvent): string {
  return JSON.stringify(event, null, 1).replace(/,\n */g, ", ").replace(/\n */g, "") + "\n";
}

function replay(name: string): { events: AgentEvent[]; translator: Translator } {
  const translator = new Translator();
  const events: AgentEvent[] = [];
  for (const line of lines(new URL(name, folder)) as Line[]) {
    const made = translator.feed(line);
    for (const event of made) {
      if (event.native !== undefined) {
        // The native message is the harness's whole message, as it was handed over (D-059).
        assert.equal(event.native.payload, line.msg, `${name}: the native message of ${event.item}`);
      }
    }
    events.push(...made);
  }
  return { events, translator };
}

const recordings = readdirSync(folder)
  .filter((name) => name.endsWith(".jsonl"))
  .sort();

for (const name of recordings) {
  test(`${name} gives its expected events`, () => {
    const { events, translator } = replay(name);
    assert.deepEqual([...translator.unknown], [], "every message has a rule");
    const file = new URL(`expected/${name}`, folder);
    if (process.env["MARMOT_AGENT_WRITE_EXPECTED"]) writeFileSync(file, events.map(written).join(""));
    // An event goes to the core as JSON, so it is compared as JSON.
    assert.deepEqual(JSON.parse(JSON.stringify(events)), lines(file));
  });
}

test("the Claude Code recordings are here, each with its expected events and no others", () => {
  assert.ok(recordings.length > 0, "no recordings found");
  for (const name of recordings) assert.notDeepEqual(lines(new URL(name, folder)), [], `${name} is empty`);
  assert.deepEqual(readdirSync(new URL("expected/", folder)).sort(), recordings);
});
