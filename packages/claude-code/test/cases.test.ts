// Cases no recording holds, with messages written by hand in the shapes the recordings have. The
// recordings are the main test (`replay.test.ts`).

import assert from "node:assert/strict";
import { test } from "node:test";
import type { AgentEvent } from "../src/event.ts";
import { Translator, type Line } from "../src/translate.ts";
import { assertValid } from "./protocol.ts";

const QUESTIONS = [
  {
    question: "Which files?",
    header: "Files",
    multiSelect: true,
    options: [
      { label: "a.py", description: "" },
      { label: "b.py", description: "" },
      { label: "c.py", description: "" },
    ],
  },
  {
    question: "Which greeting?",
    header: "Greeting",
    multiSelect: false,
    options: [
      { label: "Hello", description: "" },
      { label: "Hi", description: "" },
    ],
  },
  { question: "Anything else?", header: "More", multiSelect: false, options: [{ label: "No", description: "" }] },
];

function feed(translator: Translator, ...lines: Line[]): AgentEvent[] {
  return lines.flatMap((line) => translator.feed(line));
}

function answer(answers: Record<string, string>): unknown {
  const translator = new Translator();
  const events = feed(
    translator,
    {
      dir: "in",
      via: "callback",
      msg: {
        kind: "can_use_tool",
        toolName: "AskUserQuestion",
        input: { questions: QUESTIONS },
        options: { toolUseID: "toolu_1", requestId: "r1" },
      },
    },
    {
      dir: "out",
      via: "callback",
      msg: {
        kind: "permission_result",
        toolName: "AskUserQuestion",
        result: { behavior: "allow", updatedInput: { questions: QUESTIONS, answers } },
      },
    },
  );
  return (events.at(-1)?.body as Record<string, unknown>)["answer"];
}

test("labels become the ids of the options offered", () => {
  assert.deepEqual(answer({ "Which files?": "a.py, c.py", "Which greeting?": "Hi" }), [
    { question: "q0", options: ["o0", "o2"] },
    { question: "q1", options: ["o1"] },
  ]);
});

test("what matches no label is typed text", () => {
  assert.deepEqual(answer({ "Which files?": "b.py, d.py", "Which greeting?": "Howdy" }), [
    { question: "q0", options: ["o1"], text: "d.py" },
    { question: "q1", text: "Howdy" },
  ]);
});

test("nothing is sent before the session is named, and then commands keep their hints", () => {
  const translator = new Translator();
  const before = feed(
    translator,
    { dir: "out", via: "call", msg: { method: "query", options: {} } },
    {
      dir: "in",
      via: "call",
      msg: {
        method: "supportedCommands",
        response: [
          { name: "compact", description: "Compact", argumentHint: "<instructions>" },
          { name: "cost", description: "Cost" },
        ],
      },
    },
  );
  assert.deepEqual(before, []);
  const [session] = feed(translator, {
    dir: "in",
    via: "message",
    msg: {
      type: "system",
      subtype: "init",
      session_id: "s1",
      claude_code_version: "9.9.9",
      model: "m",
      permissionMode: "default",
      slash_commands: ["compact", "cost"],
    },
  });
  assert.equal(session?.type, "session");
  assert.equal(session?.session, "s1");
  const body = session?.body as Record<string, unknown>;
  assert.equal(body["harness_version"], "9.9.9");
  assert.deepEqual(body["commands"], [
    { name: "compact", description: "Compact", hint: "<instructions>" },
    { name: "cost", description: "Cost", hint: "" },
  ]);
});

