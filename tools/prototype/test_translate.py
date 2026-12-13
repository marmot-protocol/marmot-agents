#!/usr/bin/env python3
"""Tests for what no recording holds.

    python3 -m unittest discover -s tools/prototype -p 'test_*.py'

The recordings are the test of the prototype, and `translate.py --check` runs them all. This file
covers cases that were never recorded: a Codex question marked secret, a question asked in a message
that outlives its turn, a translator that follows one thread, Claude Code's answer to a question with
several choices or with typed text, what Claude Code's client learns before the session has an id and
the session's title, an
ACP message streamed with no id, for Pi, a prompt sent as a turn ends and a new session an extension
cancels, and for Hermes, a direct chat's approval while another chat's turn runs.
The messages below are written by hand, in the shapes the recordings have: for Codex, the shape
`item/tool/requestUserInput` has in `fixtures/recordings/codex/plan_mode.jsonl`; for Claude Code, the
shapes in `fixtures/recordings/claude/question.jsonl` and `early_info.jsonl`; for Pi, the shapes in
`fixtures/recordings/pi/two_turns.jsonl` and `new_session.jsonl`.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import translate  # noqa: E402

PASSWORD = "hunter2"


def question(secret: bool) -> dict:
    return {
        "dir": "in",
        "msg": {
            "id": 7,
            "method": "item/tool/requestUserInput",
            "params": {
                "threadId": "th1",
                "turnId": "t1",
                "itemId": "call1",
                "questions": [
                    {"id": "name", "header": "Name", "question": "Who are you?", "isOther": True, "isSecret": False, "options": []},
                    {"id": "password", "header": "Password", "question": "Password?", "isOther": True, "isSecret": secret, "options": []},
                ],
            },
        },
    }


ANSWER = {"dir": "out", "msg": {"id": 7, "result": {"answers": {"name": {"answers": ["Alice"]}, "password": {"answers": [PASSWORD]}}}}}
TURN_ENDS = {"dir": "in", "msg": {"method": "turn/completed", "params": {"threadId": "th1", "turn": {"id": "t1", "status": "interrupted", "items": [], "error": None}}}}


def events(*records: dict) -> list[dict]:
    codex = translate.Codex()
    for record in records:
        codex.feed(record)
    return [e for e in codex.events if e["type"] == "question"]


class SecretQuestion(unittest.TestCase):
    def test_a_waiting_secret_question_keeps_the_request_as_its_native_message(self):
        (asked,) = events(question(secret=True))
        self.assertEqual(asked["state"], "waiting")
        self.assertEqual(asked["native"]["payload"]["itemId"], "call1")
        self.assertEqual([q["secret"] for q in asked["body"]["questions"]], [False, True])

    def test_an_answered_secret_question_does_not_repeat_the_answer(self):
        _, answered = events(question(secret=True), ANSWER)
        self.assertEqual(answered["state"], "done")
        self.assertIsNone(answered["native"])
        self.assertEqual(answered["body"]["answer"], [{"question": "name", "options": [], "text": "Alice"}, {"question": "password"}])
        self.assertNotIn(PASSWORD, json.dumps(answered))

    def test_a_cancelled_secret_question_carries_no_native_message(self):
        _, cancelled = events(question(secret=True), TURN_ENDS)
        self.assertEqual(cancelled["state"], "cancelled")
        self.assertIsNone(cancelled["native"])

    def test_a_question_with_nothing_secret_is_unchanged(self):
        _, answered = events(question(secret=False), ANSWER)
        self.assertEqual(answered["body"]["answer"][1], {"question": "password", "options": [], "text": PASSWORD})
        self.assertEqual(answered["native"]["payload"]["answers"]["password"], {"answers": [PASSWORD]})


ASKS_IN_A_MESSAGE = {"dir": "in", "msg": {"method": "item/completed", "params": {"threadId": "th1", "turnId": "t1", "item": {
    "type": "agentMessage", "id": "msg1", "text": "Hello or Hi?", "phase": "final_answer",
    "questions": [{"title": "Which greeting?", "options": ["Hello", "Hi"]}]}}}}
TURN_STARTED = {"dir": "in", "msg": {"method": "turn/started", "params": {"threadId": "th1", "turn": {"id": "t1", "status": "inProgress"}}}}
TURN_DONE = {"dir": "in", "msg": {"method": "turn/completed", "params": {"threadId": "th1", "turn": {"id": "t1", "status": "completed"}}}}


PICK = {"dir": "out", "msg": {"id": 100, "method": "thread/start", "params": {}}}  # the client asks for a session


def thread(tid: str) -> dict:
    """Codex's reply to PICK, which picks the session."""
    return {"dir": "in", "msg": {"id": 100, "result": {"thread": {"id": tid, "cliVersion": "0.169.0"}}}}


class QuestionInAMessage(unittest.TestCase):
    """A question answered by the person's next message waits past the end of its turn."""

    def states(self, *records):
        return [(e["state"], e["session"], e["turn"]) for e in events(*records)]

    def test_the_next_message_answers_it_once_codex_takes_it(self):
        nxt = lambda rid: {"dir": "out", "msg": {"id": rid, "method": "turn/start", "params": {"threadId": "th1", "input": []}}}  # noqa: E731
        refused = {"dir": "in", "msg": {"id": 3, "error": {"code": -32600, "message": "busy"}}}
        taken = {"dir": "in", "msg": {"id": 4, "result": {"turn": {"id": "t2"}}}}
        asked = (PICK, thread("th1"), TURN_STARTED, ASKS_IN_A_MESSAGE, TURN_DONE)
        self.assertEqual(self.states(*asked, nxt(3), refused, nxt(4)), [("waiting", "th1", "t1")])
        self.assertEqual(self.states(*asked, nxt(3), refused, nxt(4), taken),
                         [("waiting", "th1", "t1"), ("done", "th1", "t1")])

    def test_a_new_session_leaves_it_unanswered_where_it_was_asked(self):
        self.assertEqual(self.states(PICK, thread("th1"), TURN_STARTED, ASKS_IN_A_MESSAGE, TURN_DONE, PICK, thread("th2")),
                         [("waiting", "th1", "t1"), ("cancelled", "th1", "t1")])


