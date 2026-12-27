// Every OpenClaw recording, changed at random, through the translator: see `changed.ts`. The plugin goes with OpenClaw,
// so what is open then is the core's to close (D-070).

import assert from "node:assert/strict";
import { test } from "node:test";
import { Translator } from "../src/translate.ts";
import { testChanged } from "./changed.ts";

// A tool's end with its delivery, the thinking so far, and what the plugin asked OpenClaw for.
const TOGETHER = /and its tool delivery$|^onReasoningEnd|-registry\.|-runtime\./;

testChanged(new URL("../../../fixtures/recordings/openclaw/", import.meta.url), () => new Translator(), TOGETHER);

// Found with more cases than run every time.
test("a tool call whose start comes a second time still ends with its kind and its name", () => {
  const translator = new Translator();
  const hook = (method: string, params: object) =>
    translator.feed({ dir: "in", via: "hook", msg: { method, params: { toolCallId: "t-1", name: "exec", ...params } } });
  hook("onItemEvent", { phase: "start", commandBearing: true });
  hook("onToolStart", { phase: "start", args: { command: "touch x" } });
  hook("onItemEvent", { phase: "start", commandBearing: true });
  const [ended] = hook("onCommandOutput", { phase: "end", itemId: "i-1", status: "completed", exitCode: 0 });
  assert.equal(ended?.state, "done");
  assert.deepEqual([ended.body["kind"], ended.body["name"], ended.body["command"]], ["command", "exec", "touch x"]);
});