// D-177. No recording holds `session_title_changed`; its shape is the one in
// `docs/reference/data/claude-sdk-message-structures.txt`. A change is an edit, a repeat none.
test("the session's title is Claude Code's, and one before the init waits for it", () => {
  const translator = new Translator();
  const title = (t: string): Line => ({
    dir: "in",
    via: "message",
    msg: { type: "system", subtype: "session_title_changed", session_id: "s1", title: t, uuid: "u" },
  });
  assert.deepEqual(feed(translator, title("Fix the build")), []);
  const events = feed(
    translator,
    {
      dir: "in",
      via: "message",
      msg: { type: "system", subtype: "init", session_id: "s1", claude_code_version: "9.9.9", slash_commands: [] },
    },
    title("Fix the build"),
    title("Fix the tests"),
  );
  const titles = events.filter((e) => e.type === "session").map((e) => (e.body as Record<string, unknown>)["title"]);
  assert.deepEqual(titles, ["Fix the build", "Fix the tests"]);
});

test("a new session takes no title from the one before", () => {
  const translator = new Translator();
  const init = (sid: string): Line => ({
    dir: "in",
    via: "message",
    msg: { type: "system", subtype: "init", session_id: sid, claude_code_version: "9.9.9", slash_commands: [] },
  });
  const events = feed(
    translator,
    init("s1"),
    {
      dir: "in",
      via: "message",
      msg: { type: "system", subtype: "session_title_changed", session_id: "s1", title: "Old work", uuid: "u" },
    },
    { dir: "out", via: "call", msg: { method: "query", options: {} } },
    init("s2"),
  );
  const titles = events
    .filter((e) => e.type === "session" && e.session === "s2")
    .map((e) => (e.body as Record<string, unknown>)["title"]);
  assert.deepEqual(titles, [undefined]);
});

function ask(translator: Translator, request: string, command: string, suggestions: unknown[] = []): void {
  feed(translator, {
    dir: "in",
    via: "callback",
    msg: {
      kind: "can_use_tool",
      toolName: "Bash",
      input: { command },
      options: { toolUseID: `tool-${request}`, requestId: request, suggestions },
    },
  });
}

function reply(translator: Translator, request: string, choice: string): AgentEvent | undefined {
  return feed(translator, {
    dir: "out",
    via: "callback",
    msg: { kind: "permission_result", toolName: "Bash", requestId: request, choice, result: { behavior: "allow" } },
  }).at(-1);
}

test("two approvals waiting for one tool are answered each by its own reply", () => {
  const translator = new Translator();
  ask(translator, "r1", "ls");
  ask(translator, "r2", "pwd");
  assert.equal(reply(translator, "r2", "c0")?.item, "approval:r2");
  assert.equal(reply(translator, "r1", "c0")?.item, "approval:r1");
});

const rule = (content: string | undefined, destination = "localSettings", behavior = "allow", tool = "Bash") => ({
  type: "addRules",
  rules: [{ toolName: tool, ...(content === undefined ? {} : { ruleContent: content }) }],
  behavior,
  destination,
});

function labels(translator: Translator, request: string, command: string, suggestions: unknown[]): [string, string][] {
  const events = feed(translator, {
    dir: "in",
    via: "callback",
    msg: { kind: "can_use_tool", toolName: "Bash", input: { command }, options: { toolUseID: `t-${request}`, requestId: request, suggestions } },
  });
  const choices = (events.at(-1)?.body as Record<string, unknown>)["choices"] as { id: string; label: string }[];
  return choices.map((c) => [c.id, c.label]);
}

test("a standing choice is recorded as that choice", () => {
  const translator = new Translator();
  ask(translator, "r1", "ls", [rule("ls")]);
  const answered = reply(translator, "r1", "c1");
  assert.deepEqual((answered?.body as Record<string, unknown>)["answer"], { choice: "c1" });
  assert.equal(answered?.text, "Answered: Always allow ls");
});