class QuestionOutlivingItsTurn(unittest.TestCase):
    def test_closed_in_its_own_turn_when_the_harness_stops(self):
        codex = translate.Codex()
        for record in (PICK, thread("th1"), TURN_STARTED, ASKS_IN_A_MESSAGE, TURN_DONE):
            codex.feed(record)
        codex.harness_stopped()
        last = [e for e in codex.events if e["type"] == "question"][-1]
        self.assertEqual((last["state"], last["session"], last["turn"]), ("cancelled", "th1", "t1"))


class OneThread(unittest.TestCase):
    """A translator follows the chat's session. The Rust driver has the same cases in `tests/cases.rs`."""

    def test_a_message_for_another_thread_makes_no_event_and_is_counted(self):
        def warn(tid):
            return {"dir": "in", "msg": {"method": "warning", "params": {"threadId": tid, "message": "careful"}}}

        codex = translate.Codex()
        for record in (PICK, thread("th1"), warn("th1"), PICK, thread("th2"), warn("th2"), warn("th1")):
            codex.feed(record)
        self.assertEqual([(e["session"], e["seq"]) for e in codex.events],
                         [("th1", 1), ("th1", 2), ("th1", 3), ("th2", 1), ("th2", 2)])
        self.assertEqual(codex.other_threads, 1)

    def test_a_session_the_chat_goes_back_to_runs_again(self):
        codex = translate.Codex()
        for record in (PICK, thread("th1"), PICK, thread("th2"), PICK, thread("th1")):
            codex.feed(record)
        self.assertEqual([e["state"] for e in codex.events if e["item"] == "session:th1"], ["running", "done", "running"])


    def test_a_refused_request_stays_where_it_was_sent(self):
        update = {"dir": "out", "msg": {"id": 7, "method": "turn/settings/update",
                                        "params": {"threadId": "th1", "turnId": "t1", "model": "m2"}}}
        refused = {"dir": "in", "msg": {"id": 7, "error": {"code": -32600, "message": "no such turn"}}}
        for later in ([TURN_DONE], [TURN_DONE, PICK, thread("th2")]):
            codex = translate.Codex()
            for record in (PICK, thread("th1"), TURN_STARTED, update, *later, refused):
                codex.feed(record)
            last = codex.events[-1]
            self.assertEqual((last["type"], last["session"], last["turn"]), ("error", "th1", "t1"))

    def test_an_mcp_approval_names_the_tool_it_is_for(self):
        def tool(iid, name):
            return {"dir": "in", "msg": {"method": "item/started", "params": {"threadId": "th1", "turnId": "t1", "item": {
                "type": "mcpToolCall", "id": iid, "server": "demo", "tool": name, "status": "inProgress"}}}}

        def approval(rid, **meta):
            return {"dir": "in", "msg": {"id": rid, "method": "mcpServer/elicitation/request", "params": {
                "threadId": "th1", "turnId": "t1", "serverName": "demo", "message": "Allow?",
                "_meta": {"codex_approval_kind": "mcp_tool_call", **meta}}}}

        codex = translate.Codex()
        # Without the tool's name there are two it could be, and it names neither.
        for record in (TURN_STARTED, tool("a", "define_word"), tool("b", "spell_word"),
                       approval(0, tool_name="spell_word"), approval(1)):
            codex.feed(record)
        self.assertEqual([e["body"]["subject"] for e in codex.events if e["type"] == "approval"], ["b", None])

    def test_a_turn_the_old_session_was_asked_for_is_not_the_new_sessions(self):
        compact = {"dir": "out", "msg": {"id": 8, "method": "thread/compact/start", "params": {"threadId": "th1"}}}
        turn2 = {"dir": "in", "msg": {"method": "turn/started", "params": {"threadId": "th2", "turn": {"id": "t2"}}}}
        codex = translate.Codex()
        for record in (PICK, thread("th1"), compact, PICK, thread("th2"), turn2):
            codex.feed(record)
        self.assertEqual(codex.events[-1]["body"]["started_by"], "agent")

    def test_token_usage_for_another_thread_is_not_counted_in_this_turn(self):
        def usage(tid, out):
            return {"dir": "in", "msg": {"method": "thread/tokenUsage/updated", "params": {
                "threadId": tid, "turnId": "t1",
                "tokenUsage": {"total": {"inputTokens": 0, "outputTokens": out}, "last": {"inputTokens": 0, "outputTokens": out}}}}}

        codex = translate.Codex()
        for record in (PICK, thread("th1"), TURN_STARTED, usage("th9", 5000), usage("th1", 40), TURN_DONE):
            codex.feed(record)
        self.assertEqual(codex.events[-1]["body"]["usage"]["output_tokens"], 40)
        self.assertEqual(codex.other_threads, 1)



