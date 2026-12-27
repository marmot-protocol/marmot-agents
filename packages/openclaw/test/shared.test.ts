// What this package shares with the Claude Code package. Each is installed on its own, so each has a copy of these files.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const SHARED = ["src/event.ts", "src/fields.ts", "src/fit.ts", "src/socket.ts", "test/changed.ts", "test/protocol.ts"];

for (const file of SHARED) {
  test(`${file} is the same in both packages`, () => {
    const [ours, theirs] = [`packages/openclaw/${file}`, `packages/claude-code/${file}`];
    const read = (path: string) => readFileSync(new URL(`../../../${path}`, import.meta.url), "utf8");
    assert.ok(read(ours) === read(theirs), `They differ. Copy the one that you changed over the other: cp ${theirs} ${ours}, or the other way round.`);
  });
}