test("each standing choice names what it allows, so two suggestions read differently", () => {
  const long = "x".repeat(60);
  const shown = labels(new Translator(), "r1", "ls", [
    rule("python3 greet.py"),
    rule("python3 -c ' *", "session"),
    rule(undefined, "userSettings", "allow", "WebSearch"),
    rule("domain:example.com", "localSettings", "allow", "WebFetch"),
    { ...rule("a"), rules: [{ toolName: "Bash", ruleContent: "a" }, { toolName: "Bash", ruleContent: "b" }, { toolName: "Bash", ruleContent: "c" }] },
    rule(long),
    { type: "addDirectories", directories: ["/srv/data"], destination: "session" },
    { type: "setMode", mode: "acceptEdits", destination: "session" },
  ]);
  assert.deepEqual(
    shown.map(([, label]) => label),
    [
      "Allow once",
      "Always allow python3 greet.py",
      "Allow python3 -c ' * for this session",
      "Always allow WebSearch everywhere",
      "Always allow WebFetch(domain:example.com)",
      "Always allow a, b and 1 more",
      `Always allow ${"x".repeat(39)}\u2026`,
      "Allow access to /srv/data for this session",
      "Allow, and switch to acceptEdits mode",
      "Deny",
    ],
  );
  assert.equal(new Set(shown.map(([, label]) => label)).size, shown.length);
});

// #513. Half an emoji would reach the chat as `�`.
test("a label with an emoji where it is cut keeps the emoji whole", () => {
  const cut = (content: string) => labels(new Translator(), "r1", "ls", [rule(content)])[1]?.[1];
  assert.equal(cut(`${"x".repeat(38)}🙂 *`), `Always allow ${"x".repeat(38)}🙂…`);
  // As long as a label may be, in characters, so nothing of it is cut.
  assert.equal(cut("🙂".repeat(40)), `Always allow ${"🙂".repeat(40)}`);
});

test("identical suggestions collapse to one choice, and the ids still follow the suggestion list", () => {
  const shown = labels(new Translator(), "r1", "ls", [
    rule("ls"),
    rule("ls"),
    rule("ls", "projectSettings"),
    rule("rm *", "localSettings", "deny"),
    { type: "removeRules", rules: [{ toolName: "Bash" }], behavior: "allow", destination: "session" },
    { type: "someNewKind" },
    rule("pwd"),
    rule("cat \ud83d"),
    rule("cat \ud83e"),
  ]);
  // Suggestions 2 and 3 repeat suggestion 1; 4 to 6 are not offered. The last two hold different halves of
  // a character, which read alike once they are replaced (#513). Ids are the suggestion's place + 1, and
  // Deny is last, as the connector reads them.
  assert.deepEqual(shown, [
    ["c0", "Allow once"],
    ["c1", "Always allow ls"],
    ["c7", "Always allow pwd"],
    ["c8", "Always allow cat \ufffd"],
    ["c10", "Deny"],
  ]);
});

test("answering the second of two distinct suggestions records that choice", () => {
  const translator = new Translator();
  const shown = labels(translator, "r1", "ls", [rule("ls"), rule("pwd")]);
  assert.deepEqual(shown.map(([id]) => id), ["c0", "c1", "c2", "c3"]);
  const answered = reply(translator, "r1", "c2");
  assert.deepEqual((answered?.body as Record<string, unknown>)["answer"], { choice: "c2" });
  assert.equal(answered?.text, "Answered: Always allow pwd");
});

test("a resumed session's first turn has its own id", () => {
  const first = (uuid: string) =>
    feed(new Translator(), {
      dir: "in",
      via: "message",
      msg: { type: "system", subtype: "init", session_id: "s1", uuid, claude_code_version: "9.9.9" },
    }).find((event) => event.type === "turn")?.item;
  assert.notEqual(first("u-before"), first("u-after"));
});

const todoInit = (uuid = "u1"): Line => ({
  dir: "in",
  via: "message",
  msg: { type: "system", subtype: "init", session_id: "s1", uuid, claude_code_version: "9.9.9", slash_commands: [] },
});

const todoCall = (id: string, input: unknown, parent: string | null = null): Line => ({
  dir: "in",
  via: "message",
  msg: {
    type: "assistant",
    session_id: "s1",
    uuid: `msg-${id}`,
    parent_tool_use_id: parent,
    message: { role: "assistant", content: [{ type: "tool_use", id, name: "TodoWrite", input }] },
  },
});