class ApprovalChoices(unittest.TestCase):
    """A choice says what it does only when the driver knows the decision. The Rust driver has the same
    case in `tests/send.rs`."""

    def test_a_choice_does_what_its_decision_does(self):
        rule = lambda action: {"applyNetworkPolicyAmendment": {"network_policy_amendment": {"action": action, "host": "example.org"}}}  # noqa: E731
        codex = translate.Codex()
        codex.feed({"dir": "in", "msg": {"id": 0, "method": "item/commandExecution/requestApproval", "params": {
            "threadId": "th1", "turnId": "t1", "command": "curl example.org",
            "availableDecisions": ["accept", rule("allow"), rule("deny"), {"somethingNew": {}}, "cancel"]}}})
        choices = [(c["id"], c["label"], c["effect"]) for c in codex.events[-1]["body"]["choices"]]
        self.assertEqual(choices, [("c0", "Allow once", "allow"), ("c1", "Always allow example.org", "allow"),
                                   ("c2", "Always deny example.org", "deny"), ("c4", "Deny and stop", "deny"),
                                   ("c5", "Deny", "deny")])

    def test_an_mcp_approval_offers_the_scopes_codex_names(self):
        """The Rust driver has the same case, with its replies, in `tests/send.rs`."""
        request = {"dir": "in", "msg": {"id": 4, "method": "mcpServer/elicitation/request", "params": {
            "threadId": "th1", "turnId": "t1", "serverName": "demo", "message": "Allow?",
            "_meta": {"codex_approval_kind": "mcp_tool_call", "persist": ["always", "forever"]}}}}
        reply = {"dir": "out", "msg": {"id": 4, "result": {"action": "accept", "content": {}, "_meta": {"persist": "always"}}}}
        codex = translate.Codex()
        codex.feed(request)
        choices = [(c["id"], c["label"]) for c in codex.events[-1]["body"]["choices"]]
        self.assertEqual(choices, [("c0", "Allow once"), ("c1", "Always allow"), ("c2", "Deny")])
        codex.feed(reply)
        self.assertEqual((codex.events[-1]["state"], codex.events[-1]["body"]["answer"]), ("done", {"choice": "c1"}))

    def test_an_approval_codex_resolved_closes_before_the_turn_ends(self):
        request = {"dir": "in", "msg": {"id": 0, "method": "item/commandExecution/requestApproval", "params": {
            "threadId": "th1", "turnId": "t1", "command": "ls"}}}
        resolved = {"dir": "in", "msg": {"method": "serverRequest/resolved", "params": {"threadId": "th1", "requestId": 0}}}
        codex = translate.Codex()
        for record in (TURN_STARTED, request, resolved, TURN_DONE):
            codex.feed(record)
        approvals = [(e["state"], e["native"]["kind"]) for e in codex.events if e["type"] == "approval"]
        self.assertEqual(approvals, [("waiting", "item/commandExecution/requestApproval (request)"),
                                     ("cancelled", "serverRequest/resolved")])


class ClaudeQuestionAnswer(unittest.TestCase):
    """Claude Code answers a question with each question's text and the labels chosen. The item records
    ids instead (D-059). Only a single choice is recorded, in `fixtures/recordings/claude/question.jsonl`."""

    QUESTIONS = [
        {"question": "Which files?", "header": "Files", "multiSelect": True,
         "options": [{"label": "a.py", "description": ""}, {"label": "b.py", "description": ""}, {"label": "c.py", "description": ""}]},
        {"question": "Which greeting?", "header": "Greeting", "multiSelect": False,
         "options": [{"label": "Hello", "description": ""}, {"label": "Hi", "description": ""}]},
        {"question": "Anything else?", "header": "More", "multiSelect": False, "options": [{"label": "No", "description": ""}]},
    ]

    def answer(self, answers: dict) -> list:
        claude = translate.Claude()
        claude.feed({"dir": "in", "via": "callback", "msg": {
            "kind": "can_use_tool", "toolName": "AskUserQuestion", "input": {"questions": self.QUESTIONS},
            "options": {"toolUseID": "toolu_1", "requestId": "r1"}}})
        claude.feed({"dir": "out", "via": "callback", "msg": {
            "kind": "permission_result", "toolName": "AskUserQuestion",
            "result": {"behavior": "allow", "updatedInput": {"questions": self.QUESTIONS, "answers": answers}}}})
        return translate.crate_shape(claude.events[-1])["body"]["answer"]

    def test_labels_become_the_ids_of_the_options_offered(self):
        self.assertEqual(self.answer({"Which files?": "a.py, c.py", "Which greeting?": "Hi"}),
                         [{"question": "q0", "options": ["o0", "o2"]}, {"question": "q1", "options": ["o1"]}])

    def test_what_matches_no_label_is_typed_text(self):
        self.assertEqual(self.answer({"Which files?": "b.py, d.py", "Which greeting?": "Howdy"}),
                         [{"question": "q0", "options": ["o1"], "text": "d.py"}, {"question": "q1", "text": "Howdy"}])