const todoResult = (id: string): Line => ({
  dir: "in",
  via: "message",
  msg: {
    type: "user",
    session_id: "s1",
    uuid: `res-${id}`,
    message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: "Todos updated" }] },
  },
});

const turnSuccess = (uuid = "r1"): Line => ({
  dir: "in",
  via: "message",
  msg: { type: "result", subtype: "success", session_id: "s1", uuid, is_error: false, duration_ms: 10 },
});

test("TodoWrite updates one plan item for the turn, preserves native payload, and emits no tool items", () => {
  const translator = new Translator();
  const first = todoCall("toolu_1", {
    todos: [
      { content: "Read greet.py", status: "in_progress", activeForm: "Reading greet.py" },
      { content: "Read test_greet.py", status: "pending", activeForm: "Reading test_greet.py" },
    ],
  });
  const second = todoCall("toolu_2", {
    todos: [
      { content: "Read greet.py", status: "completed", activeForm: "Reading greet.py" },
      { content: "Read test_greet.py", status: "completed", activeForm: "Reading test_greet.py" },
    ],
  });
  const events = feed(translator, todoInit("u1"), first, todoResult("toolu_1"), second, todoResult("toolu_2"), turnSuccess());
  assert.deepEqual(events.filter((e) => e.type === "tool"), []);
  const plans = events.filter((e) => e.type === "plan");
  assert.equal(plans.length, 2);
  assert.equal(plans[0]?.item, "todo:s1:u1");
  assert.equal(plans[1]?.item, "todo:s1:u1");
  assert.equal(plans[0]?.state, "running");
  assert.equal(plans[0]?.title, "Plan");
  assert.equal(plans[0]?.text, "[ ] Read greet.py\n[ ] Read test_greet.py");
  assert.deepEqual(plans[0]?.body, {
    entries: [
      { text: "Read greet.py", state: "running" },
      { text: "Read test_greet.py", state: "pending" },
    ],
  });
  assert.equal(plans[0]?.native?.kind, "assistant [tool_use: TodoWrite]");
  assert.equal(plans[0]?.native?.payload, first.msg);
  assert.equal(plans[1]?.state, "done");
  assert.equal(plans[1]?.text, "[x] Read greet.py\n[x] Read test_greet.py");
  assert.deepEqual(plans[1]?.body, {
    entries: [
      { text: "Read greet.py", state: "done" },
      { text: "Read test_greet.py", state: "done" },
    ],
  });
  assert.equal(plans[1]?.native?.payload, second.msg);
  for (const plan of plans) {
    const { harness: _h, seq: _s, ...rest } = plan;
    assertValid("EventParams", JSON.parse(JSON.stringify({ ...rest, chat: "c-1" })), `TodoWrite ${plan.item}`);
  }
});

test("an incomplete TodoWrite plan cancels when the turn ends, and a new turn gets its own id", () => {
  const translator = new Translator();
  const events = feed(
    translator,
    todoInit("u1"),
    todoCall("toolu_1", { todos: [{ content: "Step 1", status: "in_progress", activeForm: "Doing step 1" }] }),
    todoResult("toolu_1"),
    turnSuccess("r1"),
    todoInit("u2"),
    todoCall("toolu_2", { todos: [{ content: "Step 2", status: "pending", activeForm: "Doing step 2" }] }),
  );
  const plans = events.filter((e) => e.type === "plan");
  assert.deepEqual(
    plans.map((p) => [p.item, p.state]),
    [
      ["todo:s1:u1", "running"],
      ["todo:s1:u1", "cancelled"],
      ["todo:s1:u2", "running"],
    ],
  );
});