class ClaudeSessionItem(unittest.TestCase):
    """A session item carries the session's id (D-030). Claude Code gives it only when the first turn
    starts, so what the client asks for before then waits for it."""

    def test_nothing_is_sent_before_the_session_is_named(self):
        claude = translate.Claude()
        claude.feed({"dir": "out", "via": "call", "msg": {"method": "query", "options": {}}})
        claude.feed({"dir": "in", "via": "call", "msg": {"method": "supportedCommands", "response": [
            {"name": "compact", "description": "Compact", "argumentHint": "<instructions>"}, {"name": "cost", "description": "Cost"}]}})
        self.assertEqual(claude.events, [])
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "claude_code_version": "9.9.9",
            "model": "m", "permissionMode": "default", "slash_commands": ["compact", "cost"]}})
        session = translate.crate_shape(claude.events[0])
        self.assertEqual((session["type"], session["session"]), ("session", "s1"))
        self.assertEqual(session["body"]["harness_version"], "9.9.9")
        self.assertEqual(session["body"]["commands"], [{"name": "compact", "description": "Compact", "hint": "<instructions>"},
                                                       {"name": "cost", "description": "Cost", "hint": ""}])

    def test_a_command_known_by_name_only_has_an_empty_hint(self):
        claude = translate.Claude()
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "claude_code_version": "9.9.9", "slash_commands": ["cost"]}})
        self.assertEqual(translate.crate_shape(claude.events[0])["body"]["commands"], [{"name": "cost", "hint": ""}])

    def test_the_sessions_title_is_claude_codes_and_one_before_the_init_waits_for_it(self):
        """D-177. No recording holds `session_title_changed`; its shape is the one in
        `docs/reference/data/claude-sdk-message-structures.txt`. A change is an edit, a repeat none."""
        claude = translate.Claude()
        title = lambda t: {"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "session_title_changed", "session_id": "s1", "title": t, "uuid": "u"}}
        claude.feed(title("Fix the build"))
        self.assertEqual(claude.events, [])
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "claude_code_version": "9.9.9", "slash_commands": []}})
        claude.feed(title("Fix the build"))
        claude.feed(title("Fix the tests"))
        titles = [e["body"].get("title") for e in claude.events if e["type"] == "session"]
        self.assertEqual(titles, ["Fix the build", "Fix the tests"])

    def test_a_new_session_takes_no_title_from_the_one_before(self):
        claude = translate.Claude()
        init = lambda sid: {"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": sid, "claude_code_version": "9.9.9", "slash_commands": []}}
        claude.feed(init("s1"))
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "session_title_changed", "session_id": "s1", "title": "Old work", "uuid": "u"}})
        claude.feed({"dir": "out", "via": "call", "msg": {"method": "query", "options": {}}})
        claude.feed(init("s2"))
        self.assertEqual([e["body"].get("title") for e in claude.events if e["type"] == "session" and e["session"] == "s2"],
                         [None])


class ClaudeApprovals(unittest.TestCase):
    """A reply settles the approval it answers, by the callback's request id when the driver recorded
    it, and records the choice the person made."""

    @staticmethod
    def ask(claude, request, command, suggestions=()):
        claude.feed({"dir": "in", "via": "callback", "msg": {
            "kind": "can_use_tool", "toolName": "Bash", "input": {"command": command},
            "options": {"toolUseID": f"tool-{request}", "requestId": request, "suggestions": list(suggestions)}}})

    @staticmethod
    def reply(claude, request, choice, behavior="allow"):
        claude.feed({"dir": "out", "via": "callback", "msg": {
            "kind": "permission_result", "toolName": "Bash", "requestId": request, "choice": choice,
            "result": {"behavior": behavior}}})
        return translate.crate_shape(claude.events[-1])

    def test_two_waiting_for_one_tool_are_answered_each_by_its_own_reply(self):
        claude = translate.Claude()
        self.ask(claude, "r1", "ls")
        self.ask(claude, "r2", "pwd")
        self.assertEqual(self.reply(claude, "r2", "c0")["item"], "approval:r2")
        self.assertEqual(self.reply(claude, "r1", "c0")["item"], "approval:r1")

    def test_a_request_named_empty_takes_the_name_the_driver_gave_it(self):
        claude = translate.Claude()
        claude.feed({"dir": "in", "via": "callback", "msg": {
            "kind": "can_use_tool", "toolName": "Bash", "input": {"command": "ls"}, "requestId": "d1",
            "options": {"toolUseID": "tool-1", "requestId": ""}}})
        self.assertEqual(translate.crate_shape(claude.events[-1])["item"], "approval:d1")
        self.assertEqual(self.reply(claude, "d1", "c0")["item"], "approval:d1")

    def test_a_standing_choice_is_recorded_as_that_choice(self):
        claude = translate.Claude()
        self.ask(claude, "r1", "ls", suggestions=[self.rule("ls")])
        answered = self.reply(claude, "r1", "c1")
        self.assertEqual(answered["body"]["answer"], {"choice": "c1"})
        self.assertEqual(answered["text"], "Answered: Always allow ls")

    @staticmethod
    def rule(content, destination="localSettings", behavior="allow", tool="Bash"):
        return {"type": "addRules", "rules": [{"toolName": tool, **({"ruleContent": content} if content else {})}],
                "behavior": behavior, "destination": destination}

    def test_each_standing_choice_names_what_it_allows_and_repeats_are_dropped(self):
        claude = translate.Claude()
        self.ask(claude, "r1", "ls", suggestions=[
            self.rule("python3 greet.py"), self.rule("python3 greet.py"), self.rule("rm *", behavior="deny"),
            self.rule("python3 -c ' *", "session"), self.rule(None, "userSettings", tool="WebSearch"),
            {"type": "addDirectories", "directories": ["/srv/data"], "destination": "session"},
            {"type": "setMode", "mode": "acceptEdits", "destination": "session"}])
        choices = translate.crate_shape(claude.events[-1])["body"]["choices"]
        self.assertEqual([(c["id"], c["label"]) for c in choices], [
            ("c0", "Allow once"), ("c1", "Always allow python3 greet.py"),
            ("c4", "Allow python3 -c ' * for this session"), ("c5", "Always allow WebSearch everywhere"),
            ("c6", "Allow access to /srv/data for this session"), ("c7", "Allow, and switch to acceptEdits mode"),
            ("c8", "Deny")])