test("ExitPlanMode and TodoWrite in the same turn have distinct plan item ids", () => {
  const translator = new Translator();
  const events = feed(
    translator,
    todoInit("u1"),
    {
      dir: "in",
      via: "callback",
      msg: {
        kind: "can_use_tool",
        toolName: "ExitPlanMode",
        input: { plan: "1. Edit greet.py" },
        options: { toolUseID: "toolu_plan", requestId: "r1" },
      },
    },
    todoCall("toolu_todo", { todos: [{ content: "Edit greet.py", status: "in_progress", activeForm: "Editing greet.py" }] }),
  );
  const plans = events.filter((e) => e.type === "plan");
  assert.deepEqual(
    plans.map((p) => p.item),
    ["plan:toolu_plan", "todo:s1:u1"],
  );
});

test("a subagent's TodoWrite does not overwrite the parent turn's to-do plan", () => {
  const translator = new Translator();
  const events = feed(
    translator,
    todoInit("u1"),
    todoCall("toolu_1", { todos: [{ content: "Main step", status: "in_progress", activeForm: "Working" }] }),
    todoCall("toolu_2", { todos: [{ content: "Sub step", status: "pending", activeForm: "Working" }] }, "toolu_sub"),
  );
  const plans = events.filter((e) => e.type === "plan");
  assert.deepEqual(
    plans.map((p) => p.item),
    ["todo:s1:u1", "todo:s1:u1:toolu_sub"],
  );
});

test("an empty TodoWrite list emits a running plan with no entries", () => {
  const translator = new Translator();
  const events = feed(translator, todoInit("u1"), todoCall("toolu_1", { todos: [] }), todoResult("toolu_1"));
  assert.deepEqual(events.filter((e) => e.type === "tool"), []);
  const plans = events.filter((e) => e.type === "plan");
  assert.equal(plans.length, 1);
  assert.equal(plans[0]?.state, "running");
  assert.equal(plans[0]?.text, "");
  assert.deepEqual(plans[0]?.body, {});
  const { harness: _h, seq: _s, ...rest } = plans[0]!;
  assertValid("EventParams", JSON.parse(JSON.stringify({ ...rest, chat: "c-1" })), "empty TodoWrite");
});

test("unreadable TodoWrite inputs fall back to ordinary tool items", () => {
  const badInputs: unknown[] = [
    {},
    { todos: "not a list" },
    { todos: ["not an object"] },
    { todos: [{ status: "pending" }] },
    { todos: [{ content: 42, status: "pending" }] },
    { todos: [{ content: "Step", status: "blocked" }] },
    { todos: [{ content: "Step", status: [] }] },
    { todos: [{ content: "Step", status: {} }] },
  ];
  for (const [i, input] of badInputs.entries()) {
    const translator = new Translator();
    const id = `toolu_bad_${i}`;
    const events = feed(translator, todoInit("u1"), todoCall(id, input), todoResult(id));
    assert.deepEqual(events.filter((e) => e.type === "plan"), [], `bad input #${i} should not emit a plan`);
    const tools = events.filter((e) => e.type === "tool");
    assert.deepEqual(
      tools.map((t) => [t.item, t.state, t.body["kind"], t.body["name"]]),
      [
        [id, "running", "other", "TodoWrite"],
        [id, "done", "other", "TodoWrite"],
      ],
    );
  }
});

test("a new TodoWrite list after one finished in the same turn gets a fresh item id", () => {
  const translator = new Translator();
  const events = feed(
    translator,
    todoInit("u1"),
    todoCall("toolu_1", { todos: [{ content: "First", status: "completed", activeForm: "Done" }] }),
    todoCall("toolu_2", { todos: [{ content: "Second", status: "in_progress", activeForm: "Working" }] }),
  );
  const plans = events.filter((e) => e.type === "plan");
  assert.deepEqual(
    plans.map((p) => [p.item, p.state]),
    [
      ["todo:s1:u1", "done"],
      ["todo:s1:u1:1", "running"],
    ],
  );
});

test("closeSession clears context so a fresh session does not inherit stale usage", () => {
  const translator = new Translator();
  feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u1", model: "m-small", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "assistant", session_id: "s1", uuid: "u2", parent_tool_use_id: null, message: { content: [{ type: "text", text: "hi" }], usage: { input_tokens: 20_000, output_tokens: 100 } } } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u3", duration_ms: 1, usage: {}, modelUsage: { "m-small": { contextWindow: 200_000 } } } },
  );
  translator.closeSession();
  const fresh = feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s2", uuid: "u4", model: "m-small", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
  );
  const sessions = fresh.filter((e) => e.type === "session");
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0]?.body["context"], undefined);
});

test("changed('model', ...) clears stale contextWindow until the new model reports its own", () => {
  const translator = new Translator();
  feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u1", model: "m-200k", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "assistant", session_id: "s1", uuid: "u2", parent_tool_use_id: null, message: { content: [{ type: "text", text: "hi" }], usage: { input_tokens: 10_000, output_tokens: 0 } } } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u3", duration_ms: 1, usage: {}, modelUsage: { "m-200k": { contextWindow: 200_000 } } } },
  );
  const switched = translator.changed("model", "m-1m");
  assert.equal(switched[0]?.body["context"], undefined);

  // Next turn's init + assistant with the new model must NOT pair with the old 200k window.
  const midTurn = feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u4", model: "m-1m", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "assistant", session_id: "s1", uuid: "u5", parent_tool_use_id: null, message: { content: [{ type: "text", text: "ok" }], usage: { input_tokens: 15_000, output_tokens: 0 } } } },
  );
  assert.deepEqual(midTurn.filter((e) => e.type === "session"), []);

  // Result announces context with the new 1M window BEFORE closing the turn.
  const done = feed(
    translator,
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u6", duration_ms: 1, usage: {}, modelUsage: { "m-200k": { contextWindow: 200_000 }, "m-1m": { contextWindow: 1_000_000 } } } },
  );
  assert.deepEqual(done.map((e) => e.type), ["session", "turn"]);
  assert.deepEqual(done[0]?.body["context"], { used: 15_000, size: 1_000_000 });
});

test("synthetic assistant messages do not overwrite real context usage", () => {
  const translator = new Translator();
  feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u1", model: "m-1m", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "assistant", session_id: "s1", uuid: "u2", parent_tool_use_id: null, message: { model: "m-1m", content: [{ type: "text", text: "hi" }], usage: { input_tokens: 31_402, output_tokens: 0 } } } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u3", duration_ms: 1, usage: {}, modelUsage: { "m-1m": { contextWindow: 1_000_000 } } } },
  );
  // A synthetic reply (e.g. `/context`) carries zero usage and must not zero out context.
  const synth = feed(
    translator,
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u4", model: "m-1m", permissionMode: "default", claude_code_version: "2.1.0", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "assistant", session_id: "s1", uuid: "u5", parent_tool_use_id: null, message: { model: "<synthetic>", content: [{ type: "text", text: "Context usage: 3%" }], usage: { input_tokens: 0, output_tokens: 0 } } } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u6", duration_ms: 1, usage: {} } },
  );
  assert.deepEqual(synth.filter((e) => e.type === "session"), []);
});