class ClaudeResumedTurns(unittest.TestCase):
    """A driver that restarts resumes the session with a fresh translator. Its turns must not take the
    item ids of the turns before, or they would edit those turns' rows."""

    @staticmethod
    def first_turn(uuid):
        claude = translate.Claude()
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "uuid": uuid, "claude_code_version": "9.9.9"}})
        return next(e["item"] for e in claude.events if e["type"] == "turn")

    def test_a_resumed_sessions_first_turn_has_its_own_id(self):
        self.assertNotEqual(self.first_turn("u-before"), self.first_turn("u-after"))


class ClaudeTodoPlan(unittest.TestCase):
    """Claude Code's `TodoWrite` tool updates one `plan` item for the turn and emits no `tool` items;
    unreadable inputs still fall back to an ordinary `tool`."""

    @staticmethod
    def init(uuid="u1"):
        return {"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "uuid": uuid,
            "claude_code_version": "9.9.9", "slash_commands": []}}

    @staticmethod
    def todo_call(tid, inp, parent=None):
        return {"dir": "in", "via": "message", "msg": {
            "type": "assistant", "session_id": "s1", "uuid": f"msg-{tid}", "parent_tool_use_id": parent,
            "message": {"role": "assistant", "content": [{"type": "tool_use", "id": tid, "name": "TodoWrite", "input": inp}]}}}

    @staticmethod
    def todo_result(tid):
        return {"dir": "in", "via": "message", "msg": {
            "type": "user", "session_id": "s1", "uuid": f"res-{tid}",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": "Todos updated"}]}}}

    @staticmethod
    def turn_done(uuid="r1"):
        return {"dir": "in", "via": "message", "msg": {
            "type": "result", "subtype": "success", "session_id": "s1", "uuid": uuid, "is_error": False, "duration_ms": 10}}

    def test_todowrite_updates_one_plan_item_without_tool_items(self):
        claude = translate.Claude()
        first = self.todo_call("toolu_1", {"todos": [
            {"content": "Read greet.py", "status": "in_progress", "activeForm": "Reading greet.py"},
            {"content": "Read test_greet.py", "status": "pending", "activeForm": "Reading test_greet.py"},
        ]})
        second = self.todo_call("toolu_2", {"todos": [
            {"content": "Read greet.py", "status": "completed", "activeForm": "Reading greet.py"},
            {"content": "Read test_greet.py", "status": "completed", "activeForm": "Reading test_greet.py"},
        ]})
        for rec in (self.init("u1"), first, self.todo_result("toolu_1"), second, self.todo_result("toolu_2"), self.turn_done()):
            claude.feed(rec)
        events = [translate.crate_shape(e) for e in claude.events]
        self.assertEqual([e for e in events if e["type"] == "tool"], [])
        plans = [e for e in events if e["type"] == "plan"]
        self.assertEqual(len(plans), 2)
        self.assertEqual([p["item"] for p in plans], ["todo:s1:u1", "todo:s1:u1"])
        self.assertEqual(plans[0]["state"], "running")
        self.assertEqual(plans[0]["text"], "[ ] Read greet.py\n[ ] Read test_greet.py")
        self.assertEqual(plans[0]["body"], {"entries": [
            {"text": "Read greet.py", "state": "running"},
            {"text": "Read test_greet.py", "state": "pending"},
        ]})
        self.assertEqual(plans[0]["native"]["kind"], "assistant [tool_use: TodoWrite]")
        self.assertEqual(plans[0]["native"]["payload"], first["msg"])
        self.assertEqual(plans[1]["state"], "done")
        self.assertEqual(plans[1]["text"], "[x] Read greet.py\n[x] Read test_greet.py")
        self.assertEqual(plans[1]["body"], {"entries": [
            {"text": "Read greet.py", "state": "done"},
            {"text": "Read test_greet.py", "state": "done"},
        ]})

    def test_exit_plan_mode_and_subagent_todos_have_distinct_ids(self):
        claude = translate.Claude()
        for rec in (
            self.init("u1"),
            {"dir": "in", "via": "callback", "msg": {
                "kind": "can_use_tool", "toolName": "ExitPlanMode", "input": {"plan": "1. Edit greet.py"},
                "options": {"toolUseID": "toolu_plan", "requestId": "r1"}}},
            self.todo_call("toolu_1", {"todos": [{"content": "Main", "status": "in_progress"}]}),
            self.todo_call("toolu_2", {"todos": [{"content": "Sub", "status": "pending"}]}, parent="toolu_sub"),
        ):
            claude.feed(rec)
        self.assertEqual([e["item"] for e in claude.events if e["type"] == "plan"],
                         ["plan:toolu_plan", "todo:s1:u1", "todo:s1:u1:toolu_sub"])

    def test_unreadable_todowrite_falls_back_to_tool(self):
        for i, inp in enumerate([
            {},
            {"todos": "bad"},
            {"todos": ["bad"]},
            {"todos": [{"status": "pending"}]},
            {"todos": [{"content": 42, "status": "pending"}]},
            {"todos": [{"content": "Step", "status": "blocked"}]},
            {"todos": [{"content": "Step", "status": []}]},
            {"todos": [{"content": "Step", "status": {}}]},
        ]):
            claude = translate.Claude()
            tid = f"toolu_bad_{i}"
            for rec in (self.init("u1"), self.todo_call(tid, inp), self.todo_result(tid)):
                claude.feed(rec)
            self.assertEqual([e for e in claude.events if e["type"] == "plan"], [])
            tools = [e for e in claude.events if e["type"] == "tool"]
            self.assertEqual([(t["item"], t["state"], t["body"]["kind"], t["body"]["name"]) for t in tools],
                             [(tid, "running", "other", "TodoWrite"), (tid, "done", "other", "TodoWrite")])

    def test_new_todowrite_after_done_in_same_turn_gets_fresh_id(self):
        claude = translate.Claude()
        for rec in (
            self.init("u1"),
            self.todo_call("toolu_1", {"todos": [{"content": "First", "status": "completed"}]}),
            self.todo_call("toolu_2", {"todos": [{"content": "Second", "status": "in_progress"}]}),
        ):
            claude.feed(rec)
        self.assertEqual([(e["item"], e["state"]) for e in claude.events if e["type"] == "plan"],
                         [("todo:s1:u1", "done"), ("todo:s1:u1:1", "running")])


class AcpChunksWithoutIds(unittest.TestCase):
    """ACP lets an agent stream a message with no `messageId`. Its chunks still make one item, and a
    message after its thinking is an item of its own. The shapes are those of
    `fixtures/recordings/acp/opencode/simple.jsonl`, with the ids left out."""

    @staticmethod
    def run_turn(chunks):
        acp = translate.Acp()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/work/demo", "mcpServers": []}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 1, "result": {"sessionId": "s1"}}})
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": []}}})
        for kind, text in chunks:
            acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": "s1", "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}}}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "end_turn"}}})
        return [(e["type"], e["text"]) for e in acp.events if e["type"] in ("message", "reasoning")]

    def test_chunks_with_no_id_make_one_item(self):
        made = self.run_turn([("agent_message_chunk", "Hel"), ("agent_message_chunk", "lo")])
        self.assertEqual(made, [("message", "Hello")])

    def test_thinking_then_words_make_two_items(self):
        made = self.run_turn([("agent_thought_chunk", "Hm"), ("agent_message_chunk", "Hi"), ("agent_message_chunk", "!")])
        self.assertEqual(made, [("reasoning", "Hm"), ("message", "Hi!")])