test("command output with no turn running and no prompt sent, as for setModel(), opens no turn", () => {
  const translator = new Translator();
  const stdout = (uuid: string): Line => ({
    dir: "in",
    via: "message",
    msg: { type: "user", message: { role: "user", content: `<local-command-stdout>Set model to \`b\`</local-command-stdout>` }, session_id: "s1", uuid },
  });
  feed(
    translator,
    { dir: "out", via: "prompt", msg: { type: "user" } },
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u1", model: "a", slash_commands: [] } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u2", usage: {} } },
  );
  const alone = feed(translator, { dir: "out", via: "call", msg: { method: "setModel", model: "b" } }, stdout("u3"));
  assert.deepEqual(
    alone.map((e) => [e.type, e.item, e.turn]),
    [["notice", "command-output:u3", undefined]],
  );
  // Sent after a prompt, as when the prompt follows the switch at once, it opens the person's turn.
  const prompted = feed(translator, { dir: "out", via: "prompt", msg: { type: "user" } }, stdout("u4"));
  assert.deepEqual(
    prompted.map((e) => [e.type, e.state, e.body["started_by"] ?? null]),
    [
      ["turn", "running", "user"],
      ["notice", "done", null],
    ],
  );
  for (const { harness: _h, seq: _s, ...rest } of [...alone, ...prompted]) {
    assertValid("EventParams", JSON.parse(JSON.stringify({ ...rest, chat: "c-1" })), `command output ${rest.item}`);
  }
});

test("a message that joined the turn leaves no prompt for the command output after it", () => {
  const translator = new Translator();
  feed(
    translator,
    { dir: "out", via: "prompt", msg: { type: "user" } },
    { dir: "in", via: "message", msg: { type: "system", subtype: "init", session_id: "s1", uuid: "u1", model: "a", slash_commands: [] } },
    // Sent during the turn with `next` priority, it joins that turn (D-212).
    { dir: "out", via: "prompt", msg: { type: "user", priority: "next" } },
    { dir: "in", via: "message", msg: { type: "result", subtype: "success", is_error: false, session_id: "s1", uuid: "u2", usage: {} } },
  );
  const after = feed(translator, {
    dir: "in",
    via: "message",
    msg: { type: "user", message: { role: "user", content: "<local-command-stdout>Set model to `b`</local-command-stdout>" }, session_id: "s1", uuid: "u3" },
  });
  assert.deepEqual(
    after.map((e) => [e.type, e.turn]),
    [["notice", undefined]],
  );
});

// D-201. The labels are Claude Code's own names, and only for the options whose name differs.
test("a model's display name labels its option, and the value stays the one to send", () => {
  const translator = new Translator();
  const init = (model: string): Line => ({
    dir: "in",
    via: "message",
    msg: { type: "system", subtype: "init", session_id: "s1", claude_code_version: "9.9.9", model, slash_commands: [] },
  });
  const response = [
    { value: "opus", resolvedModel: "claude-opus-5-5", displayName: "Opus 5.5" },
    { value: "plain", displayName: "plain" },
    { value: "empty", displayName: "" },
    { value: "unnamed" },
  ];
  const events = feed(
    translator,
    init("opus"),
    { dir: "in", via: "call", msg: { method: "supportedModels", response } },
    init("claude-opus-5-5"),
  );
  const sessions = events.filter((e) => e.type === "session");
  const { harness: _h, seq: _s, ...rest } = sessions[1] ?? assert.fail("no edit with the models");
  assertValid("EventParams", JSON.parse(JSON.stringify({ ...rest, chat: "c-1" })), "a session with labels");
  const model = (e: AgentEvent | undefined) => (e?.body["settings"] as Record<string, unknown>[])[0];
  assert.equal("option_labels" in (model(sessions[0]) ?? {}), false);
  assert.deepEqual(model(sessions[1]), {
    id: "model",
    label: "Model",
    value: "opus",
    options: ["opus", "plain", "empty", "unnamed"],
    option_labels: { opus: "Opus 5.5" },
  });
  assert.equal(sessions[1]?.text, "Model: Opus 5.5");
  // Claude Code reports the resolved id, which is not among the options, so nothing names it.
  assert.equal(sessions[2]?.text, "Model: claude-opus-5-5");
  // A later list replaces the labels of the first.
  const later = feed(
    translator,
    init("opus"),
    { dir: "in", via: "call", msg: { method: "supportedModels", response: [{ value: "opus" }] } },
  ).filter((e) => e.type === "session");
  assert.equal(later.at(-1)?.text, "Model: opus");
  assert.equal("option_labels" in (model(later.at(-1)) ?? {}), false);
});