class AcpTurns(unittest.TestCase):
    """A turn is the `session/prompt` that started it, and ends only with the reply to that prompt."""

    @staticmethod
    def started(session="s1"):
        acp = translate.Acp()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/work/demo", "mcpServers": []}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 1, "result": {"sessionId": session}}})
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {"sessionId": session, "prompt": []}}})
        return acp

    @staticmethod
    def turns(acp):
        return [(e["turn"], e["state"]) for e in acp.events if e["type"] == "turn"]

    def test_a_session_info_update_sets_and_clears_the_sessions_title(self):
        """D-177. A null clears the title; an update with no title, as Goose sends around each turn,
        or one for another session, leaves it as it is."""
        acp = self.started()
        before = len(acp.events)
        for session, update in [("s1", {"title": "Fix the build"}), ("s1", {"title": "Fix the build"}),
                                ("s1", {"_meta": {"goose": {"activeRunId": None}}}), ("s2", {"title": "Another session"}),
                                ("s1", {"title": None})]:
            acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": session, "update": {"sessionUpdate": "session_info_update", **update}}}})
        sessions = [e for e in acp.events[before:] if e["type"] == "session"]
        self.assertEqual([e["body"].get("title") for e in sessions], ["Fix the build", None])
        self.assertEqual({e["item"] for e in sessions}, {"session:s1"})

    def test_a_prompt_during_a_turn_and_its_refusal_leave_the_turn_running(self):
        acp = self.started()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": []}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 3, "error": {"code": -32600, "message": "busy"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running")])
        self.assertEqual([e["type"] for e in acp.events][-1], "error")
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "end_turn"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running"), ("s1:2", "done")])

    def test_a_prompt_the_agent_takes_during_a_turn_takes_the_turn_over_from_the_first(self):
        """#377. Antigravity answers the first prompt with `end_turn` at once, and works on for the
        second: the first's reply hands the turn over, and only the last reply ends it."""
        acp = self.started()
        for rid in (3, 4):
            acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": rid, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": []}}})
        for rid in (2, 3):
            acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": rid, "result": {"stopReason": "end_turn"}}})
            self.assertEqual(self.turns(acp), [("s1:2", "running")])
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 4, "result": {"stopReason": "end_turn"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running"), ("s1:2", "done")])

    def test_a_refused_or_cancelled_prompt_hands_the_turn_to_no_one(self):
        acp = self.started()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": []}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 3, "error": {"code": -32603, "message": "waiting"}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "end_turn"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running"), ("s1:2", "done")])
        acp = self.started()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"sessionId": "s1", "prompt": []}}})
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "cancelled"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running"), ("s1:2", "cancelled")])

    def test_a_reply_with_a_stop_reason_nobody_knows_ends_the_turn_as_failed(self):
        acp = self.started()
        acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "something_new"}}})
        self.assertEqual(self.turns(acp), [("s1:2", "running"), ("s1:2", "failed")])

    def test_a_repeated_request_takes_no_name_a_first_could_have(self):
        """A second request for one tool call is an item of its own, an approval or a question, and
        its name is not one a first request could have, even for a tool call whose id holds the
        delimiter and the second request's id. As `a_repeated_request_takes_no_name_a_first_could_have`
        in the ACP crate."""
        approval = lambda call: {"method": "session/request_permission", "params": {
            "sessionId": "s1", "toolCall": {"toolCallId": call},
            "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]}}
        question = lambda call: {"method": "elicitation/create", "params": {
            "mode": "form", "sessionId": "s1", "toolCallId": call, "message": "Questions",
            "requestedSchema": {"type": "object", "properties": {"q0": {"type": "string", "title": "Pick"}}}}}
        for kind, request in (("approval", approval), ("question", question)):
            for asked in ([(9, "t:7"), (5, "t"), (7, "t")], [(5, "t"), (7, "t"), (9, "t:7")]):
                acp = self.started()
                for rid, call in asked:
                    acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": rid, **request(call)}})
                items = [e["item"] for e in acp.events if e["type"] == kind]
                self.assertEqual(len(set(items)), 3, (kind, asked, items))
                self.assertTrue(all(i.startswith(f"{kind}:") or i.startswith(f"{kind}+") for i in items), items)

    def test_a_repeated_request_takes_no_name_a_tool_call_could_have(self):
        """A repeated request's name is not one a tool call, `{session}:{tool call}`, could have,
        even in a session named like a repeat, with the tool call reported after the request. As
        `a_repeated_request_takes_no_name_a_tool_call_could_have` in the ACP crate."""
        approval = lambda s, call: {"method": "session/request_permission", "params": {
            "sessionId": s, "toolCall": {"toolCallId": call},
            "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]}}
        question = lambda s, call: {"method": "elicitation/create", "params": {
            "mode": "form", "sessionId": s, "toolCallId": call, "message": "Questions",
            "requestedSchema": {"type": "object", "properties": {"q0": {"type": "string", "title": "Pick"}}}}}
        for kind, request in (("approval", approval), ("question", question)):
            session = f"{kind}+7"
            acp = self.started(session)
            for rid in (5, 7):
                acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "id": rid, **request(session, "t")}})
            acp.feed({"dir": "in", "msg": {"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": session, "update": {"sessionUpdate": "tool_call", "toolCallId": f"{session}:t",
                                                 "title": "Run", "kind": "execute", "status": "pending"}}}})
            asked = {e["item"] for e in acp.events if e["type"] == kind}
            tools = {e["item"] for e in acp.events if e["type"] == "tool"}
            self.assertEqual((len(asked), len(tools)), (2, 1), (kind, asked, tools))
            self.assertFalse(asked & tools, (kind, asked, tools))

    def test_antigravity_other_field_holds_typed_answer(self):
        """Antigravity names a question's free-text twin `<name>_other`; answering in it records
        the typed text on that question, not a second question. Other harnesses keep both fields."""
        form = {
            "jsonrpc": "2.0", "id": "1", "method": "elicitation/create",
            "params": {
                "mode": "form", "sessionId": "s1", "toolCallId": "c1", "message": "The agent has a question.",
                "requestedSchema": {"type": "object", "properties": {
                    "q1": {"type": "string", "title": "Which greeting?",
                           "oneOf": [{"const": "1", "title": "Hello"}, {"const": "2", "title": "Hi"}]},
                    "q1_other": {"type": "string", "title": "Other"},
                }},
            },
        }
        acp = self.started()
        acp.feed({"dir": "out", "msg": {"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}})
        acp.feed({"dir": "in", "msg": {
            "jsonrpc": "2.0", "id": 0,
            "result": {"agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.18"}},
        }})
        acp.feed({"dir": "in", "msg": form})
        acp.feed({"dir": "out", "msg": {
            "jsonrpc": "2.0", "id": "1", "result": {"action": "accept", "content": {"q1_other": "Howdy"}},
        }})
        questions = [e for e in acp.events if e["type"] == "question"]
        self.assertEqual(len(questions), 2)
        self.assertEqual(len(questions[0]["body"]["questions"]), 1)
        self.assertTrue(questions[0]["body"]["questions"][0]["allow_text"])
        self.assertEqual(questions[1]["body"]["answer"], [{"question": "q1", "options": [], "text": "Howdy"}])

        other = self.started()
        other.feed({"dir": "in", "msg": form})
        other_q = [e for e in other.events if e["type"] == "question"]
        self.assertEqual(len(other_q), 1)
        self.assertEqual([q["id"] for q in other_q[0]["body"]["questions"]], ["q1", "q1_other"])
        self.assertFalse(other_q[0]["body"]["questions"][0]["allow_text"])

if __name__ == "__main__":
    unittest.main()


def pi_turn(stamp: int) -> list[dict]:
    """The start of a Pi run for a prompt, as `fixtures/recordings/pi/two_turns.jsonl` has it."""
    user = {"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": stamp}
    return [{"dir": "in", "msg": {"type": "agent_start"}},
            {"dir": "in", "msg": {"type": "message_start", "message": user}}]


class PiTurnBoundary(unittest.TestCase):
    """Pi says a run started for a prompt only after the run before it has ended. A prompt sent
    before the client read that end still starts the next turn, as the person's."""

    def test_the_next_turn_is_started_by_the_person(self):
        pi = translate.Pi()
        for record in [{"dir": "out", "msg": {"id": "1", "type": "prompt", "message": "hi"}},
                       {"dir": "in", "msg": {"id": "1", "type": "response", "command": "prompt", "success": True,
                                             "data": {"disposition": "started"}}},
                       *pi_turn(1),
                       {"dir": "out", "msg": {"id": "2", "type": "prompt", "message": "hi", "streamingBehavior": "steer"}},
                       {"dir": "in", "msg": {"type": "agent_settled", "aborted": False}},
                       {"dir": "in", "msg": {"id": "2", "type": "response", "command": "prompt", "success": True,
                                             "data": {"disposition": "started"}}},
                       *pi_turn(2)]:
            pi.feed(record)
        turns = [e for e in pi.events if e["type"] == "turn" and e["state"] == "running"]
        self.assertEqual([t["body"]["started_by"] for t in turns], ["user", "user"])


class PiCancelledNewSession(unittest.TestCase):
    def test_an_extension_that_keeps_the_session_is_an_error_and_the_session_stays(self):
        pi = translate.Pi()
        pi.session = "s1"
        pi.feed({"dir": "out", "msg": {"id": "1", "type": "new_session"}})
        pi.feed({"dir": "in", "msg": {"id": "1", "type": "response", "command": "new_session", "success": True,
                                      "data": {"cancelled": True}}})
        [error] = pi.events
        self.assertEqual((error["type"], error["state"], error["body"]), ("error", "failed", {"request": "new_session"}))
        self.assertEqual(pi.session, "s1")


def hermes_turn_start(message: str, chat_type: str, chat: str, user: str) -> dict:
    source = {"chat_id": chat, "chat_type": chat_type, "user_id": user}
    return {"dir": "in", "via": "hook", "msg": {"method": "on_processing_start", "params": {
        "event": {"message_id": message, "text": "hi", "source": source}}}}


class HermesDirectChatApproval(unittest.TestCase):
    """Hermes names a direct chat's session after the chat alone, `agent:main:<platform>:dm:<chat>`, as the
    plugin's `names_session` knows (#171). An approval of that session that arrives while a newer turn of
    another chat runs belongs to the direct chat's turn, not the latest."""

    def test_the_approval_goes_to_the_direct_chats_turn(self):
        hermes = translate.Hermes()
        for record in [hermes_turn_start("m-1", "dm", "c-1", "u-1"),
                       hermes_turn_start("m-2", "group", "g-1", "u-2"),
                       {"dir": "in", "via": "hook", "msg": {"method": "_send_exec_approval_prompt", "params": {"prompt": {
                           "session_key": "agent:main:recorder:dm:c-1", "command": "ls", "request_id": "r-1",
                           "actions": [["Allow Once", "once", "primary"], ["Deny", "deny", "danger"]]}}}}]:
            hermes.feed(record)
        [approval] = [e for e in hermes.events if e["type"] == "approval"]
        self.assertEqual((approval["session"], approval["turn"]), ("dm:c-1:u-1", "m-1"))


class ClaudeRateLimitNotice(unittest.TestCase):
    """Parity test with packages/claude-code/test/cases.test.ts (#371)."""

    def test_rejected_and_warning_rate_limit_events_emit_warning_notices(self):
        claude = translate.Claude()
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "system", "subtype": "init", "session_id": "s1", "uuid": "u1",
            "model": "m", "permissionMode": "default", "claude_code_version": "2.1.0", "slash_commands": [],
        }})
        before = len(claude.events)
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1", "uuid": "rl-ok",
            "rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour", "resetsAt": 1796970000, "utilization": 0.2},
        }})
        self.assertEqual(len(claude.events), before)

        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1", "uuid": "rl-warn",
            "rate_limit_info": {"status": "allowed_warning", "rateLimitType": "seven_day_opus", "resetsAt": 1796970000000, "utilization": 0.85},
        }})
        warn = claude.events[-1]
        self.assertEqual((warn["type"], warn["state"], warn["item"], warn["title"]),
                         ("notice", "done", "rate-limit:rl-warn", "Approaching usage limit"))
        self.assertEqual(warn["text"], "Weekly Opus usage limit at 85%. Resets 2026-12-11 06:20 UTC.")
        self.assertEqual(warn["body"], {"kind": "warning", "reason": "seven_day_opus"})

        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1", "uuid": "rl-rej",
            "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1796970000, "utilization": 1},
        }})
        rej = claude.events[-1]
        self.assertEqual((rej["type"], rej["state"], rej["item"], rej["title"]),
                         ("notice", "done", "rate-limit:rl-rej", "Usage limit reached"))
        self.assertEqual(rej["text"], "5-hour usage limit reached. Resets 2026-12-11 06:20 UTC.")
        self.assertEqual(rej["body"], {"kind": "warning", "reason": "five_hour"})

        bare_msg = {
            "type": "rate_limit_event", "session_id": "s1", "uuid": "rl-bare",
            "rate_limit_info": {"status": "rejected"},
        }
        claude.feed({"dir": "in", "via": "message", "msg": bare_msg})
        bare = claude.events[-1]
        self.assertEqual(bare["text"], "Usage limit reached.")
        self.assertEqual(bare["body"], {"kind": "warning"})
        self.assertEqual((bare["session"], bare["turn"]), ("s1", "s1:u1"))
        self.assertEqual(bare["native"], {"kind": "rate_limit_event", "payload": bare_msg})

        # Out-of-range reset (>= year 10000), fractional minute boundary, utilization boundary,
        # oversized integer guard, and distinct missing-UUID IDs.
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1",
            "rate_limit_info": {
                "status": "allowed_warning", "rateLimitType": "five_hour",
                "resetsAt": 253_402_300_800_000, "utilization": 0.004999999999999999,
            },
        }})
        edge1 = claude.events[-1]
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1",
            "rate_limit_info": {
                "status": "rejected", "rateLimitType": "five_hour",
                "resetsAt": 1796969999.9999998,
            },
        }})
        edge2 = claude.events[-1]
        claude.feed({"dir": "in", "via": "message", "msg": {
            "type": "rate_limit_event", "session_id": "s1", "uuid": "rl-big",
            "rate_limit_info": {
                "status": "allowed_warning", "rateLimitType": "five_hour",
                "resetsAt": 10**400, "utilization": 10**400,
            },
        }})
        big = claude.events[-1]
        self.assertEqual(edge1["text"], "5-hour usage limit at 0%.")
        self.assertEqual(edge2["text"], "5-hour usage limit reached. Resets 2026-12-11 06:19 UTC.")
        self.assertEqual(edge1["item"], "rate-limit:s1:u1:1")
        self.assertEqual(edge2["item"], "rate-limit:s1:u1:2")
        self.assertEqual(big["text"], "Approaching 5-hour usage limit.")
