#!/usr/bin/env python3
"""Design prototype: translate a recorded harness session into the proposed agent events.

This is not driver code. It exists to test the event model in docs/design/event-model.md
against real recordings: every field in an agent event has to come from somewhere, and every
native message has to be either translated or deliberately not sent.

Usage:
    translate.py <recording.jsonl>             print the agent events, one JSON object per line
    translate.py <recording.jsonl> --brief     the same, without ids and native payloads
    translate.py --check <recordings-dir>...   translate every recording and report coverage

The check also reports the session items, and which native call each control was seen as.

An agent event:

    {
      "harness": "codex",          which harness produced it
      "session": "...",            the harness's session or thread id
      "turn": "...",               the turn it belongs to
      "subagent": "...",           for a subagent's work, its task item (D-142); left out otherwise.
                                   This prototype follows one thread, so it never sets it
      "item": "...",               stable id; a later event with the same id replaces this one
      "seq": 7,                    order within the session, from 1
      "type": "tool",              one of ITEM_TYPES
      "state": "running",          one of STATES
      "title": "Running a command",
      "text": "python3 greet.py",  the plain rendering, readable on its own
      "body": {...},               fields specific to the item type
      "native": {"kind": "...", "payload": {...}}   left out where the harness said nothing, see below
    }

An event carries no native message when the driver made it up, such as an item the driver closed
because the harness never did, and when it is a secret question that is no longer waiting (D-056).
Nothing is cut to fit a size: the core applies the 64 KB limit (D-057).

    translate.py --expected <recordings-dir>           write the events of each recording of a
                                                       driven harness, in the shape the Rust types read,
                                                       under expected/
    translate.py --expected <recordings-dir> --check   fail if those files are not what it would write

It has no dependencies.
"""

from __future__ import annotations

import collections
import datetime
import itertools
import json
import math
import sys
from pathlib import Path

ITEM_TYPES = [
    "turn",  # a turn started or ended
    "message",  # text the agent says
    "reasoning",  # the agent's thinking
    "tool",  # a tool the agent used; body.kind says which sort
    "approval",  # the agent wants permission for one action
    "question",  # the agent asks the person something
    "plan",  # the agent's plan or to-do list
    "task",  # work that runs beside or beyond the turn: a subagent, a background job
    "notice",  # compaction, waiting, a retry, a model change
    "error",  # something failed
    "session",  # a session with the harness: its settings, its own actions and its slash commands
]
STATES = ["running", "waiting", "done", "failed", "declined", "cancelled"]
TOOL_KINDS = ["command", "edit", "read", "search", "fetch", "mcp", "subagent", "other"]

NO_NATIVE = object()  # pass as `native` for an event that must carry no native message (D-056)


def clip(s, n=None):
    """Text as the event carries it. Nothing is cut: the core applies the size limit (D-057)."""
    return "" if s is None else str(s)


def has_secret(ev):
    """A question item with a secret question. Once it stops waiting it carries no native message,
    and its answer names the question and nothing else (D-041, D-056)."""
    return ev["type"] == "question" and any(q.get("secret") for q in ev["body"].get("questions") or [])


def grants(value):
    """Whether a permission grant grants anything: a true flag or a non-empty list somewhere in it.
    `{"network": {"enabled": false}}` and `{"fileSystem": {"read": [], "write": []}}` grant nothing."""
    if isinstance(value, dict):
        return any(grants(v) for v in value.values())
    if isinstance(value, list):
        return len(value) > 0
    return value is True


def clip_native(payload):
    """The native payload, whole. The core applies the size limit (D-057)."""
    return payload


def _non_neg_int(v):
    return v if isinstance(v, int) and not isinstance(v, bool) and v >= 0 else None


def _pos_int(v):
    return v if isinstance(v, int) and not isinstance(v, bool) and v > 0 else None


def _claude_context_tokens(usage):
    if not isinstance(usage, dict):
        return None
    total = 0
    any_field = False
    for key in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"):
        n = _non_neg_int(usage.get(key))
        if n is not None:
            total += n
            any_field = True
    return total if any_field else None


def decision_choice(d):
    """What a decision Codex offers on an approval does, and what its button says: each kind Codex's
    schema (0.169.0) documents, or None. A network rule allows or denies by its own action, and lasts."""
    if isinstance(d, str):
        return {"accept": ("allow", "Allow once"), "acceptForSession": ("allow", "Allow for this session"),
                "decline": ("deny", "Deny"), "cancel": ("deny", "Deny and stop")}.get(d)
    if isinstance(d, dict) and len(d) == 1:
        if "acceptWithExecpolicyAmendment" in d:
            prefix = " ".join(str(a) for a in (d["acceptWithExecpolicyAmendment"] or {}).get("execpolicy_amendment") or [])
            return "allow", f"Always allow {shown(prefix)}" if prefix else "Allow, and don't ask again for this command"
        rule = (d.get("applyNetworkPolicyAmendment") or {}).get("network_policy_amendment") or {}
        host, action = rule.get("host"), rule.get("action")
        if isinstance(host, str) and action in ("allow", "deny"):
            return action, f"Always {action} {host}"
    return None


SCOPE_NAMES = 40


def shown(text):
    """A rule, command or directory as a button shows it, cut short when it is long."""
    flat = " ".join(str(text).split())
    return flat[:SCOPE_NAMES - 1] + "\u2026" if len(flat) > SCOPE_NAMES else flat


def named(things):
    """Names up to two things and counts the rest."""
    first = [shown(t) for t in things[:2]]
    more = len(things) - len(first)
    return ", ".join(first) + (f" and {more} more" if more > 0 else "")


def suggestion_label(s):
    """What a Claude Code permission suggestion says on its button, or None when it is not offered: it must
    say what it allows, so a rule that denies or asks, a removal and a kind the driver does not know are
    left out (the person can still allow once or deny). The label says how long it lasts: the project is
    the default and goes unsaid, a session or everywhere is named."""
    s = s if isinstance(s, dict) else {}
    dest = s.get("destination")
    if s.get("type") == "setMode":
        return f"Allow, and switch to {s.get('mode')} mode"
    if s.get("type") == "addRules" and s.get("behavior") == "allow":
        rules = []
        for r in s.get("rules") or []:
            r = r if isinstance(r, dict) else {}
            tool, content = str(r.get("toolName")), r.get("ruleContent")
            rules.append(tool if not content else content if tool == "Bash" else f"{tool}({content})")
        if not rules:
            return None
        what = named(rules)
    elif s.get("type") == "addDirectories":
        dirs = [str(d) for d in s.get("directories") or []]
        if not dirs:
            return None
        what = "access to " + named(dirs)
    else:
        return None
    if dest in ("session", "cliArg"):
        return f"Allow {what} for this session"
    return f"Always allow {what}" + (" everywhere" if dest == "userSettings" else "")


class Translator:
    harness = "?"

    def __init__(self):
        self.events: list[dict] = []
        self.session = None
        self.turn = None
        self.seq = 0  # every event this translator made; some made-up item ids use it
        self.seq_in = collections.Counter()  # session -> events in it, for each event's `seq`
        self.open: dict[str, dict] = {}  # item id -> last event, for items not yet finished
        self.not_sent = collections.Counter()
        self.unmapped = collections.Counter()
        self.sessions: dict[str, str] = {}  # session item -> its body as last sent
        self.controls = collections.Counter()  # (control, the native call it was seen as)

    def emit(self, item, type_, state, title, text="", body=None, native_kind="", native=None, owner=None):
        """`owner` is the (session, turn) the item belongs to, when that is not the current one."""
        if owner is None:
            owner = (self.session, self.turn)
        session, turn = owner
        assert type_ in ITEM_TYPES and state in STATES, (type_, state)
        self.seq += 1
        self.seq_in[session] += 1
        if native_kind.startswith("(none"):
            native = NO_NATIVE  # the driver made this event up; the harness said nothing
        ev = {
            "harness": self.harness,
            "session": session,
            "turn": turn,
            "item": item,
            "seq": self.seq_in[session],
            "type": type_,
            "state": state,
            "title": title,
            "text": clip(text),
            "body": body or {},
            "native": None if native is NO_NATIVE else {"kind": native_kind, "payload": clip_native(native)},
        }
        self.events.append(ev)
        if state in ("running", "waiting"):
            self.open[item] = ev
        else:
            self.open.pop(item, None)
        return ev

    def close_open_items(self, reason, keep_message_questions=False, keep_turns=()):
        """A turn ended. Anything still running will never report again, so close it. A question
        answered by the person's next message is still waiting when a turn completes normally. What
        belongs to another turn still running (`keep_turns`) stays open."""
        for item, ev in list(self.open.items()):
            if ev["type"] in ("turn", "task", "session") or ev["turn"] in keep_turns:
                continue  # tasks and sessions may outlive the turn; the turn closes itself
            if keep_message_questions and ev["type"] == "question" and ev["body"].get("answer_via") == "message":
                continue
            self.emit(
                item, ev["type"], "cancelled", ev["title"], ev["text"], ev["body"],
                native_kind="(none: closed by the driver)",
                native=NO_NATIVE if has_secret(ev) else {"reason": reason},
                owner=(ev["session"], ev["turn"]),
            )

    def session_item(self, sid, settings, native_kind, native, actions=(), commands=(), version=None, title=None, context=None):
        """A session started, or something about it changed. Sent only when the body differs from the
        last one sent, so a harness that repeats its settings on every turn produces no edits.

        A setting is {"id", "label", "value", "options", "approve"}. "options" is None when the
        harness does not say what it accepts. "approve" marks a setting that decides what the agent
        may do without asking, which needs the right to approve (D-032). `title` is the harness's
        own title for the session, left out when it gives none (D-177); a change of it is an edit,
        and no notice, since nobody set it (D-046)."""
        item = f"session:{sid}"
        body = {"settings": settings, "actions": list(actions), "commands": list(commands)}
        if version is not None:
            body = {"harness_version": version, **body}
        if title is not None:
            body["title"] = title
        if context is not None:
            body["context"] = context
        key = json.dumps(body, sort_keys=True)
        if self.sessions.get(item) == key:
            return
        self.sessions[item] = key
        text = ", ".join(
            f"{x['label']}: {(x.get('option_labels') or {}).get(x['value'], x['value'])}"
            for x in settings
            if x.get("value") is not None
        )
        turn, self.turn = self.turn, None  # a session belongs to no turn
        self.emit(item, "session", "running", "Session", text, body, native_kind, native)
        self.turn = turn

    def end_session(self, sid, reason):
        """Nothing a harness sent in any recording says a session is over. The driver ends the item
        itself, when the chat's session is replaced."""
        item = f"session:{sid}"
        prev = self.open.get(item)
        if prev is None:
            return
        turn, self.turn = self.turn, None
        self.emit(item, "session", "done", "Session ended", prev["text"], prev["body"],
                  "(none: closed by the driver)", {"reason": reason})
        self.turn = turn

    @staticmethod
    def setting(id_, label, value, options=None, approve=False, option_labels=None):
        s = {"id": id_, "label": label, "value": value, "options": options, "approve": approve}
        if option_labels:
            s["option_labels"] = option_labels
        return s

    def control(self, name, native):
        self.controls[(name, native)] += 1

    def skip(self, kind):
        self.not_sent[kind] += 1

    def unknown(self, kind):
        self.unmapped[kind] += 1


# ---------------------------------------------------------------------------- Codex


class Codex(Translator):
    harness = "codex"
    NOT_SENT = {
        "initialized", "thread/started", "thread/status/changed", "thread/settings/updated",
        "thread/tokenUsage/updated", "account/updated", "account/rateLimits/updated",
        "remoteControl/status/changed", "mcpServer/startupStatus/updated", "turn/moderationMetadata",
        "turn/diff/updated", "serverRequest/resolved", "skills/changed", "thread/name/updated",
        "thread/closed", "thread/environment/connected", "model/verification",
        "thread/readState/changed", "thread/goal/cleared", "thread/goal/updated", "deprecationNotice",
    }

    def __init__(self):
        super().__init__()
        self.pending: dict = {}  # JSON-RPC request id -> what the client asked or was asked
        self.usage = {}  # turn -> [tokens before its first model call, the thread's total since]
        self.starts = []  # (request id, who, thread it names) for each request that will start a turn, oldest first
        # A translator follows one thread: the chat's session. The transport gives it only that
        # thread's messages; one for another thread makes no event and is counted here.
        self.other_threads = 0
        self.settings: dict = {}  # what Codex has said about the thread's settings, merged
        self.models = None  # model ids, once the client has asked for the list
        self.modes = None  # collaboration modes, once the client has asked for the list

    def feed(self, rec):
        m, out = rec["msg"], rec["dir"] == "out"
        if "_recorder" in m:
            if "new one started" in m["_recorder"]:
                self.harness_stopped()
            return
        method = m.get("method")
        if out:
            if method:
                self.pending[("c", m.get("id"))] = (method, (self.session, self.turn))  # where it was sent
                if "id" in m and method in ("turn/start", "thread/compact/start"):
                    self.starts.append((m["id"], "user" if method == "turn/start" else "control",
                                        (m.get("params") or {}).get("threadId")))
                p = m.get("params") or {}
                if method == "turn/interrupt":
                    self.control("interrupt", "turn/interrupt")
                elif method == "thread/start":
                    self.control("new_session", "thread/start")
                elif method == "thread/resume":
                    self.control("(resume a session)", "thread/resume")
                elif method == "thread/compact/start":
                    self.control("(action) compact", "thread/compact/start")
                elif method in ("thread/settings/update", "turn/settings/update"):
                    for k in sorted(set(p) - {"threadId", "turnId"}):
                        self.control(f"set {k}", method)
                elif method == "turn/start":
                    for k in ("model", "collaborationMode", "approvalPolicy", "sandboxPolicy"):
                        if k in p:
                            self.control(f"set {k}", f"turn/start with {k}")
                elif method == "turn/steer":
                    self.control("(message during a turn)", "turn/steer")
                if method == "turn/steer":
                    return self.skip("client: turn/steer")  # the harness echoes it as a userMessage
                return self.skip(f"client: {method}")
            return self.answer(m)  # the client's response to a server request
        if method is None:
            return self.response(m)
        p = m.get("params") or {}
        if "delta" in method.lower():
            return self.skip("partial text and output (…/delta)")
        if method in self.NOT_SENT:
            if method == "thread/tokenUsage/updated" and not self.for_another_thread(p.get("threadId")):
                # `last` is one model call; `total` counts the whole thread. A turn used the
                # increase in the total from before its first call.
                tu = p.get("tokenUsage") or {}
                total, last = tu.get("total") or {}, tu.get("last") or {}
                if p.get("turnId") not in self.usage:
                    self.usage[p.get("turnId")] = [{k: (total.get(k) or 0) - (last.get(k) or 0) for k in ("inputTokens", "outputTokens")}, total]
                self.usage[p.get("turnId")][1] = total
                used = _non_neg_int(last.get("totalTokens"))
                if used is None:
                    inp, out_t = _non_neg_int(last.get("inputTokens")), _non_neg_int(last.get("outputTokens"))
                    if inp is not None and out_t is not None:
                        used = inp + out_t
                size = _pos_int(tu.get("modelContextWindow"))
                if used is not None and size is not None and self.session is not None:
                    self.settings["context"] = {"used": used, "size": size}
                    return self.thread_settings(method, {}, p)
            if method == "thread/started":  # the reply to the client's request picks the session
                if self.for_another_thread((p.get("thread") or {}).get("id")):
                    return
                return self.thread_settings(method, p.get("thread") or {}, p)
            if method == "thread/settings/updated":
                if self.for_another_thread(p.get("threadId")):
                    return
                return self.thread_settings(method, p.get("threadSettings") or {}, p)
            if method == "thread/name/updated":  # null for no name (D-177)
                if self.for_another_thread(p.get("threadId")) or self.session is None:
                    return
                self.settings["title"] = p.get("threadName")
                return self.thread_settings(method, {}, p)
            if method == "serverRequest/resolved" and not self.for_another_thread(p.get("threadId")):
                # Codex waits no longer: the item closes now, though the turn goes on. One already
                # answered keeps its answer.
                req = self.pending.get(("s", p.get("requestId")))
                prev = self.open.get(req["item"]) if req else None
                if prev is not None:
                    native = NO_NATIVE if has_secret(prev) else p  # D-056
                    return self.emit(req["item"], prev["type"], "cancelled", prev["title"], prev["text"], prev["body"],
                                     method, native, owner=(prev["session"], prev["turn"]))
            return self.skip(method)
        handler = {
            "turn/started": self.turn_started,
            "turn/completed": self.turn_completed,
            "item/started": self.item,
            "item/completed": self.item,
            "item/commandExecution/requestApproval": self.approval,
            "item/fileChange/requestApproval": self.approval,
            "item/permissions/requestApproval": self.approval,
            "item/tool/requestUserInput": self.user_input,
            "mcpServer/elicitation/request": self.elicitation,
            "turn/plan/updated": self.plan,
            "thread/compacted": self.compacted,
            "model/rerouted": self.rerouted,
            "error": self.error_notification,
            "warning": self.warning,
        }.get(method)
        if method == "item/tool/call":
            # The client carries out a tool it gave the session; the dynamicToolCall item shows it.
            return self.skip("the client's own tool, shown by its item (item/tool/call)")
        if handler is None:
            return self.unknown(method)
        if self.for_another_thread(p.get("threadId")):
            return
        handler(method, m, p)

    def for_another_thread(self, thread_id):
        """Whether a message names a thread that is not the session, once there is one."""
        other = thread_id is not None and self.session is not None and thread_id != self.session
        self.other_threads += other
        return other

    def harness_stopped(self):
        """The harness process ended. Nothing it was doing will ever report again, so the driver
        closes the open items and the open turn itself."""
        self.close_open_items("the harness process ended")
        turn_item = f"turn:{self.turn}"
        if turn_item in self.open:
            prev = self.open[turn_item]
            self.emit(turn_item, "turn", "cancelled", "Interrupted", "The harness stopped before the turn finished.",
                      prev["body"], native_kind="(none: closed by the driver)", native={"reason": "the harness process ended"})
        self.pending.clear()
        self.starts.clear()
        self.usage.clear()
        self.turn = None

    # -- turns

    def turn_started(self, method, m, p):
        self.turn = (p.get("turn") or {}).get("id")
        # The oldest request that starts a turn started this one. With none, Codex started it.
        self.started_by = self.starts.pop(0)[1] if self.starts else "agent"
        self.emit(f"turn:{self.turn}", "turn", "running", "Working", body={"started_by": self.started_by},
                  native_kind=method, native=p)

    def turn_completed(self, method, m, p):
        turn = p.get("turn") or {}
        status = turn.get("status")
        self.close_open_items(f"the turn ended with status {status}", keep_message_questions=status == "completed")
        state = {"completed": "done", "interrupted": "cancelled", "failed": "failed"}.get(status, "done")
        title = {"done": "Finished", "cancelled": "Interrupted", "failed": "Failed"}[state]
        err = turn.get("error")
        body = {"started_by": getattr(self, "started_by", "user"), "duration_ms": turn.get("durationMs")}
        used = self.usage.pop(turn.get("id"), None)
        if used:
            before, total = used
            body["usage"] = {k: (total.get(c) or 0) - before[c] for k, c in (("input_tokens", "inputTokens"), ("output_tokens", "outputTokens"))}
        self.emit(f"turn:{turn.get('id')}", "turn", state, title, text=(err or {}).get("message", "") if err else "",
                  body=body, native_kind=method, native=p)
        self.turn = None  # nothing that follows belongs to this turn

    # -- items

    def item(self, method, m, p):
        it = p.get("item") or {}
        kind, started = it.get("type"), method == "item/started"
        native_kind = f"{method} [{kind}]"
        iid = it.get("id")
        if kind == "userMessage":
            return self.skip("echo of the user's message (userMessage item)")
        if kind == "agentMessage":
            if started:
                return self.skip("start of a message, before it has text")
            # A phase the event model does not name is left out; the native message keeps it.
            phase = {"final_answer": "final", "commentary": "commentary"}.get(it.get("phase"))
            self.emit(iid, "message", "done", "Message", it.get("text"), {"phase": phase}, native_kind, p)
            if it.get("questions"):
                qs = [
                    {"id": f"q{n}", "text": q.get("title"), "multiple": False, "allow_text": True,
                     "options": [{"id": f"o{k}", "label": o} for k, o in enumerate(q.get("options") or [])]}
                    for n, q in enumerate(it["questions"])
                ]
                self.emit(f"{iid}:question", "question", "waiting", "Question", qs[0]["text"],
                          {"answer_via": "message", "questions": qs}, native_kind, p)
            return
        if kind == "reasoning":
            text = "\n".join(str(x.get("text", x) if isinstance(x, dict) else x) for x in (it.get("summary") or []) + (it.get("content") or []))
            if started or not text.strip():
                return self.skip("reasoning item with no text")
            return self.emit(iid, "reasoning", "done", "Thinking", text, {}, native_kind, p)
        if kind == "commandExecution":
            state = "running" if started else {"completed": "done", "failed": "failed", "declined": "declined"}.get(it.get("status"), "done")
            actions = [a.get("type") for a in it.get("commandActions") or []]
            tool_kind = "read" if actions and all(a == "read" for a in actions) else "search" if "search" in actions else "command"
            body = {"kind": tool_kind, "name": "shell", "command": it.get("command"), "cwd": it.get("cwd")}
            if not started:
                body.update(exit_code=it.get("exitCode"), duration_ms=it.get("durationMs"), output=clip(it.get("aggregatedOutput"), 2000))
            title = {"running": "Running a command", "done": "Ran a command", "failed": "Command failed", "declined": "Command not allowed"}[state]
            return self.emit(iid, "tool", state, title, it.get("command"), body, native_kind, p)
        if kind == "fileChange":
            state = "running" if started else {"completed": "done", "failed": "failed", "declined": "declined"}.get(it.get("status"), "done")
            changes = [{"path": c.get("path"), "change": (c.get("kind") or {}).get("type") if isinstance(c.get("kind"), dict) else c.get("kind"),
                        "diff": clip(c.get("diff"), 2000)} for c in it.get("changes") or []]
            title = {"running": "Editing files", "done": "Edited files", "failed": "Edit failed", "declined": "Edit not allowed"}[state]
            return self.emit(iid, "tool", state, title, ", ".join(c["path"] or "" for c in changes),
                             {"kind": "edit", "name": "apply_patch", "changes": changes}, native_kind, p)
        if kind == "mcpToolCall":
            state = "running" if started else {"completed": "done", "failed": "failed"}.get(it.get("status"), "done")
            name = f"{it.get('server')}.{it.get('tool')}"
            body = {"kind": "mcp", "name": name, "input": it.get("arguments")}
            if not started:
                body["output"] = clip(json.dumps(it.get("result"), ensure_ascii=False), 2000) if it.get("result") is not None else None
                err = it.get("error")
                # Codex sends a failed call's error as an object with a message. The item takes the
                # message; the object stays in the native message.
                body["error"] = err.get("message") if isinstance(err, dict) else err
            return self.emit(iid, "tool", state, "Using a tool" if started else "Used a tool", name, body, native_kind, p)
        if kind == "dynamicToolCall":
            # A tool the client gave the session, such as the driver's send_file (D-090). The client
            # carries it out on Codex's `item/tool/call`; this item shows it like any other tool.
            state = "running" if started else {"completed": "done", "failed": "failed"}.get(it.get("status"), "done")
            name = f"{it['namespace']}.{it.get('tool')}" if it.get("namespace") else it.get("tool")
            body = {"kind": "other", "name": name, "input": it.get("arguments")}
            if not started:
                said = "\n".join(c.get("text") or "" for c in it.get("contentItems") or [] if c.get("type") == "inputText")
                if it.get("success") is False:
                    body["error"] = said
                else:
                    body["output"] = said
            return self.emit(iid, "tool", state, "Using a tool" if started else "Used a tool", name, body, native_kind, p)
        if kind == "webSearch":
            state = "running" if started else "done"
            return self.emit(iid, "tool", state, "Searching the web" if started else "Searched the web", it.get("query"),
                             {"kind": "search", "name": "web_search", "query": it.get("query")}, native_kind, p)
        if kind == "plan":
            if started:
                return self.skip("start of a plan, before it has text")
            return self.emit(iid, "plan", "done", "Plan", it.get("text"), {"text": it.get("text")}, native_kind, p)
        if kind == "sleep":
            state = "running" if started else "done"
            return self.emit(iid, "notice", state, "Waiting", f"Waiting up to {round((it.get('durationMs') or 0) / 1000)} seconds",
                             {"kind": "waiting", "duration_ms": it.get("durationMs")}, native_kind, p)
        if kind == "contextCompaction":
            return self.emit(iid, "notice", "running" if started else "done", "Compacting the conversation", "",
                             {"kind": "compaction"}, native_kind, p)
        if kind == "imageView":
            return self.emit(iid, "tool", "running" if started else "done", "Viewing an image", it.get("path"),
                             {"kind": "read", "name": "view_image", "path": it.get("path")}, native_kind, p)
        self.unknown(native_kind)

    # -- approvals and questions

    def approval(self, method, m, p):
        rid = m.get("id")
        if "permissions" in method:
            return self.permissions(method, m, p)
        offered = p.get("availableDecisions") or ["accept", "decline"]
        choices, native_choices = [], {}
        for n, d in enumerate(offered):
            known = decision_choice(d)
            if known is None:
                continue  # a decision the driver does not know is not offered: its effect would be a guess
            effect, label = known
            if any(c["label"] == label and c["effect"] == effect for c in choices):
                continue  # two buttons that read the same would hide what each does
            cid = f"c{n}"
            native_choices[cid] = d
            choices.append({"id": cid, "label": label, "effect": effect})
        if not any(native_choices[c] == "decline" for c in native_choices):
            cid = f"c{len(offered)}"
            native_choices[cid] = "decline"  # accepted by Codex although it does not list it
            choices.append({"id": cid, "label": "Deny", "effect": "deny"})
        what = "command" if "commandExecution" in method else "file change" if "fileChange" in method else "permission"
        item = f"approval:{p.get('turnId') or self.turn}:{rid}"
        self.pending[("s", rid)] = {"item": item, "native_choices": native_choices, "subject": p.get("itemId"), "what": what, "choices": choices}
        self.emit(item, "approval", "waiting", f"Allow this {what}?", p.get("command") or p.get("reason") or "",
                  {"subject": p.get("itemId"), "choices": choices}, f"{method} (request)", p)

    def permissions(self, method, m, p):
        """Codex asks for more permissions. The reply grants some, for the turn or for the session,
        or grants none, which denies them."""
        rid = m.get("id")
        choices = [{"id": "c0", "label": "Allow for this turn", "effect": "allow"},
                   {"id": "c1", "label": "Allow for this session", "effect": "allow"},
                   {"id": "c2", "label": "Deny", "effect": "deny"}]
        item = f"approval:{p.get('turnId') or self.turn}:{rid}"
        self.pending[("s", rid)] = {"item": item, "choices": choices, "permissions": True}
        self.emit(item, "approval", "waiting", "Allow this permission?", p.get("reason") or "",
                  {"subject": p.get("itemId"), "choices": choices}, f"{method} (request)", p)

    def elicitation(self, method, m, p):
        """An MCP server asks the user for something. Codex also uses this to approve MCP tool calls."""
        rid, meta = m.get("id"), p.get("_meta") or {}
        if meta.get("codex_approval_kind") == "mcp_tool_call":
            # An approval lasts for this call, or for as long as a scope Codex names in `persist`;
            # a scope the driver does not know is not offered. Each choice is the whole result sent.
            persist = meta.get("persist")
            scopes = [persist] if isinstance(persist, str) else [x for x in persist if isinstance(x, str)] if isinstance(persist, list) else []
            labels = {"session": "Allow for this session", "always": "Always allow"}
            offered = [("Allow once", "allow", {"action": "accept", "content": {}})]
            offered += [(labels[x], "allow", {"action": "accept", "content": {}, "_meta": {"persist": x}})
                        for x in scopes if x in labels]
            offered.append(("Deny", "deny", {"action": "decline", "content": None}))
            native_choices = {f"c{n}": result for n, (_, _, result) in enumerate(offered)}
            choices = [{"id": f"c{n}", "label": label, "effect": effect} for n, (label, effect, _) in enumerate(offered)]
            item = f"approval:{p.get('turnId') or self.turn}:{rid}"
            self.pending[("s", rid)] = {"item": item, "native_choices": native_choices, "choices": choices, "decision_key": "action"}
            # The MCP tool waiting for this approval: the open one with the server and tool it names.
            # Codex can run several at once; with no single match, it names none.
            name = f"{p['serverName']}.{meta['tool_name']}" if p.get("serverName") and meta.get("tool_name") else None
            tools = [i for i, ev in self.open.items() if ev["type"] == "tool" and ev["body"].get("kind") == "mcp"
                     and name in (None, ev["body"].get("name"))]
            subject = tools[0] if len(tools) == 1 else None
            return self.emit(item, "approval", "waiting", "Allow this tool?", p.get("message", ""),
                             {"subject": subject, "choices": choices}, f"{method} (request)", p)
        # A form from an MCP server. The chat cannot show one yet, so the driver declines it at once and
        # says so in the chat (D-064).
        self.emit(f"form:{p.get('turnId') or self.turn}:{rid}", "notice", "done", "A form the chat cannot show was declined",
                  p.get("message", ""), {"kind": "warning"}, f"{method} (request)", p)

    def user_input(self, method, m, p):
        rid = m.get("id")
        qs = [{"id": q.get("id"), "header": q.get("header"), "text": q.get("question"), "multiple": False,
               "allow_text": bool(q.get("isOther")), "secret": bool(q.get("isSecret")),
               "options": [{"id": f"o{k}", "label": o.get("label"), "description": o.get("description")} for k, o in enumerate(q.get("options") or [])]}
              for q in p.get("questions") or []]
        item = f"question:{p.get('turnId') or self.turn}:{rid}"
        self.pending[("s", rid)] = {"item": item, "questions": qs}
        self.emit(item, "question", "waiting", "Question", qs[0]["text"] if qs else "",
                  {"answer_via": "request", "subject": p.get("itemId"), "questions": qs}, f"{method} (request)", p)

    def answer(self, m):
        """The client answered a request from the harness."""
        req = self.pending.pop(("s", m.get("id")), None)
        if req is None:
            return self.skip("client: response")
        result = m.get("result") or {}
        prev = self.open.get(req["item"])
        if prev is None:
            return
        if prev["type"] == "approval" and req.get("permissions"):
            granted = grants(result.get("permissions"))
            chosen = "c2" if not granted else "c1" if result.get("scope") == "session" else "c0"
            label = next(c["label"] for c in req["choices"] if c["id"] == chosen)
            self.emit(req["item"], "approval", "done" if granted else "declined", prev["title"], f"Answered: {label}",
                      {**prev["body"], "answer": {"choice": chosen}}, "response to the approval request", result)
        elif prev["type"] == "approval":
            decision = result.get(req.get("decision_key", "decision"))
            if req.get("decision_key") == "action":  # the action and, for an approval that lasts, its scope
                persist = (result.get("_meta") or {}).get("persist")
                chosen = next((c for c, r in req["native_choices"].items()
                               if r["action"] == decision and (r.get("_meta") or {}).get("persist") == persist), None)
            else:
                chosen = next((c for c, d in req["native_choices"].items() if d == decision), None)
            label = next((c["label"] for c in req["choices"] if c["id"] == chosen), str(decision))
            effect = next((c["effect"] for c in req["choices"] if c["id"] == chosen), "deny")
            self.emit(req["item"], "approval", "done" if effect == "allow" else "declined", prev["title"], f"Answered: {label}",
                      {**prev["body"], "answer": {"choice": chosen}}, "response to the approval request", result)
        else:
            answers, native = self.answered(prev["body"]["questions"], result), result
            if has_secret(prev):
                native = NO_NATIVE  # the reply holds the answer (D-056)
            self.emit(req["item"], "question", "done", prev["title"], "Answered",
                      {**prev["body"], "answer": answers}, "response to the question request", native)

    @staticmethod
    def answered(questions, result):
        """What the client's reply answered, for each question asked: the ids of the options whose
        labels it gave, and anything else as typed text. A secret question records only that it was
        answered (D-041). Codex replies to a question with labels; an MCP server's form gets values."""
        if "answers" in result:
            given = {k: (v or {}).get("answers") or [] for k, v in (result.get("answers") or {}).items()}
        else:
            given = {k: [v] for k, v in (result.get("content") or {}).items()}
        out = []
        for q in questions:
            if q["id"] not in given:
                continue
            if q.get("secret"):
                out.append({"question": q["id"]})
                continue
            labels = {o["label"]: o["id"] for o in q.get("options") or []}
            chosen = [labels[x] for x in given[q["id"]] if isinstance(x, str) and x in labels]
            typed = [x if isinstance(x, str) else json.dumps(x, ensure_ascii=False)
                     for x in given[q["id"]] if not (isinstance(x, str) and x in labels)]
            out.append({"question": q["id"], "options": chosen, "text": "\n".join(typed) if typed else None})
        return out

    def response(self, m):
        method, owner = self.pending.pop(("c", m.get("id")), (None, None))
        if method == "thread/name/set":
            return self.skip("the driver answers the naming tool")
        if "error" in m:
            self.starts = [s for s in self.starts if s[0] != m.get("id")]  # that request starts no turn
            err = m["error"] or {}
            # It belongs where the request was sent, whatever has finished or changed since.
            return self.emit(f"error:{self.seq}", "error", "failed", "The harness refused a request", err.get("message", ""),
                             {"request": method, "code": err.get("code")}, f"error response to {method}", err, owner=owner)
        result = m.get("result") or {}
        if method == "model/list":
            self.models = [x.get("id") for x in result.get("data") or []]
        if method == "collaborationMode/list":
            self.modes = [x.get("mode") for x in result.get("data") or []]
        if method in ("turn/start", "turn/steer"):
            # The next message answers a question asked in a message once Codex takes it.
            self.close_message_questions("done", "Answered by the next message")
        if method in ("model/list", "collaborationMode/list") and self.session:
            return self.thread_settings(f"response to {method}", {}, result)
        if method in ("thread/start", "thread/resume") and isinstance(result.get("thread"), dict):
            self.use_thread(result["thread"].get("id"))
            return self.thread_settings(f"response to {method}", result, result)
        self.skip(f"response to {method}")

    def close_message_questions(self, state, text):
        """A question answered by the person's next message: that message answers it, or a new
        session leaves it unanswered. It stays in the session and turn it was asked in."""
        for item, ev in list(self.open.items()):
            if ev["type"] == "question" and ev["body"].get("answer_via") == "message":
                self.emit(item, "question", state, ev["title"], text, ev["body"],
                          "(none: closed by the driver)", None, owner=(ev["session"], ev["turn"]))

    def use_thread(self, thread_id):
        """A second thread replaces the first as this chat's session. Codex sends nothing to say the
        first is over, so the driver ends its session item."""
        if self.session and thread_id != self.session:
            self.close_message_questions("cancelled", "Not answered: a new session started")
            self.end_session(self.session, "a new thread was started")
            self.settings = {}
            self.starts = [s for s in self.starts if s[2] != self.session]  # a turn the old thread was asked to start
            # A session the chat goes back to runs again, though its settings may be unchanged.
            self.sessions.pop(f"session:{thread_id}", None)
        self.session = thread_id

    def thread_settings(self, native_kind, src, native):
        """Codex states a thread's settings in three places, under different names: the response to
        thread/start, thread/started, and thread/settings/updated. The driver merges them."""
        sandbox = src.get("sandboxPolicy") or src.get("sandbox")
        thread = src.get("thread") if isinstance(src.get("thread"), dict) else src
        if "name" in thread:  # a thread's name is the session's title, null for none (D-177)
            self.settings["title"] = thread["name"]
        for key, value in {
            "version": thread.get("cliVersion"),
            "model": src.get("model"),
            "effort": src.get("effort") or src.get("reasoningEffort"),
            "approval_policy": next(iter(src["approvalPolicy"])) if isinstance(src.get("approvalPolicy"), dict) else src.get("approvalPolicy"),
            "sandbox": sandbox.get("type") if isinstance(sandbox, dict) else sandbox,
            "mode": (src.get("collaborationMode") or {}).get("mode"),
        }.items():
            if value is not None:
                self.settings[key] = value
        g = self.settings.get
        before = len(self.events)
        self.session_item(self.session, [
            self.setting("model", "Model", g("model"), self.models),
            self.setting("effort", "Reasoning effort", g("effort")),
            self.setting("mode", "Mode", g("mode"), self.modes),
            self.setting("approval_policy", "Approval policy", g("approval_policy"), approve=True),
            self.setting("sandbox", "Sandbox", g("sandbox"), approve=True),
        ], native_kind, native, actions=[{"id": "compact", "label": "Compact the conversation"}], version=g("version"),
            title=g("title"), context=g("context"))
        if len(self.events) == before:
            self.skip(f"{native_kind}, nothing new for the session item")

    # -- other

    def plan(self, method, m, p):
        entries = [{"text": e.get("step"), "state": {"pending": "pending", "inProgress": "running", "completed": "done"}.get(e.get("status"), e.get("status"))}
                   for e in p.get("plan") or []]
        text = "\n".join(f"[{'x' if e['state'] == 'done' else ' '}] {e['text']}" for e in entries)
        done = entries and all(e["state"] == "done" for e in entries)
        self.emit(f"plan:{p.get('turnId')}", "plan", "done" if done else "running", "Plan", text,
                  {"text": p.get("explanation"), "entries": entries}, method, p)

    def compacted(self, method, m, p):
        self.emit(f"compaction:{self.seq}", "notice", "done", "Conversation compacted", "", {"kind": "compaction"}, method, p)

    def rerouted(self, method, m, p):
        self.emit(f"model:{self.seq}", "notice", "done", "Model changed", f"{p.get('fromModel')} to {p.get('toModel')}",
                  {"kind": "model_changed", "reason": p.get("reason")}, method, p)

    def warning(self, method, m, p):
        self.emit(f"warning:{self.seq}", "notice", "done", "Warning", p.get("message", ""), {"kind": "warning"}, method, p)

    def error_notification(self, method, m, p):
        err = p.get("error") or {}
        self.emit(f"error:{self.seq}", "error", "failed", "Error", err.get("message", ""),
                  {"will_retry": p.get("willRetry")}, method, p)


# ---------------------------------------------------------------------------- Claude


def command(name, description=None, hint=None):
    """A slash command as a session item lists it: always a name and a hint, the hint empty when the
    command takes nothing (D-045). Claude Code's init message names a command and nothing more."""
    return {"name": name, "description": description, "hint": hint or ""}


def answered(questions, answers):
    """The answer a question item records, from Claude Code's `answers`, which maps each question's
    text to the label chosen, or to several labels joined by ", " when several may be chosen (D-059).
    A label becomes the id of the option the item offered; anything that matches no label is text."""
    out = []
    for q in questions:
        given = answers.get(q["text"])
        if given is None:
            continue
        ids = {o["label"]: o["id"] for o in q.get("options") or []}
        if isinstance(given, list):
            parts = [str(x) for x in given]
        elif str(given) in ids or not q.get("multiple"):
            parts = [str(given)]
        else:
            parts = str(given).split(", ")
        options = [ids[x] for x in parts if x in ids]
        rest = [x for x in parts if x not in ids]
        out.append({"question": q["id"], "options": options, "text": ", ".join(rest) if rest else None})
    return out


def file_change(result, path=None):
    """One file an edit changed, as a unified diff built from Claude Code's `structuredPatch`. A new file
    comes with no hunks and its whole content, which becomes one hunk of added lines."""
    hunks = result.get("structuredPatch") or []
    if not hunks and result.get("type") == "create" and result.get("content"):
        lines = str(result["content"]).split("\n")
        if lines[-1] == "":
            lines.pop()
        hunks = [{"oldStart": 0, "oldLines": 0, "newStart": 1, "newLines": len(lines), "lines": ["+" + x for x in lines]}]
    diff = "".join(
        f"@@ -{h.get('oldStart')},{h.get('oldLines')} +{h.get('newStart')},{h.get('newLines')} @@\n"
        + "".join(f"{x}\n" for x in h.get("lines") or [])
        for h in hunks
    )
    change = {"create": "add", "update": "update"}.get(result.get("type"))
    return {"path": result.get("filePath") or path, "diff": diff, "change": change}


class Claude(Translator):
    harness = "claude"
    TOOL_KINDS = {
        "Bash": "command", "Edit": "edit", "Write": "edit", "NotebookEdit": "edit", "Read": "read",
        "Grep": "search", "Glob": "search", "ToolSearch": "search", "WebSearch": "search",
        "WebFetch": "fetch", "Agent": "subagent", "Task": "subagent",
    }
    NOT_TOOLS = {"AskUserQuestion", "ExitPlanMode"}
    TODO_STATES = {"pending": "pending", "in_progress": "running", "completed": "done"}

    @classmethod
    def _todo_entries(cls, inp):
        """Reads a `TodoWrite` input into `plan` entries, or returns None when the shape is unknown."""
        if not isinstance(inp, dict):
            return None
        todos = inp.get("todos")
        if not isinstance(todos, list):
            return None
        entries = []
        for item in todos:
            if not isinstance(item, dict):
                return None
            text = item.get("content")
            status = item.get("status")
            state = cls.TODO_STATES.get(status) if isinstance(status, str) else None
            if not isinstance(text, str) or state is None:
                return None
            entries.append({"text": text, "state": state})
        return entries
    NOT_SENT_SYSTEM = {"thinking_tokens", "background_tasks_changed", "vcs_state_changed",
                       "code_change_published", "commands_changed", "hook_started", "hook_response"}

    def __init__(self):
        super().__init__()
        self.prompted = False  # a user prompt has been sent since the last result
        self.turn_n = 0
        self.rate_limit_n = 0
        self.tools: dict[str, dict] = {}  # tool_use id -> last body
        self.todo_rev: dict[str, int] = {}  # completed to-do plan counts per base key in the current turn
        self.approvals: dict[str, str] = {}  # tool name -> open approval item, for answers with no id
        self.approval_ids: dict[str, str] = {}  # the callback's request id -> open approval item
        self.settings: dict = {}
        self.commands: list = []
        self.title = None  # the session's title, once Claude Code has given one (D-177)
        self.title_session = self.pending_reset = None
        self.context_used = None  # live context tokens (D-197)
        self.context_size = None  # current model's context window (D-197)
        self.context_windows: dict[str, int] = {}  # model id -> contextWindow
        self.models = None  # model names, once the client has asked for them
        self.version = None  # Claude Code's version, from its init message
        self.session_key = None  # the session the session item is for, once Claude Code has named it

    def feed(self, rec):
        m, via, out = rec["msg"], rec.get("via"), rec["dir"] == "out"
        if via == "note":
            return self.skip("recorder note")
        if via == "prompt":
            self.prompted = True
            content = (m.get("message") or {}).get("content")
            if isinstance(content, str) and content.startswith("/"):
                self.control("(slash command, as a message)", content.split()[0])
            if m.get("priority"):
                self.control("(message during a turn)", "a user message with priority")
            return self.skip("client: user message" + (" (steer)" if m.get("priority") else ""))
        if via == "call":
            if "error" in m:
                return self.skip("client library: query() threw at the end of a failed turn")
            method = m.get("method")
            if out:
                if method == "query":
                    resumed = "resume" in (m.get("options") or {})
                    self.control("(resume a session)" if resumed else "new_session",
                                 "query() with resume" if resumed else "query()")
                    if not resumed:
                        # Claude Code sends nothing to say the earlier session is over.
                        if self.session_key:
                            self.end_session(self.session_key, "a new session was started")
                        self.clear_session()
                elif method == "setPermissionMode":
                    self.control("set permission mode", "setPermissionMode()")
                elif method in ("interrupt", "abort"):
                    self.control("interrupt", f"{method}()")
                elif method == "setModel":
                    self.control("set model", "setModel()")
            elif method in ("supportedCommands", "supportedModels") and "response" in m:
                # The client asked, which it can do before any prompt is sent.
                r = m["response"]
                r = {"commands": r} if method == "supportedCommands" else {"models": r} if method == "supportedModels" else r
                if isinstance(r.get("commands"), list):
                    self.commands = [command(c.get("name"), c.get("description"), c.get("argumentHint")) for c in r["commands"]]
                if isinstance(r.get("models"), list):
                    self.models = [x.get("value") for x in r["models"]]
                if r.get("current_permission_mode"):
                    self.settings["permission_mode"] = r["current_permission_mode"]
                return self.announce(f"result of {method}()", m)
            return self.skip(f"client: {method}()" if out else f"result of {method}()")
        if via == "callback":
            return self.permission_answer(m) if out else self.permission_request(m)
        t, st = m.get("type"), m.get("subtype")
        if t == "conversation_reset":
            if not self.session or m.get("session_id") != self.session:
                return self.skip("another session's reset")
            if self.turn is not None:
                self.pending_reset = m
                return
            return self.reset_session(m)
        if t == "system":
            return self.system(st, m)
        if t == "assistant":
            return self.assistant(m)
        if t == "user":
            return self.user(m)
        if t == "result":
            return self.result(st, m)
        if t == "rate_limit_event":
            return self.rate_limit(m)
        if t in ("stream_event", "tool_progress", "command_lifecycle"):
            return self.skip({"stream_event": "partial text (stream_event)"}.get(t, t))
        self.unknown(f"{t}/{st}" if st else str(t))

    # -- turns

    def reset_session(self, m):
        item = f"session:{self.session_key}"
        prev = self.open.get(item)
        if prev is not None:
            self.emit(item, "session", "done", "Session ended", prev["text"], prev["body"], "conversation_reset", m)
        self.clear_session()

    def clear_session(self):
        self.session = self.session_key = self.version = self.title = None
        self.title_session = self.pending_reset = None
        self.context_used = self.context_size = None
        self.settings, self.commands = {}, []

    def announce(self, native_kind, native):
        """Send the session item, or an edit of it. A session item carries the session's id and Claude
        Code's version (D-030), and Claude Code states both only in its init message, at the start of
        the first turn. What the client learns before then is kept, and goes out with that message."""
        if self.session is None or self.version is None:
            return self.skip(f"{native_kind}, before Claude Code has named the session")
        g = self.settings.get
        before = len(self.events)
        if self.session_key is None:
            self.session_key = self.session
        context = {"used": self.context_used, "size": self.context_size} if self.context_used is not None and self.context_size is not None else None
        self.session_item(self.session_key, [
            self.setting("model", "Model", g("model"), self.models),
            self.setting("permission_mode", "Permission mode", g("permission_mode"), approve=True),
        ], native_kind, native, commands=self.commands, version=self.version, title=self.title, context=context)
        if len(self.events) == before:
            self.skip(f"{native_kind}, nothing new for the session item")

    def init(self, m):
        """Claude Code repeats this at the start of every turn. It is the only place the model, the
        permission mode and the names of the slash commands are stated."""
        if self.pending_reset and m.get("session_id") and m["session_id"] != self.session:
            self.close_open_items("the conversation was reset")
            item = f"turn:{self.turn}"
            if item in self.open:
                self.emit(item, "turn", "cancelled", "Interrupted", "", self.open[item]["body"],
                          "(none: closed by the driver)", None)
            self.todo_rev.clear()
            self.turn = None
            self.reset_session(self.pending_reset)
        self.session = m.get("session_id")
        if self.title_session is not None and self.title_session != self.session:
            self.title = None
        self.title_session = self.session
        self.version = m.get("claude_code_version") or self.version
        prev_model = self.settings.get("model")
        next_model = m.get("model")
        if next_model != prev_model:
            self.context_size = self.context_windows.get(next_model) if isinstance(next_model, str) else None
        self.settings.update({"model": next_model, "permission_mode": m.get("permissionMode")})
        if not self.commands:  # the init message has names only; keep fuller entries the client asked for
            self.commands = [command(n) for n in m.get("slash_commands") or []]
        self.announce("system / init", m)

    def start_turn(self, m, native_kind="system / init"):
        self.turn_n += 1
        self.session = m.get("session_id")
        # Named after the message that opens it, so a turn of a resumed session never takes the
        # id of a turn from before the driver restarted.
        self.turn = f"{self.session}:{m.get('uuid') or self.turn_n}"
        by = "user" if self.prompted else "agent"
        self.prompted = False
        self.emit(f"turn:{self.turn}", "turn", "running", "Working", body={"started_by": by},
                  native_kind=native_kind, native=m)

    def result(self, st, m):
        if self.session and m.get("session_id") and m["session_id"] != self.session:
            return self.skip("another session's result")
        ok = st == "success" and not m.get("is_error")
        interrupted = st == "error_during_execution"
        self.close_open_items(f"the turn ended with result {st}")
        if self.turn is None:  # a failure before any turn began
            self.turn_n += 1
            self.session = m.get("session_id")
            self.turn = f"{self.session}:{m.get('uuid') or self.turn_n}"
        state = "done" if ok else "cancelled" if interrupted else "failed"
        title = {"done": "Finished", "cancelled": "Interrupted", "failed": "Failed"}[state]
        usage = m.get("usage") or {}
        started = self.open.get(f"turn:{self.turn}", {}).get("body", {}).get("started_by", "user")
        body = {"started_by": started, "duration_ms": m.get("duration_ms"),
                "usage": {"input_tokens": usage.get("input_tokens"), "output_tokens": usage.get("output_tokens")}}
        text = "" if ok else clip("; ".join(map(str, m.get("errors") or [])) or str(m.get("result") or ""))
        # Announce updated context before closing the turn so the core folds it into any held
        # mid-turn edit and flushes a single session edit when the turn closes (D-197).
        iterations = usage.get("iterations")
        if isinstance(iterations, list) and iterations:
            iter_used = _claude_context_tokens(iterations[-1])
            if iter_used is not None:
                self.context_used = iter_used
        model_usage = m.get("modelUsage")
        if isinstance(model_usage, dict):
            for model, entry in model_usage.items():
                if isinstance(entry, dict):
                    w = _pos_int(entry.get("contextWindow"))
                    if w is not None:
                        self.context_windows[model] = w
            cur_model = self.settings.get("model")
            if isinstance(cur_model, str) and cur_model in self.context_windows:
                self.context_size = self.context_windows[cur_model]
            elif len(model_usage) == 1:
                only = next(iter(model_usage.values()))
                if isinstance(only, dict):
                    w = _pos_int(only.get("contextWindow"))
                    if w is not None:
                        self.context_size = w
        if self.context_used is not None and self.context_size is not None:
            self.announce(f"result / {st}", m)
        self.emit(f"turn:{self.turn}", "turn", state, title, text, body, f"result / {st}", m)
        self.todo_rev.clear()
        self.turn = None
        if self.pending_reset is not None:
            self.reset_session(self.pending_reset)

    # -- content

    def ensure_turn(self, m):
        if self.turn is None:  # messages that arrive after a result, from background work
            self.start_turn({"session_id": m.get("session_id"), "uuid": m.get("uuid")},
                            "(none: a message arrived outside a turn)")

    def assistant(self, m):
        self.ensure_turn(m)
        parent = m.get("parent_tool_use_id")
        for n, b in enumerate((m.get("message") or {}).get("content") or []):
            bt = b.get("type")
            if bt == "text":
                body = {"parent": parent} if parent else {}  # a subagent's message names the item it belongs to
                self.emit(f"{m.get('uuid')}:{n}", "message", "done", "Message", b.get("text"), body, "assistant [text]", m)
            elif bt == "thinking":
                if not (b.get("thinking") or "").strip():
                    self.skip("thinking block with no text")
                    continue
                self.emit(f"{m.get('uuid')}:{n}", "reasoning", "done", "Thinking", b.get("thinking"), {}, "assistant [thinking]", m)
            elif bt == "tool_use":
                name, inp = b.get("name"), b.get("input") or {}
                if name in self.NOT_TOOLS:
                    # A question or a plan, dressed as a tool call. It becomes one item, when the
                    # request arrives through the permission callback, not a tool call as well.
                    self.tools[b.get("id")] = {"kind": "internal", "name": name}
                    self.skip(f"tool call that is really a question or a plan ({name})")
                    continue
                if name == "TodoWrite":
                    entries = self._todo_entries(inp)
                    if entries is not None:
                        self.tools[b.get("id")] = {"kind": "internal", "name": name}
                        done = bool(entries) and all(e["state"] == "done" for e in entries)
                        text = "\n".join(f"[{'x' if e['state'] == 'done' else ' '}] {e['text']}" for e in entries)
                        base = f"todo:{self.turn}:{parent}" if parent else f"todo:{self.turn}"
                        rev = self.todo_rev.get(base, 0)
                        item = base if rev == 0 else f"{base}:{rev}"
                        self.emit(item, "plan", "done" if done else "running", "Plan", text, {"entries": entries},
                                  "assistant [tool_use: TodoWrite]", m)
                        if done:
                            self.todo_rev[base] = rev + 1
                        continue
                kind = "mcp" if str(name).startswith("mcp__") else self.TOOL_KINDS.get(name, "other")
                body = {"kind": kind, "name": name}
                if kind == "command":
                    body["command"] = inp.get("command")
                elif kind in ("edit", "read"):
                    body["path"] = inp.get("file_path")
                elif kind == "search":
                    body["query"] = inp.get("query") or inp.get("pattern")
                else:
                    body["input"] = clip_native(inp)
                text = body.get("command") or body.get("path") or body.get("query") or inp.get("description") or name
                self.tools[b.get("id")] = body
                self.emit(b.get("id"), "tool", "running", self.tool_title(kind, "running"), text, body, f"assistant [tool_use: {name}]", m)
            else:
                self.unknown(f"assistant block [{bt}]")
        msg = m.get("message") or {}
        if not parent and msg.get("model") != "<synthetic>":
            used = _claude_context_tokens(msg.get("usage"))
            if used is not None:
                self.context_used = used
                if self.context_size is not None:
                    self.announce("assistant", m)

    @staticmethod
    def tool_title(kind, state):
        verbs = {"command": ("Running a command", "Ran a command"), "edit": ("Editing a file", "Edited a file"),
                 "read": ("Reading a file", "Read a file"), "search": ("Searching", "Searched"), "fetch": ("Fetching", "Fetched"),
                 "mcp": ("Using a tool", "Used a tool"), "subagent": ("Starting a subagent", "Started a subagent"),
                 "other": ("Using a tool", "Used a tool")}[kind]
        return verbs[0] if state == "running" else verbs[1] if state == "done" else f"{verbs[0]}: {state}"

    def user(self, m):
        content = (m.get("message") or {}).get("content")
        if isinstance(content, str) and content.startswith("<local-command-stdout>"):
            self.ensure_turn(m)
            text = content.replace("<local-command-stdout>", "").replace("</local-command-stdout>", "").strip()
            return self.emit(f"command-output:{m.get('uuid')}", "notice", "done", "Command output", text,
                             {"kind": "command_output"}, "user [local command output]", m)
        if isinstance(content, str) and content.startswith("This session is being continued from a previous conversation"):
            return self.skip("the compaction summary, which is for the model")
        if not isinstance(content, list):
            return self.skip("echo of the user's message")
        for b in content:
            if b.get("type") != "tool_result":
                self.skip("echo of the user's message")
                continue
            tid = b.get("tool_use_id")
            body = dict(self.tools.get(tid) or {"kind": "other", "name": "?"})
            if body.get("kind") == "internal":
                self.skip(f"result of a tool call that is really a question or a plan ({body.get('name')})")
                continue
            c = b.get("content")
            out = c if isinstance(c, str) else "\n".join(x.get("text", "") for x in c or [] if isinstance(x, dict))
            prev = self.open.get(tid)
            state = "failed" if b.get("is_error") else "done"
            if prev is None and tid in self.tools:
                continue  # already closed, for example declined
            body["output"] = clip(out, 2000)
            result = m.get("tool_use_result")
            if isinstance(result, dict) and body.get("kind") == "edit" and result.get("structuredPatch") is not None:
                body["changes"] = [file_change(result, body.get("path"))]
            text = (prev or {}).get("text", "")
            self.emit(tid, "tool", state, self.tool_title(body.get("kind", "other"), state), text, body,
                      "user [tool_result]", m)

    # -- approvals and questions

    def permission_request(self, m):
        tool, inp, opts = m.get("toolName"), m.get("input") or {}, m.get("options") or {}
        # The SDK names each request in its options; the driver names one that came without, or with an
        # empty name (top level).
        given = opts.get("requestId")
        opts = {**opts, "requestId": m.get("requestId") if given in (None, "") else given}
        subject = opts.get("toolUseID")
        if tool == "AskUserQuestion":
            qs = [{"id": f"q{n}", "header": q.get("header"), "text": q.get("question"), "multiple": bool(q.get("multiSelect")),
                   "allow_text": True,
                   "options": [{"id": f"o{k}", "label": o.get("label"), "description": o.get("description")} for k, o in enumerate(q.get("options") or [])]}
                  for n, q in enumerate(inp.get("questions") or [])]
            item = f"question:{opts.get('requestId')}"
            self.approvals[tool] = item
            self.approval_ids[opts.get("requestId")] = item
            return self.emit(item, "question", "waiting", "Question", qs[0]["text"] if qs else "",
                             {"answer_via": "request", "subject": subject, "questions": qs}, "canUseTool [AskUserQuestion]", m)
        if tool == "ExitPlanMode" and inp.get("plan"):
            self.emit(f"plan:{subject}", "plan", "done", "Plan", inp.get("plan"), {"text": inp.get("plan")}, "canUseTool [ExitPlanMode]", m)
        suggestions = opts.get("suggestions") or []
        choices = [{"id": "c0", "label": "Allow once", "effect": "allow"}]
        for n, s in enumerate(suggestions):
            label = suggestion_label(s)
            if label is None or any(c["label"] == label for c in choices):
                continue
            choices.append({"id": f"c{n + 1}", "label": label, "effect": "allow"})
        choices.append({"id": f"c{len(suggestions) + 1}", "label": "Deny", "effect": "deny"})
        item = f"approval:{opts.get('requestId')}"
        self.approvals[tool] = item
        self.approval_ids[opts.get("requestId")] = item
        text = inp.get("command") or inp.get("file_path") or opts.get("description") or tool
        what = "plan" if tool == "ExitPlanMode" else "action"
        self.emit(item, "approval", "waiting", f"Allow this {what}?", text, {"subject": subject, "choices": choices},
                  f"canUseTool [{tool}]", m)

    def permission_answer(self, m):
        # A reply names its request when the driver recorded it; recordings name only the tool.
        item = self.approval_ids.pop(m["requestId"], None) if m.get("requestId") else None
        if item is None:
            item = self.approvals.pop(m.get("toolName"), None)
        elif self.approvals.get(m.get("toolName")) == item:
            del self.approvals[m.get("toolName")]
        prev = self.open.get(item) if item else None
        if prev is None:
            return self.skip("client: permission result")
        res = m.get("result") or {}
        if prev["type"] == "question":
            answers = (res.get("updatedInput") or {}).get("answers") or {}
            return self.emit(item, "question", "done", prev["title"], "Answered",
                             {**prev["body"], "answer": answered(prev["body"]["questions"], answers)},
                             "permission result for AskUserQuestion", m)
        allow = res.get("behavior") == "allow"
        # The choice the person made, when the driver recorded it, so a standing approval is not
        # shown as a one-off; otherwise allow once, or deny.
        chosen = m.get("choice") or ("c0" if allow else prev["body"]["choices"][-1]["id"])
        label = next((c["label"] for c in prev["body"]["choices"] if c["id"] == chosen), "Allow once" if allow else "Deny")
        self.emit(item, "approval", "done" if allow else "declined", prev["title"], "Answered: " + label,
                  {**prev["body"], "answer": {"choice": chosen}}, "permission result", m)
        if not allow and prev["body"].get("subject") in self.open:
            tool_ev = self.open[prev["body"]["subject"]]
            self.emit(tool_ev["item"], "tool", "declined", self.tool_title(tool_ev["body"].get("kind", "other"), "declined"),
                      tool_ev["text"], tool_ev["body"], "(none: closed by the driver)", {"reason": "the approval was denied"})

    # -- system messages

    def system(self, st, m):
        if st == "init":
            self.init(m)
            if self.turn is None:
                return self.start_turn(m)
            return
        if st in self.NOT_SENT_SYSTEM:
            return self.skip(f"system / {st}")
        if st == "session_title_changed":  # D-177; one before the init goes out with it
            if self.session and m.get("session_id") and m["session_id"] != self.session:
                return self.skip("another session's title")
            self.title_session = m.get("session_id") or self.session
            self.title = (m["title"].strip() or None) if isinstance(m.get("title"), str) else None
            return self.announce("system / session_title_changed", m)
        if st == "status":
            status = m.get("status")
            if status == "compacting":
                self.ensure_turn(m)
                return self.emit(f"compaction:{m.get('uuid')}", "notice", "running", "Compacting the conversation", "",
                                 {"kind": "compaction"}, "system / status", m)
            if m.get("permissionMode") and self.session:
                self.settings["permission_mode"] = m["permissionMode"]
                return self.announce("system / status", m)
            return self.skip("system / status")
        if st == "compact_boundary":
            self.ensure_turn(m)
            closed = False
            for item, ev in list(self.open.items()):
                if ev["type"] == "notice" and ev["body"].get("kind") == "compaction":
                    self.emit(item, "notice", "done", "Conversation compacted", "", ev["body"], "system / compact_boundary", m)
                    closed = True
                    break
            if not closed:
                self.emit(f"compaction:{m.get('uuid')}", "notice", "done", "Conversation compacted", "", {"kind": "compaction"},
                          "system / compact_boundary", m)
            post = _non_neg_int((m.get("compact_metadata") or {}).get("post_tokens"))
            if post is not None:
                self.context_used = post
                if self.context_size is not None:
                    self.announce("system / compact_boundary", m)
            return
        if st == "api_retry":
            self.ensure_turn(m)
            return self.emit(f"retry:{m.get('uuid')}", "notice", "done", "Retrying", "", {"kind": "retry"},
                             "system / api_retry", m)
        if st in ("task_started", "task_progress", "task_updated", "task_notification"):
            self.ensure_turn(m)
            item = f"task:{m.get('task_id')}"
            prev = self.open.get(item, {})
            body = dict(prev.get("body") or {})
            body.update({k: v for k, v in {
                "kind": "subagent" if m.get("subagent_type") else body.get("kind") or m.get("task_type") or "background",
                "subject": m.get("tool_use_id") or body.get("subject"),
                "description": m.get("description") or body.get("description"),
            }.items() if v is not None})
            state = "running"
            if st == "task_notification":
                state = {"completed": "done", "failed": "failed", "stopped": "cancelled", "killed": "cancelled"}.get(m.get("status"), "done")
            title = {"running": "Background task", "done": "Background task finished", "failed": "Background task failed",
                     "cancelled": "Background task stopped"}[state]
            text = m.get("summary") or body.get("description") or ""
            return self.emit(item, "task", state, title, text, body, f"system / {st}", m)
        self.unknown(f"system / {st}")

    RATE_LIMIT_WINDOWS = {
        "five_hour": "5-hour",
        "seven_day": "weekly",
        "seven_day_opus": "weekly Opus",
        "seven_day_sonnet": "weekly Sonnet",
        "seven_day_overage_included": "weekly",
        "overage": "overage",
    }

    MAX_RESET_MS = 253_402_300_800_000  # 10000-01-01T00:00:00Z (exclusive)

    @staticmethod
    def _safe_float(raw):
        if isinstance(raw, bool) or not isinstance(raw, (int, float)):
            return None
        try:
            val = float(raw)
        except (OverflowError, TypeError, ValueError):
            return None
        return val if math.isfinite(val) else None

    @classmethod
    def _format_reset_utc(cls, raw):
        val = cls._safe_float(raw)
        if val is None or val <= 0:
            return None
        ms_float = val if val > 1e12 else val * 1000.0
        if not math.isfinite(ms_float) or ms_float < 0 or ms_float >= cls.MAX_RESET_MS:
            return None
        whole_sec = math.trunc(ms_float) // 1000
        try:
            dt = datetime.datetime.fromtimestamp(whole_sec, datetime.timezone.utc)
        except (OverflowError, OSError, ValueError):
            return None
        return f"{dt.year:04d}-{dt.month:02d}-{dt.day:02d} {dt.hour:02d}:{dt.minute:02d} UTC"

    def rate_limit(self, m):
        """Surface rejected or warning rate_limit_event notifications as plain warning notices (#371)."""
        info = m.get("rate_limit_info") if isinstance(m.get("rate_limit_info"), dict) else {}
        status = info.get("status")
        if status not in ("rejected", "allowed_warning"):
            return self.skip("rate_limit_event")
        self.ensure_turn(m)
        raw_type = info.get("rateLimitType").strip() if isinstance(info.get("rateLimitType"), str) and info.get("rateLimitType").strip() else None
        label = self.RATE_LIMIT_WINDOWS.get(raw_type, raw_type) if raw_type is not None else None
        reset = self._format_reset_utc(info.get("resetsAt"))
        util = self._safe_float(info.get("utilization"))
        if util is not None and 0.0 <= util <= 1.0:
            scaled = util * 100.0
            whole = math.floor(scaled)
            pct = whole + (1 if (scaled - whole) >= 0.5 else 0)
        else:
            pct = None
        rejected = status == "rejected"
        title = "Usage limit reached" if rejected else "Approaching usage limit"
        cap = (label[0].upper() + label[1:]) if label else None
        if rejected:
            text = f"{cap} usage limit reached." if cap else "Usage limit reached."
        elif pct is not None:
            text = f"{cap} usage limit at {pct}%." if cap else f"Usage limit at {pct}%."
        else:
            text = f"Approaching {label} usage limit." if label else "Approaching usage limit."
        if reset is not None:
            text += f" Resets {reset}."
        body = {"kind": "warning"}
        if raw_type is not None:
            body["reason"] = raw_type
        raw_uuid = m.get("uuid") if isinstance(m.get("uuid"), str) and m.get("uuid") else None
        if raw_uuid is not None:
            item_id = f"rate-limit:{raw_uuid}"
        else:
            self.rate_limit_n += 1
            item_id = f"rate-limit:{self.turn}:{self.rate_limit_n}"
        self.emit(item_id, "notice", "done", title, text, body, "rate_limit_event", m)


# ---------------------------------------------------------------------------- ACP


def changed_lines(old, new):
    """A file an ACP agent changed, as a unified diff of one hunk with no context: the lines between
    the longest common start and end of the old text and the new. ACP sends the whole old and new
    text. This is simple enough to give the same diff in every driver."""
    a = [] if old is None else old.split("\n")
    b = new.split("\n")
    start = 0
    while start < len(a) and start < len(b) and a[start] == b[start]:
        start += 1
    end = 0
    while end < len(a) - start and end < len(b) - start and a[-1 - end] == b[-1 - end]:
        end += 1
    gone, added = a[start:len(a) - end], b[start:len(b) - end]
    if not gone and not added:
        return ""
    # A hunk that removes or adds nothing names the line before it, as unified diffs do.
    old_at = start + 1 if gone else start
    new_at = start + 1 if added else start
    return (f"@@ -{old_at},{len(gone)} +{new_at},{len(added)} @@\n"
            + "".join(f"-{x}\n" for x in gone) + "".join(f"+{x}\n" for x in added))


class Acp(Translator):
    """An agent that speaks the Agent Client Protocol, as its client sees it: OpenCode's `opencode acp`.

    What only ACP brings:

    - A turn is the client's `session/prompt` request, and ends with the reply to it. ACP gives a turn
      no id, so the driver names it after the session and that request's id. The driver's request ids
      must therefore never repeat within a session, across a restart too.
    - The agent streams its words and its thinking in chunks. An item is sent whole, never as the text
      so far (D-012): the chunks of one message become one `message` or `reasoning` item, sent once
      something else arrives or the turn ends. Its native message is the list of the chunks' payloads.
    - A `session/load` makes the agent replay the whole conversation before it replies. The chat
      already holds it, so nothing in the replay is sent again.
    """

    harness = "acp"  # until the agent names itself; the driver's own name for it when it never does
    CHUNKS = {"agent_message_chunk": ("message", "Message"), "agent_thought_chunk": ("reasoning", "Thinking")}
    TOOL_KINDS = {"execute": "command", "edit": "edit", "delete": "edit", "move": "edit", "read": "read",
                  "search": "search", "fetch": "fetch"}
    TOOL_STATES = {"pending": "running", "in_progress": "running", "completed": "done", "failed": "failed"}
    STOPS = {"end_turn": "done", "cancelled": "cancelled", "max_tokens": "failed", "max_turn_requests": "failed",
             "refusal": "failed"}

    def __init__(self):
        super().__init__()
        self.version = None  # the agent's version, from its reply to `initialize`
        self.pending: dict = {}  # ("c" or "s", request id) -> what was asked
        self.loading = None  # the session being replayed by `session/load`, until the reply
        self.buffer = None  # the message or thinking being streamed: kind, id, texts, payloads
        self.tools: dict[str, dict] = {}  # tool call id -> what the agent has said about it, merged
        self.declined: set = set()  # tool calls whose permission was refused
        self.cancelled = False  # the client asked to cancel the turn
        self.config: list = []  # the session's configuration options, as the agent last stated them
        self.commands: list = []
        self.title = None  # the session's title, as the agent last stated it (D-177)
        self.context = None  # how full the context window is, from `usage_update` (D-197)
        self.streamed: dict[str, dict] = {}  # message or thinking id -> its chunks so far
        self.last_tool: dict[str, dict] = {}  # tool call id -> the last event sent for it
        self.n = collections.Counter()  # how many items a turn has made with no id of the agent's
        self.todos: list = []  # Cursor's to-do list in this turn, as it last stood
        self.turn_request = None  # the id of the `session/prompt` that started the turn
        # `session/prompt` requests sent during the turn that the agent has not answered, in order.
        # Antigravity takes one into the running turn and answers the one before it with `end_turn`
        # at once: that reply hands the turn to the next of these (D-213).
        self.later_requests = []

    def forget_turn(self):
        """What only a turn needs. A session that is resumed needs none of it."""
        self.streamed, self.tools, self.last_tool = {}, {}, {}
        self.n.clear()
        self.declined.clear()
        # A request the agent made in the turn can no longer be answered.
        self.pending = {k: v for k, v in self.pending.items() if k[0] != "s"}
        self.todos = []
        self.turn, self.turn_request, self.cancelled = None, None, False
        self.later_requests = []

    # -- the wire

    def feed(self, rec):
        m, out = rec["msg"], rec["dir"] == "out"
        if "_recorder" in m:
            self.flush()
            if "new one started" in m["_recorder"]:
                self.harness_stopped()
            return
        method = m.get("method")
        if method == "session/update" and not out:
            return self.update(m.get("params") or {})
        self.flush()  # anything else ends a message being streamed
        if out:
            if method:
                return self.client_request(m, method, m.get("params") or {})
            return self.client_answer(m)
        if method:
            return self.agent_request(m, method, m.get("params") or {})
        return self.response(m)

    def flush(self):
        """The message or thinking being streamed is complete: send it as one item."""
        b, self.buffer = self.buffer, None
        if b is None:
            return
        type_, title = self.CHUNKS[b["kind"]]
        self.emit(b["item"], type_, "done", title, "".join(b["texts"]), {}, f"session/update [{b['kind']}]",
                  b["payloads"], owner=b["owner"])

    def harness_stopped(self):
        """The agent process ended. Nothing it was doing will report again, so the driver closes the
        open items and the turn."""
        self.close_open_items("the agent process ended")
        turn_item = f"turn:{self.turn}"
        if turn_item in self.open:
            prev = self.open[turn_item]
            self.emit(turn_item, "turn", "cancelled", "Interrupted", "The agent stopped before the turn finished.",
                      prev["body"], native_kind="(none: closed by the driver)", native={"reason": "the agent process ended"})
        self.pending.clear()
        self.loading = None
        self.forget_turn()

    # -- what the client sends

    def client_request(self, m, method, p):
        rid = m.get("id")
        if "id" in m:
            self.pending[("c", rid)] = (method, p, (self.session, self.turn))
        if method == "session/prompt" and self.turn is not None:
            # ACP v1 has no message during a turn, and OpenCode refuses one. Antigravity takes it and
            # hands the turn over to it. Until the agent answers, the turn stays the first's.
            self.later_requests.append(rid)
            self.control("(message during a turn)", "session/prompt")
            return self.skip("client: session/prompt during a turn")
        if method == "session/prompt":
            self.turn, self.turn_request = f"{p.get('sessionId')}:{rid}", rid
            self.cancelled = False
            self.emit(f"turn:{self.turn}", "turn", "running", "Working", body={"started_by": "user"},
                      native_kind="(none: ACP says nothing when a turn starts)")
            return self.skip("client: session/prompt")
        if method == "_session/steering":
            # OpenCode's extension: the message joins the running turn, and nothing echoes it.
            self.control("(message during a turn)", "_session/steering")
            return self.skip("client: _session/steering")
        if method == "session/cancel":
            self.cancelled = True
            self.control("interrupt", "session/cancel")
        elif method == "session/new":
            self.control("new_session", "session/new")
        elif method in ("session/load", "session/resume"):
            self.control("(resume a session)", method)
            if method == "session/load":
                self.loading = p.get("sessionId")
        elif method == "session/set_config_option":
            self.control(f"set {p.get('configId')}", method)
        self.skip(f"client: {method}")

    def client_answer(self, m):
        """The client answered a request from the agent."""
        req = self.pending.pop(("s", m.get("id")), None)
        prev = self.open.get(req["item"]) if req else None
        if prev is None:
            return self.skip("client: response")
        result = m.get("result") or {}
        if prev["type"] == "approval":
            outcome = result.get("outcome") or {}
            if outcome.get("outcome") != "selected":
                return self.emit(req["item"], "approval", "cancelled", prev["title"], "Not answered: the turn was cancelled",
                                 prev["body"], "response to session/request_permission", result)
            chosen = next((c for c, o in req["native_choices"].items() if o == outcome.get("optionId")), None)
            choice = next((c for c in prev["body"]["choices"] if c["id"] == chosen), None)
            effect = choice["effect"] if choice else "deny"
            if effect == "deny":
                self.declined.add(prev["body"].get("subject"))
            label = choice["label"] if choice else str(outcome.get("optionId"))
            return self.emit(req["item"], "approval", "done" if effect == "allow" else "declined", prev["title"],
                             f"Answered: {label}", {**prev["body"], "answer": {"choice": chosen}},
                             "response to session/request_permission", result)
        action = result.get("action")
        if action != "accept":
            state = "declined" if action == "decline" else "cancelled"
            return self.emit(req["item"], "question", state, prev["title"], "Not answered", prev["body"],
                             "response to elicitation/create", result)
        answers = []
        content = result.get("content") or {}
        for q in prev["body"]["questions"]:
            if q["id"] not in content and req["custom"].get(q["id"]) not in content:
                continue
            given = content.get(q["id"], [])
            given = given if isinstance(given, list) else [given]
            labels = {o["value"]: o["id"] for o in req["values"].get(q["id"], [])}
            chosen = [labels[x] for x in given if isinstance(x, str) and x in labels]
            typed = [x if isinstance(x, str) else json.dumps(x) for x in given if not (isinstance(x, str) and x in labels)]
            own = content.get(req["custom"].get(q["id"]))  # the answer of one's own, in its own field
            if isinstance(own, str) and own:
                typed.append(own)
            answers.append({"question": q["id"], "options": chosen, "text": "\n".join(typed) if typed else None})
        self.emit(req["item"], "question", "done", prev["title"], "Answered", {**prev["body"], "answer": answers},
                  "response to elicitation/create", result)

    # -- what the agent sends

    def update(self, p):
        u = p.get("update") or {}
        kind = u.get("sessionUpdate")
        native_kind = f"session/update [{kind}]"
        if kind in self.CHUNKS:
            if self.loading is not None:
                return self.skip("the conversation replayed by session/load")
            content = u.get("content") or {}
            if content.get("type") != "text":
                return self.unknown(f"{native_kind} with {content.get('type')} content")
            item = u.get("messageId")
            b = self.buffer
            if item is None:
                # ACP lets an agent leave the id out. Chunks with none belong to the message being
                # streamed, if it has none either; otherwise they start a new one.
                if b is not None and b["kind"] == kind and b["item"].startswith(f"{self.turn}:{kind}:"):
                    item = b["item"]
                else:
                    self.n[self.turn] += 1
                    item = f"{self.turn}:{kind}:{self.n[self.turn]}"
            if b is None or b["kind"] != kind or b["item"] != item:
                self.flush()
                # A message that goes on after something else came between its chunks is sent again
                # whole, as an edit of the item already sent.
                b = self.streamed.get(item)
                if b is None or b["kind"] != kind:
                    b = {"kind": kind, "item": item, "texts": [], "payloads": [], "owner": (self.session, self.turn)}
                self.buffer = self.streamed[item] = b
            b["texts"].append(content.get("text") or "")
            b["payloads"].append(p)
            return
        self.flush()
        if kind == "user_message_chunk":
            return self.skip("echo of the user's message, or its replay by session/load")
        if kind in ("tool_call", "tool_call_update"):
            if self.loading is not None:
                return self.skip("the conversation replayed by session/load")
            return self.tool(u, native_kind, p)
        if kind == "plan":
            if self.loading is not None:
                return self.skip("the conversation replayed by session/load")
            return self.plan(u.get("entries") or [], native_kind, p)
        if kind == "available_commands_update":
            self.commands = [command(c.get("name"), c.get("description"), (c.get("input") or {}).get("hint"))
                             for c in u.get("availableCommands") or []]
            return self.announce(native_kind, p)
        if kind == "config_option_update":
            self.config = u.get("configOptions") or []
            return self.announce(native_kind, p)
        if kind == "session_info_update" and "title" in u:
            # The session's title, or null to clear it (D-177). Goose sends one with no title too.
            if p.get("sessionId") != self.session:
                return self.skip(f"{native_kind}, for another session")
            self.title = u["title"] if isinstance(u["title"], str) else None
            return self.announce(native_kind, p)
        if kind == "usage_update":
            if p.get("sessionId") != self.session:
                return self.skip(f"{native_kind}, for another session")
            used, size = _non_neg_int(u.get("used")), _pos_int(u.get("size"))
            if used is not None and size is not None:
                self.context = {"used": used, "size": size}
                return self.announce(native_kind, p)
            return self.skip(native_kind)
        if kind == "session_info_update":
            # Goose's run, with no title.
            return self.skip(native_kind)
        self.unknown(native_kind)

    def tool(self, u, native_kind, p):
        tid = u.get("toolCallId")
        t = self.tools.setdefault(tid, {})
        t.update({k: v for k, v in u.items() if k not in ("sessionUpdate", "toolCallId") and v is not None})
        if (self.harness == "opencode" and t.get("name") == "question") or (
            self.harness == "antigravity-acp-server" and t.get("name") == "ask_question"
        ):
            # OpenCode's `question` and Antigravity's `ask_question` ask through a form, which
            # becomes the one question item (rule 4).
            return self.skip(f"tool call that is really a question ({t.get('name')})")
        if self.harness == "cursor" and (t.get("rawInput") or {}).get("_toolName") == "updateTodos":
            # Cursor's to-do tool: its list comes in `cursor/update_todos`, which becomes the plan (rule 4).
            return self.skip("tool call that is really a plan (updateTodos)")
        acp_kind = t.get("kind") or "other"
        kind = self.TOOL_KINDS.get(acp_kind, "other")
        state = self.TOOL_STATES.get(t.get("status") or "pending", "running")
        if state == "failed" and f"{p.get('sessionId')}:{tid}" in self.declined:
            state = "declined"
        elif state == "failed" and self.cancelled:
            state = "cancelled"
        raw = t.get("rawInput") if isinstance(t.get("rawInput"), dict) else {}
        texts = [c["content"].get("text") or "" for c in t.get("content") or []
                 if c.get("type") == "content" and (c.get("content") or {}).get("type") == "text"]
        output = "\n".join(texts) if texts else None
        path = next((x.get("path") for x in t.get("locations") or [] if x.get("path")), None)
        body = {"kind": kind, "name": t.get("name") or acp_kind}
        if kind == "command":
            # ACP gives a command no field of its own. OpenCode puts it in `rawInput.command`,
            # Antigravity in `rawInput.CommandLine`; until one is there, the tool call's title stands in.
            body.update(command=raw.get("command") or raw.get("CommandLine"), cwd=raw.get("cwd"), output=output)
            text = body["command"] or t.get("title")
            # Nor an exit code. OpenCode puts one in `rawOutput.metadata.exit`, Cursor in `rawOutput.exitCode`,
            # Goose in `rawOutput.exit_code`.
            ro = t.get("rawOutput") if isinstance(t.get("rawOutput"), dict) else {}
            code = next((c for c in ((ro.get("metadata") or {}).get("exit") if isinstance(ro.get("metadata"), dict) else None,
                                     ro.get("exitCode"), ro.get("exit_code")) if isinstance(c, int) and not isinstance(c, bool)), None)
            body["exit_code"] = code
            if state == "done" and code not in (None, 0):
                state = "failed"
            streams = [ro[k] for k in ("stdout", "stderr") if isinstance(ro.get(k), str) and ro[k]]
            if output is None and streams:
                body["output"] = "\n".join(streams)  # Cursor sends a command's output only there
        elif kind == "edit":
            changes = [{"path": c.get("path"), "change": "add" if c.get("oldText") is None else "update",
                        "diff": changed_lines(c.get("oldText"), c.get("newText") or "")}
                       for c in t.get("content") or [] if c.get("type") == "diff"]
            body.update(path=path, changes=changes, output=output)
            text = ", ".join(c["path"] for c in changes) or path or t.get("title")
        elif kind == "read":
            body.update(path=path, output=output)
            text = path or t.get("title")
        elif kind == "search":
            body.update(query=raw.get("pattern") or raw.get("query"), output=output)
            text = body["query"] or t.get("title")
        else:
            body.update({"input": t["rawInput"]} if "rawInput" in t else {}, output=output)
            text = t.get("title")
        title = Claude.tool_title(kind, state)
        last = self.last_tool.get(tid)
        if last is not None and (last["state"], last["title"], last["text"], last["body"]) == (state, title, text, body):
            return self.skip(f"{native_kind}, nothing new for the tool item")
        # A tool call's id is the agent's own for one session; the item is named after both.
        self.last_tool[tid] = self.emit(f"{p.get('sessionId')}:{tid}", "tool", state, title, text, body, native_kind, p)

    def agent_request(self, m, method, p):
        rid = m.get("id")
        if method == "session/request_permission":
            call = p.get("toolCall") or {}
            subject = call.get("toolCallId")
            choices, native_choices = [], {}
            for n, o in enumerate(p.get("options") or []):
                effect = "allow" if str(o.get("kind")).startswith("allow") else "deny"
                choices.append({"id": f"c{n}", "label": o.get("name"), "effect": effect})
                native_choices[f"c{n}"] = o.get("optionId")
            subject = f"{p.get('sessionId')}:{subject}" if subject else None  # the tool item
            item = self.fresh("approval", subject or f"{self.turn}:{rid}", rid)
            raw = call.get("rawInput") if isinstance(call.get("rawInput"), dict) else {}
            self.pending[("s", rid)] = {"item": item, "native_choices": native_choices}
            what = {"execute": "command", "edit": "edit", "delete": "edit", "move": "edit"}.get(call.get("kind"), "action")
            return self.emit(item, "approval", "waiting", f"Allow this {what}?",
                             raw.get("command") or raw.get("CommandLine") or call.get("title") or "",
                             {"subject": subject, "choices": choices}, f"{method} (request)", p)
        if method == "elicitation/create" and p.get("mode") == "form":
            schema = p.get("requestedSchema") or {}
            props = schema.get("properties") or {}
            qs, values = [], {}
            # OpenCode adds `<name>_custom`, and Antigravity adds `<name>_other`, beside a question
            # with choices: a free-text answer to that question, not a second question.
            suffixes = ("_custom", "_other") if self.harness == "antigravity-acp-server" else ("_custom",)
            custom = {}
            for n in props:
                for suffix in suffixes:
                    if n.endswith(suffix) and n[: -len(suffix)] in props:
                        custom[n[: -len(suffix)]] = n
                        break
            # In the order of their names: ACP's official Rust types keep a form's fields in a sorted map.
            for name, f in sorted(props.items()):
                if name in custom.values():
                    continue
                many = f.get("type") == "array"
                src = (f.get("items") or {}) if many else f
                offered = src.get("oneOf") or src.get("anyOf") or [{"const": v, "title": v} for v in src.get("enum") or []]
                values[name] = [{"id": f"o{k}", "value": o.get("const")} for k, o in enumerate(offered)]
                qs.append({"id": name, "header": f.get("title"), "text": f.get("description") or f.get("title") or name,
                           "multiple": many, "allow_text": not offered or name in custom,
                           "options": [{"id": f"o{k}", "label": o.get("title") or o.get("const"),
                                        "description": o.get("description")} for k, o in enumerate(offered)]})
            subject = f"{p.get('sessionId')}:{p['toolCallId']}" if p.get("toolCallId") else None  # the tool item
            item = self.fresh("question", subject or f"{self.turn}:{rid}", rid)
            self.pending[("s", rid)] = {"item": item, "values": values, "custom": custom}
            return self.emit(item, "question", "waiting", "Question", qs[0]["text"] if qs else p.get("message") or "",
                             {"answer_via": "request", "subject": subject, "questions": qs}, f"{method} (request)", p)
        if method == "cursor/update_todos":
            return self.update_todos(method, p)
        self.unknown(f"{method} (request)")

    def fresh(self, kind, named, rid):
        """The item id for a request of `kind`, an approval or a question, named after `named`, its
        tool call. The agent may ask again for the same call, while the first waits or after: each
        request is an item of its own. The first is `{kind}:{named}`. A later one is named after the
        request alone, `{kind}+{key}`, with any `%` and `:` in the key written `%25` and `%3A`: it
        holds no `:`, so it is no first, and no tool call's item, always `{session}:{tool call}`. No
        item id already used is taken again. As `Translator::fresh` in the ACP crate."""
        taken = {e["item"] for e in self.events}
        first = f"{kind}:{named}"
        if first not in taken:
            return first
        key = json.dumps(rid, ensure_ascii=False, separators=(",", ":"))
        key = key.replace("%", "%25").replace(":", "%3A")
        names = (f"{kind}+{key}{f'+{n}' if n else ''}" for n in itertools.count())
        return next(name for name in names if name not in taken)

    def update_todos(self, method, p):
        """Cursor's to-do list, which it sends instead of ACP's plan. `merge` updates the entries it names
        by id and adds new ones; otherwise the list replaces the last."""
        given = [t for t in p.get("todos") or [] if isinstance(t, dict)]
        if p.get("merge"):
            ids = {t.get("id"): t for t in given}
            merged = [ids.pop(t.get("id"), t) for t in self.todos]
            self.todos = merged + [t for t in given if t.get("id") in ids]
        else:
            self.todos = given
        self.plan(self.todos, f"{method} (request)", p)

    def plan(self, given, native_kind, p):
        """The turn's plan item, from ACP's plan entries or Cursor's to-dos: both have a `content` and a
        `status`."""
        entries = [{"text": e.get("content"), "state": {"pending": "pending", "in_progress": "running",
                    "completed": "done"}.get(e.get("status"), "pending")} for e in given if isinstance(e, dict)]
        done = bool(entries) and all(e["state"] == "done" for e in entries)
        text = "\n".join(f"[{'x' if e['state'] == 'done' else ' '}] {e['text']}" for e in entries)
        self.emit(f"plan:{self.turn}", "plan", "done" if done else "running", "Plan", text,
                  {"entries": entries}, native_kind, p)

    def response(self, m):
        method, p, owner = self.pending.pop(("c", m.get("id")), (None, {}, (None, None)))
        if "error" in m:
            err = m["error"] or {}
            if method == "session/load":
                self.loading = None
            ev = self.emit(f"error:{owner[0]}:{m.get('id')}", "error", "failed", "The agent refused a request",
                           err.get("message", ""), {"request": method, "code": err.get("code")},
                           f"error response to {method}", err, owner=owner)
            self.later_requests = [r for r in self.later_requests if r != m.get("id")]
            if method == "session/prompt" and m.get("id") == self.turn_request:
                self.end_turn("failed", err.get("message", ""), {}, f"error response to {method}", err)
            return ev
        result = m.get("result") or {}
        if method == "initialize":
            info = result.get("agentInfo") or {}
            self.version = info.get("version")
            if info.get("name"):
                self.harness = str(info["name"]).lower().replace(" ", "-")
            return self.skip(f"response to {method}")
        if method in ("session/new", "session/load", "session/resume"):
            if method == "session/load":
                self.loading = None
            self.use_session(result.get("sessionId") or p.get("sessionId"))
            if "configOptions" in result:
                self.config = result.get("configOptions") or []
            return self.announce(f"response to {method}", result)
        if method == "session/set_config_option":
            self.config = result.get("configOptions") or self.config
            # The session item goes again even if nothing changed: it shows the setting as it stands.
            self.sessions.pop(f"session:{self.session}", None)
            return self.announce(f"response to {method}", result)
        if method == "session/prompt" and m.get("id") != self.turn_request:
            self.later_requests = [r for r in self.later_requests if r != m.get("id")]
            return self.skip("response to a session/prompt sent during a turn")
        if method == "session/prompt" and self.later_requests and result.get("stopReason") == "end_turn":
            # The agent took a prompt sent during the turn: the turn goes on, as that prompt's.
            self.turn_request = self.later_requests.pop(0)
            return self.skip("response to a session/prompt that handed its turn to a later one")
        if method == "session/prompt":
            stop = result.get("stopReason")
            state = self.STOPS.get(stop, "failed")
            text = "" if state in ("done", "cancelled") else f"The turn stopped: {stop}"
            return self.end_turn(state, text, result.get("usage") or {}, f"response to {method}", result)
        self.skip(f"response to {method}")

    def end_turn(self, state, text, usage, native_kind, native):
        self.close_open_items(f"the turn ended: {state}")
        title = {"done": "Finished", "cancelled": "Interrupted", "failed": "Failed"}[state]
        body = {"started_by": "user"}
        if usage:
            body["usage"] = {"input_tokens": usage.get("inputTokens"), "output_tokens": usage.get("outputTokens")}
        self.emit(f"turn:{self.turn}", "turn", state, title, text, body, native_kind, native)
        self.forget_turn()

    # -- the session

    def use_session(self, sid):
        """A chat's session is replaced, or resumed. ACP says nothing when a session is over, so the
        driver ends the earlier session's item."""
        if self.session and sid != self.session:
            self.end_session(self.session, "another session was started")
            self.sessions.pop(f"session:{sid}", None)
            self.sessions.pop(f"session:{self.session}", None)
            self.config, self.commands, self.title, self.context = [], [], None, None
        self.session = sid

    def announce(self, native_kind, native):
        """The session item: the agent's version, its configuration options and its commands."""
        if self.session is None:
            return self.skip(f"{native_kind}, before there is a session")
        settings = []
        for o in self.config:
            flat = []
            for x in o.get("options") or []:
                flat += x.get("options") if isinstance(x.get("options"), list) else [x]  # options in groups
            value = o.get("currentValue")
            option_labels = {
                x["value"]: x["name"]
                for x in flat
                if isinstance(x.get("value"), str)
                and isinstance(x.get("name"), str)
                and x["name"]
                and x["name"] != x["value"]
            }
            settings.append(self.setting(o.get("id"), o.get("name"), value if isinstance(value, str) else None,
                                         [x.get("value") for x in flat] if flat else None,
                                         approve=o.get("category") == "mode",
                                         option_labels=option_labels or None))
        before = len(self.events)
        self.session_item(self.session, settings, native_kind, native, commands=self.commands,
                          version=self.version or "", title=self.title, context=self.context)
        if len(self.events) == before:
            self.skip(f"{native_kind}, nothing new for the session item")


# ---------------------------------------------------------------------------- Hermes


class Hermes(Translator):
    """Hermes hands a platform formatted text, not tool events. So most of what it sends can only
    become a message or a notice. Approvals and questions are the exception.

    A session is the other exception, and only if the plugin asks. Hermes will say which model a
    chat uses, and list the models and the commands, when the plugin calls for them. It reports a
    session being replaced through a plugin hook. Everything else about a session is text.

    The native message of an event is the whole line the plugin recorded: the call Hermes made on
    the adapter, the plugin hook it called, or what the plugin itself sent or asked (D-059)."""

    harness = "hermes"
    # Hermes reports no version to a plugin; the connector supplies it (D-044). This is the release
    # the recordings were made with, commit 40d1e95f.
    VERSION = "0.23.2"
    NOT_SENT = {"send_typing", "stop_typing", "connect", "disconnect", "get_chat_info", "format_tool_preview",
                "format_tool_event", "send_final_ledgered", "send_exec_approval", "render_message_event"}
    # A line Hermes writes about a tool it is running, or a heartbeat during a long turn. There is no
    # structured form of either. Hermes shows them in the chat as its own running commentary, so they
    # are remarks: messages in the commentary phase, which alert nobody (D-078).
    TOOL_LINE = ("💻", "🔍", "🔎", "⚙️", "🐍", "📄", "🌐", "🧠", "✏️", "📝", "⏳")
    # What Hermes says for itself that a person should know: a warning. Its answer to a slash command
    # is that command's output, whatever its first character.
    WARNINGS = ("📬", "↪", "⚠️ Your message was interrupted", "⏸")
    # Plugin hooks that say nothing a platform call does not already say, or nothing the model needs.
    HOOKS_NOT_SENT = {
        "pre_command": "names a slash command that is about to run",
        "on_session_end": "the end of a turn, which on_processing_complete also reports",
        "on_session_finalize": "the old session is being closed; on_session_reset follows",
        "on_session_open": "a session was opened",
        "agent_loop_stopped": "a turn was interrupted, which on_processing_complete also reports",
        "pre_approval_request": "an approval is about to be asked, which the prompt also says",
        "post_approval_response": "an approval was answered, which the outcome message also says",
    }
    # What a person can type to answer Hermes's request to confirm one of their own commands, in the
    # order of the options the question offers.
    CONFIRM = ("/approve", "/always", "/cancel")
    CONFIRM_LABELS = ("Approve once", "Always approve", "Cancel")
    # The same answers, as the plugin hands them to Hermes's own call for them (D-146).
    CONFIRM_CHOICES = ("once", "always", "cancel")
    # What a person can type to answer an approval Hermes sent as text, in the order of its choices.
    TEXT_CHOICES = [("Allow once", "allow", "/approve"), ("Allow for this session", "allow", "/approve session"),
                    ("Always allow", "allow", "/approve always"), ("Deny", "deny", "/deny")]
    EFFORTS = ("none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra")

    def __init__(self, version=VERSION):
        super().__init__()
        self.version = version
        self.msg = None  # the line being translated, which every event it makes carries as its native message
        self.sent: dict[str, dict] = {}  # Hermes's id for a message it sent -> the event it became
        self.last_send = None
        self.approval = None  # the open approval item, if any
        self.natives: dict[str, list] = {}  # approval item -> Hermes's value for each of its choices
        self.question = None  # the open question item, if any
        self.confirm = None  # the open request to confirm a slash command, if any
        self.final_next = False
        self.key = None  # the chat and sender of the turn in progress, or of the last call
        self.turn_command = None  # the slash command that started the turn in progress, if one did
        self.generation: dict[str, int] = {}  # chat and sender -> how many sessions they have had
        self.settings: dict[str, dict] = {}  # session name -> setting id -> the setting
        self.hermes_ids: dict[str, str] = {}  # Hermes's own session id -> chat and sender
        self.commands: list[dict] = []  # Hermes's command list, if the plugin asked for it
        self.typed: dict[str, tuple] = {}  # message id of a typed command -> the control it was counted as
        self.typed_words: dict[str, str] = {}  # message id of a typed command -> the command
        self.confirm_command = None  # the command the open confirmation is about
        self.confirm_commands: dict[str, str] = {}  # request to confirm a command -> the command
        self.confirm_answered: dict[str, str | None] = {}  # request to confirm a command, answered -> its session
        self.reset_by_hook = False
        self.turn_key: dict[str, str] = {}  # turn -> the chat and sender whose session it runs in, oldest first
        self.questions: dict[str, str | None] = {}  # question item -> the chat and sender it asks, if known

    def emit(self, item, type_, state, title, text="", body=None, native_kind="", native=None, owner=None):
        """The native message's kind is what the line is: the method Hermes called on the adapter, the
        plugin hook it called, the call the plugin made, or the plugin's own "inbound" or "press"."""
        if not native_kind.startswith("(none"):
            native_kind = self.line_kind
        return super().emit(item, type_, state, title, text, body, native_kind, native, owner)

    def feed(self, rec):
        m, via = rec["msg"], rec.get("via")
        self.msg = m
        self.line_kind = str(m.get("hook") if via == "plugin_hook" else m.get("method") if via in ("hook", "call") else via)
        if via == "note":
            return self.skip("recorder note")
        if via == "inbound":
            return self.inbound(m)
        if via == "press":
            return self.press(m)
        if via == "plugin_hook":
            return self.plugin_hook(m)
        method = m.get("method")
        if via == "call":
            return self.asked(method, m) if rec["dir"] == "in" else self.ask(method, m)
        if via == "result":
            if method in ("send", "_send_exec_approval_prompt") and self.last_send is not None:
                mid = (m.get("result") or {}).get("message_id")
                if mid:
                    self.sent[mid] = self.last_send
            return self.skip(f"result of {method}")
        p = m.get("params") or {}
        if method in self.NOT_SENT:
            if method == "send_final_ledgered":
                self.final_next = True
            return self.skip(method)
        handler = {
            "on_processing_start": self.turn_start, "on_processing_complete": self.turn_end, "send": self.send,
            "edit_message": self.edit, "send_clarify": self.clarify, "_send_exec_approval_prompt": self.approval_card,
            "send_slash_confirm": self.confirm_card, "send_model_picker": self.model_picker,
        }.get(method)
        if handler is None:
            return self.unknown(str(method))
        handler(method, p)

    # -- what people send

    def typed_control(self, word, args):
        """Which control a typed slash command is. Hermes has no other way to give one."""
        first = args[0] if args else ""
        if word == "/stop":
            return "interrupt", "/stop, as a message"
        if word in ("/new", "/reset"):
            return "new_session", f"{word}, as a message"
        if word == "/model" and first and not first.startswith("-"):
            return "set model", "/model reset, as a message" if first == "reset" else "/model <id>, as a message"
        if word == "/reasoning" and first in self.EFFORTS:
            return "set reasoning", "/reasoning <level>, as a message"
        # The next three change what the agent may do without asking.
        if word == "/yolo":
            return "set (permission) yolo", "/yolo, as a message"
        if word == "/approvals" and first:
            return "set (permission) approvals", "/approvals <mode>, as a message"
        if word in ("/memory", "/skills") and first in ("approval", "mode") and len(args) > 1:
            return "set (permission) write approval", f"{word} approval <on|off>, as a message"
        return "(slash command, as a message)", word

    @staticmethod
    def reply_to_question(question, text):
        """What a typed answer to a question records (D-059): the option it names, by its number or
        its label, or else the text as typed."""
        options = question.get("options") or []
        chosen = next((o for o in options if o["label"] == text), None)
        if chosen is None and text.isascii() and text.isdigit() and 1 <= int(text) <= len(options):
            chosen = options[int(text) - 1]
        if chosen is not None:
            return {"question": question["id"], "options": [chosen["id"]]}
        return {"question": question["id"], "options": [], "text": text}

    def inbound(self, m):
        text = str(m.get("text") or "").strip()
        word, *args = text.split() or [""]
        confirming = bool(self.confirm and self.confirm in self.open and word in self.CONFIRM)
        if confirming:
            self.control("(confirm a command, typed)", word)
        elif word in ("/approve", "/deny"):
            # "/approve session" and "/approve always" leave a standing approval behind.
            scope = f" {args[0]}" if word == "/approve" and args and args[0] in ("session", "always") else ""
            self.control("(answer an approval, typed)", word + scope)
        elif word.startswith("/"):
            self.typed[m.get("message_id")] = self.typed_control(word, args)
            self.typed_words[m.get("message_id")] = word
            self.control(*self.typed[m.get("message_id")])
        if confirming:
            return self.skip("client: answer to a command confirmation, as a slash command")
        if self.approval and word in ("/approve", "/deny"):
            return self.skip("client: answer to an approval, as a slash command")
        # Hermes takes a message as the answer to a question of the sender's own session, and never a
        # slash command, which leaves the question waiting.
        item = None if word.startswith("/") else self.question_for(m.get("chat"), m.get("user"))
        if item is not None:
            return self.answered(item, text, "inbound message, taken as the answer", m)
        self.skip("client: slash command" if word.startswith("/") else "client: chat message")

    def question_for(self, chat, user):
        """The latest open question a message from `user` in `chat` answers."""
        for item in reversed(list(self.questions)):
            key = self.questions[item]
            if item in self.open and (key is None or key.endswith(f":{chat}:{user}")):
                return item
        return None

    def answered(self, item, text, native_kind, native):
        prev = self.open[item]
        q = prev["body"]["questions"][0]
        self.emit(item, "question", "done", prev["title"], "Answered",
                  {**prev["body"], "answer": [self.reply_to_question(q, text)]}, native_kind, native,
                  owner=(prev["session"], prev["turn"]))
        self.questions.pop(item, None)
        if self.question == item:
            self.question = None

    def press(self, m):
        """An answer the plugin handed Hermes directly, which Hermes took: a press on an approval
        card, by its request id, the answer to a question, by its id, or to a request to confirm a
        command, by its id, with what Hermes said to it (D-146)."""
        if "pick_model" in m:
            self.control("set model", "on_model_selected(), from the model picker")
            return self.skip("client: a pick from the model picker")
        if m.get("confirm_id") is not None:
            return self.confirmed(m)
        if m.get("clarify_id") is not None:
            item = f"question:{m['clarify_id']}"
            if item not in self.open:
                return self.skip("client: answer to a question no longer open")
            return self.answered(item, str(m.get("text") or ""), "answer to a question", m)
        item = f"approval:{m['request_id']}" if m.get("request_id") else self.approval
        prev = self.open.get(item) if item else None
        if prev is None:
            return self.skip("client: button press")
        natives = self.natives.get(item) or []
        chosen = next((c for c, n in zip(prev["body"]["choices"], natives) if n == m.get("choice")), None)
        allow = bool(chosen and chosen["effect"] == "allow")
        self.emit(item, "approval", "done" if allow else "declined", prev["title"],
                  "Answered: " + (chosen["label"] if chosen else str(m.get("choice"))),
                  {**prev["body"], "answer": {"choice": chosen["id"] if chosen else None}}, "button press", m,
                  owner=(prev["session"], prev["turn"]))
        if self.approval == item:
            self.approval = None

    def confirmed(self, m):
        """Hermes took the answer to its request to confirm a command, given through its own call for it,
        which names the confirmation by its id: the question is answered. Once the command finishes,
        Hermes hands its reply back instead of sending it (`said`): the command's output, in the
        command's session and outside any turn, as the answer started none."""
        item = f"confirm:{m['confirm_id']}"
        if "said" not in m:
            prev = self.open.get(item)
            if prev is None or m.get("choice") not in self.CONFIRM_CHOICES:
                return self.skip("client: answer to a command confirmation no longer open")
            q = prev["body"]["questions"][0]
            chosen = q["options"][self.CONFIRM_CHOICES.index(m["choice"])]
            self.emit(item, "question", "done", prev["title"], f"Answered: {chosen['label']}",
                      {**prev["body"], "answer": [{"question": q["id"], "options": [chosen["id"]]}]},
                      "answer to a command confirmation", m, owner=(prev["session"], prev["turn"]))
            self.confirm_answered[item] = prev["session"]
            if self.confirm == item:
                self.confirm = None
            return
        if item not in self.confirm_answered:
            return self.skip("client: reply to a command confirmation not answered")
        key = self.key_named(m.get("session_key")) or str(self.confirm_answered[item] or "").split("#")[0]
        if key:
            # Hermes gave no reply: nothing else shows the outcome, so a notice says so. Hermes says the same
            # when it ran nothing, having found the confirmation too old after all, so it never says it ran.
            said = str(m.get("said") or "") or f"Hermes gave no reply to {self.confirm_commands.get(item) or 'the command'}."
            # The reply is the command's session's, and what follows is still the latest turn's, which in a
            # group can be another sender's.
            latest, session, self.key = self.key, self.session, key
            try:
                self.command_reply(f"sent:{self.seq + 1}", said, self.confirm_commands.get(item), None, m, alone=True)
            finally:
                self.key = latest
                if latest != key:
                    self.session = session

    # -- sessions

    @staticmethod
    def key_of(src):
        return f"{src.get('chat_type')}:{src.get('chat_id')}:{src.get('user_id')}"

    @staticmethod
    def names_session(named, key):
        """Whether Hermes's name for a session, `named`, is the session of `key` (`key_of`), by the
        plugin's rule: a group's session is named after the chat and the sender,
        `agent:main:<platform>:group:<chat>:<sender>`, and a direct chat's after the chat alone,
        `agent:main:<platform>:dm:<chat>`."""
        named = str(named or "")
        if not named:
            return False
        if named.endswith(":" + key):
            return True
        kind, _, rest = key.partition(":")
        chat = rest.rpartition(":")[0]
        return kind == "dm" and bool(chat) and named.endswith(f":dm:{chat}")

    def name(self, key):
        """Hermes hands a platform no session id. The driver names a session after the chat and the
        sender, and counts when Hermes replaces it."""
        n = self.generation.setdefault(key, 1)
        return key if n == 1 else f"{key}#{n}"

    def session_changed(self, key, native_kind, native):
        """Send the session item of this chat and sender, if anything in it is new."""
        name = self.name(key)
        settings = list(self.settings.setdefault(name, {}).values())
        session, self.session = self.session, name
        self.session_item(name, settings, native_kind, native, commands=self.commands, version=self.version)
        self.session = session

    def put(self, key, id_, label, value, options=None, approve=False):
        known = self.settings.setdefault(self.name(key), {})
        if options is None and id_ in known:
            options = known[id_]["options"]  # keep the accepted values Hermes gave earlier
        known[id_] = self.setting(id_, label, value, options, approve)

    def session_replaced(self, key, native_kind, native):
        """Hermes ended this chat's session and started another. The session key stays the same."""
        name = self.name(key)
        prev = next((e for e in reversed(self.events) if e["item"] == f"session:{name}"), None)
        if prev is not None and prev["state"] == "running":
            turn, session, self.turn, self.session = self.turn, self.session, None, name
            self.emit(prev["item"], "session", "done", "Session ended", prev["text"], prev["body"], native_kind, native)
            self.turn, self.session = turn, session
        self.generation[key] = self.generation.get(key, 1) + 1
        self.session_changed(key, native_kind, native)
        if self.turn is not None and self.key == key:
            self.session = self.name(key)

    def plugin_hook(self, m):
        """Hooks a Hermes plugin may register beside its platform. None is called unless it does."""
        hook, p = m.get("hook"), m.get("params") or {}
        if hook == "on_session_start":
            # The first turn of a session. It names Hermes's session id and the model, and not the
            # chat: the driver takes it to belong to the turn in progress.
            if self.key is None:
                return self.skip("on_session_start with no turn in progress")
            self.hermes_ids[p.get("session_id")] = self.key
            self.put(self.key, "model", "Model", p.get("model"))
            self.session_changed(self.key, hook, m)
            return self.skip("on_session_start, kept for the session item")
        if hook == "on_session_reset":
            # It names the old and the new session id, and again not the chat.
            key = self.hermes_ids.get(p.get("old_session_id")) or self.key
            if key is None:
                return self.unknown("on_session_reset for a chat the driver cannot name")
            self.hermes_ids[p.get("new_session_id")] = key
            self.reset_by_hook = True
            return self.session_replaced(key, hook, m)
        if hook in self.HOOKS_NOT_SENT:
            return self.skip(f"plugin hook {hook}: {self.HOOKS_NOT_SENT[hook]}")
        self.unknown(f"plugin hook {hook}")

    def ask(self, method, m):
        """The plugin asked Hermes for something as data."""
        src = (m.get("params") or {}).get("source")
        if src:
            self.key = self.key_of(src)
        self.skip(f"client: {method}")

    def asked(self, method, m):
        if "error" in m:
            return self.skip(f"error result of {method}")
        result = m.get("result")
        if method == "hermes_cli.commands.COMMAND_REGISTRY":
            self.commands = [command(c.get("name"), c.get("description"), c.get("args_hint"))
                             for c in result or [] if c.get("gateway_available")]
            for key in self.generation:
                self.session_changed(key, method, m)
        elif method == "get_session_model_settings" and isinstance(result, dict):
            self.put(self.key, "model", "Model", result.get("model"))
            self.put(self.key, "provider", "Provider", result.get("provider"))
            self.session_changed(self.key, method, m)
        elif method == "list_session_model_picker_providers" and isinstance(result, list):
            self.model_options(self.key, result, method)
        elif method == "on_model_selected":
            # What the picker's callback returned: text for the chat. The new model is not in it as
            # a field; the driver asks for the model settings to learn it.
            item = f"sent:{self.seq + 1}"
            return self.emit(item, "notice", "done", "Command output", result, {"kind": "command_output"},
                             f"result of {method}", m)
        self.skip(f"result of {method}")

    def model_options(self, key, providers, native_kind):
        """The models Hermes will accept, as a list. It gives one only when asked."""
        current = next((p for p in providers if p.get("is_current")), None)
        options = [x for p in providers for x in p.get("models") or []]
        known = self.settings.setdefault(self.name(key), {})
        self.put(key, "model", "Model", (known.get("model") or {}).get("value"), options)
        if current:
            self.put(key, "provider", "Provider", current.get("slug"), [p.get("slug") for p in providers])
        self.session_changed(key, native_kind, self.msg)

    def model_picker(self, method, p):
        """The platform claimed a model picker, so Hermes hands over the models where it would
        otherwise send them as text. The list goes into the session item; nothing else is sent."""
        if self.key is not None:
            known = self.settings.setdefault(self.name(self.key), {})
            if p.get("current_model") and "model" not in known:
                self.put(self.key, "model", "Model", p.get("current_model"))
            self.model_options(self.key, p.get("providers") or [], method)
        self.last_send = None
        self.skip("send_model_picker: the models as a list, kept for the session item")

    # -- turns

    def turn_start(self, method, p):
        ev = p.get("event") or {}
        src = ev.get("source") or {}
        self.key = self.key_of(src)
        self.session = self.name(self.key)
        text = str(ev.get("text") or "").strip()
        self.turn_command = text.split()[0] if text.startswith("/") else None
        # Hermes tells a platform nothing about a session unless the plugin asks: no id, no model, no
        # list of commands. The driver names it after the chat and the sender.
        self.session_changed(self.key, "(none: made by the driver)", None)
        self.turn = ev.get("message_id")
        self.turn_key.pop(self.turn, None)
        self.turn_key[self.turn] = self.key
        # Hermes can report a turn complete and start it again a moment later. The same item id
        # means the second start simply replaces the first "done".
        self.emit(f"turn:{self.turn}", "turn", "running", "Working", body={"started_by": "user"},
                  native_kind=method, native=self.msg)

    def turn_end(self, method, p):
        """The end of the turn Hermes names by its message, or else of the latest turn. In a group
        Hermes keeps a session for each sender, so another sender's turn may still be running."""
        turn = p.get("message_id") if p.get("message_id") in self.turn_key else self.turn
        if turn is None:
            return self.skip("on_processing_complete with no turn open")
        latest = turn == self.turn
        others = [t for t in self.turn_key if t != turn and f"turn:{t}" in self.open]
        outcome = p.get("outcome")
        state = {"success": "done", "failure": "failed", "cancelled": "cancelled"}.get(outcome, "done")
        still = [i for i, e in self.open.items() if e["type"] not in ("turn", "task", "session") and e["turn"] not in others]
        if state != "done" or not still:
            self.close_open_items(f"the turn ended with outcome {outcome}", keep_turns=others)
        title = {"done": "Finished", "failed": "Failed", "cancelled": "Interrupted"}[state]
        session = self.session if latest else self.open.get(f"turn:{turn}", {}).get("session", self.name(self.turn_key[turn]))
        self.emit(f"turn:{turn}", "turn", state, title, body={"started_by": "user"}, native_kind=method,
                  native=self.msg, owner=(session, turn))
        if latest and others:
            # Another sender's turn is still running: what follows is its.
            self.turn, self.key = others[-1], self.turn_key[others[-1]]
            self.session = self.open[f"turn:{self.turn}"]["session"]

    def owner_of(self, turn):
        """The session and turn to give an event of `turn` when that turn is running and is not the
        latest, or else None: the latest turn's."""
        ev = self.open.get(f"turn:{turn}") if turn is not None and turn != self.turn else None
        return (ev["session"], turn) if ev is not None else None

    def turn_of_session(self, session_key):
        """The running turn of the Hermes session `session_key` (`names_session`), if one is running."""
        for turn, key in reversed(list(self.turn_key.items())):
            if self.names_session(session_key, key) and f"turn:{turn}" in self.open:
                return turn
        return None

    def key_named(self, session_key):
        """The chat and sender of the Hermes session `session_key`, of those this chat has had a turn or a
        session of, or None. In a group each sender has a session: the latest is not theirs."""
        known = [*reversed(list(self.turn_key.values())), *self.generation]
        return next((key for key in known if self.names_session(session_key, key)), None)

    # -- everything that arrives as text

    def command_reply(self, item, content, command, typed, p, alone=False):
        """Hermes's own answer to a slash command. What it says exists only as wording, so a setting
        the answer confirms is read from the words, and from the command that was typed. `alone`: in
        the session of the command outside any turn, and not the latest turn."""
        title = "Command output"
        if content.startswith("⛔"):
            # Hermes refused: the sender is not on its own list of admins for slash commands.
            title = "Not allowed"
            if typed and typed[0] != "(slash command, as a message)":
                self.controls[typed] -= 1
                if not self.controls[typed]:
                    del self.controls[typed]
                self.control("(slash command, refused)", command)
        elif content.startswith("✨"):
            # A new session. Without the plugin hook this message is the only sign of it.
            if not self.reset_by_hook:
                self.session_replaced(self.key, "send [reply to /new, read from its wording]", self.msg)
            self.reset_by_hook = False
        elif typed and typed[0].startswith("set "):
            words = content.split()
            if typed[0] == "set (permission) yolo" and "YOLO" in content:
                on = "**ON**" in content
                self.put(self.key, "yolo", "Skip approvals", "on" if on else "off", ["on", "off"], approve=True)
            elif typed[0] == "set (permission) approvals" and content.startswith("Approval mode:") and len(words) > 2:
                self.put(self.key, "approvals", "Approval mode", words[2], approve=True)
            elif typed[0] == "set reasoning" and "`" in content:
                self.put(self.key, "reasoning", "Reasoning effort", content.split("`")[1])
            elif typed[0] == "set (permission) write approval" and ".write_approval set to '" in content:
                what = content.split(".write_approval")[0].split()[-1]
                self.put(self.key, f"{what}_write_approval", f"Ask before writing {what}", content.split("'")[1],
                         ["on", "off"], approve=True)
            self.session_changed(self.key, f"send [reply to {command}, read from its wording]", self.msg)
        owner = (self.name(self.key), None) if alone else None
        self.last_send = self.emit(item, "notice", "done", title, content, {"kind": "command_output"},
                                   f"send [reply to {command}]", self.msg, owner=owner)

    def send(self, method, p):
        content = str(p.get("content") or "")
        meta = p.get("metadata") or {}
        item = f"sent:{self.seq + 1}"
        final, self.final_next = self.final_next, False
        if meta.get("is_approval_prompt") or content.startswith("⚠️ **Hermes wants"):
            self.approval = item
            self.natives[item] = [native for _, _, native in self.TEXT_CHOICES]
            choices = [{"id": f"c{n}", "label": label, "effect": effect}
                       for n, (label, effect, _) in enumerate(self.TEXT_CHOICES)]
            self.last_send = self.emit(item, "approval", "waiting", "Allow this command?", content,
                                       {"choices": choices}, "send [approval prompt as text]", self.msg)
            return
        if content.startswith(("✅ Command approved", "❌ Command denied", "⌛ Approval timed out")) and self.approval in self.open:
            prev = self.open[self.approval]
            state = "done" if content.startswith("✅") else "declined" if content.startswith("❌") else "cancelled"
            self.last_send = self.emit(self.approval, "approval", state, prev["title"], content, prev["body"],
                                       "send [approval outcome as text]", self.msg)
            self.approval = None
            return
        if content.startswith("❓") and self.question in self.open:
            self.last_send = None
            return self.skip("send: a question as text, already sent in structured form")
        if self.confirm in self.open:
            prev = self.open[self.confirm]
            if content == prev["text"]:
                self.last_send = prev
                return self.skip("send: a command confirmation as text, already sent in structured form")
            if self.turn_command in self.CONFIRM:
                # The answer to the confirmation. Hermes's reply is the command's own outcome.
                q = prev["body"]["questions"][0]
                chosen = q["options"][self.CONFIRM.index(self.turn_command)]
                self.emit(self.confirm, "question", "done", prev["title"], f"Answered: {chosen['label']}",
                          {**prev["body"], "answer": [{"question": q["id"], "options": [chosen["id"]]}]},
                          f"send [outcome of {self.confirm_command}, after {self.turn_command}]", self.msg)
                self.confirm, self.turn_command = None, self.confirm_command
        # Hermes marks its answer to a slash command as it marks an agent's final reply, and names the
        # command's message as the one it replies to. A command that runs the model was not recorded,
        # so its reply is not told apart here.
        typed = self.typed.get(p.get("reply_to"))
        if self.turn_command and (meta.get("notify") or final):
            return self.command_reply(item, content, self.turn_command, typed, p)
        if typed:
            return self.command_reply(item, content, self.typed_words[p.get("reply_to")], typed, p)
        if content.startswith(self.WARNINGS):
            self.last_send = self.emit(item, "notice", "done", "Notice", content, {"kind": "warning"},
                                       "send [a notice from Hermes]", self.msg)
            return
        phase = "final" if (final or meta.get("notify")) else "commentary"
        kind = "tool progress line" if content.startswith(self.TOOL_LINE) else f"{phase} text"
        # A message names the turn it replies to only as the message that started it, if at all.
        owner = self.owner_of(p.get("reply_to") or meta.get("reply_to_message_id"))
        self.last_send = self.emit(item, "message", "done", "Message", content, {"phase": phase}, f"send [{kind}]", self.msg,
                                   owner=owner)

    def edit(self, method, p):
        prev = self.sent.get(p.get("message_id"))
        if prev is None:
            return self.unknown("edit_message for a message that was not sent")
        self.emit(prev["item"], prev["type"], prev["state"], prev["title"], p.get("content"), prev["body"], method, self.msg)

    # -- the structured calls

    def clarify(self, method, p):
        qs = [{"id": "q0", "text": p.get("question"), "multiple": False, "allow_text": True,
               "options": [{"id": f"o{k}", "label": c} for k, c in enumerate(p.get("choices") or [])]}]
        self.question = f"question:{p.get('clarify_id')}"
        turn = self.turn_of_session(p.get("session_key"))
        self.questions[self.question] = self.turn_key.get(turn, self.key)
        self.emit(self.question, "question", "waiting", "Question", p.get("question"),
                  {"answer_via": "message", "questions": qs}, method, self.msg, owner=self.owner_of(turn))

    def approval_card(self, method, p):
        prompt = p.get("prompt") or {}
        actions = prompt.get("actions") or []
        self.approval = f"approval:{prompt.get('request_id')}"
        self.natives[self.approval] = [choice for _label, choice, _style in actions]
        choices = [{"id": f"c{n}", "label": label, "effect": "deny" if choice == "deny" else "allow"}
                   for n, (label, choice, _style) in enumerate(actions)]
        owner = self.owner_of(self.turn_of_session(prompt.get("session_key")))
        self.last_send = self.emit(self.approval, "approval", "waiting", "Allow this command?", prompt.get("command"),
                                   {"choices": choices}, method, self.msg, owner=owner)

    def confirm_card(self, method, p):
        """Hermes asks the person to confirm one of their own slash commands, such as /new. That is a
        question (D-048). A platform without buttons gets the same text through send straight after,
        and the answer is a typed command."""
        options = [{"id": f"o{n}", "label": label} for n, label in enumerate(self.CONFIRM_LABELS)]
        self.confirm = f"confirm:{p.get('confirm_id')}"
        self.confirm_command = p.get("title")
        self.confirm_commands[self.confirm] = p.get("title")
        qs = [{"id": "q0", "text": p.get("message"), "multiple": False, "allow_text": False, "options": options}]
        # The session Hermes asks in, which in a group need not be the latest turn's.
        key = self.key_named(p.get("session_key"))
        owner = None if key is None else (self.name(key), self.turn_of_session(p.get("session_key")))
        self.emit(self.confirm, "question", "waiting", "Confirm this command?", p.get("message"),
                  {"answer_via": "message", "questions": qs}, method, self.msg, owner=owner)


# ---------------------------------------------------------------------------- OpenClaw


class OpenClaw(Translator):
    """OpenClaw hands a channel plugin structured callbacks about tools, and two formatted copies
    of the same activity. Tool items are built from the structured callbacks. The copies are not
    sent, except where a copy holds something the callbacks lack: a question, and the result of a
    tool that is not a command.

    A recording is flat: it does not say which inbound.run a callback belongs to. A plugin knows,
    because each run is given its own callbacks. Where that matters, the translator goes by order,
    and says so in a comment.

    A session item holds the model and the thinking level, which OpenClaw names before each run.
    The rest of a session arrives only if the plugin asks through the plugin SDK: the stored
    session entry, the command list with the values each command accepts, and the models."""

    harness = "openclaw"
    NOT_SENT = {
        "dispatcher.onReplyStart": "typing signal",
        "onTypingController": "typing signal",
        "inbound.log": "receive-path log",
        "dispatcher.onDeliverySettled": "delivery bookkeeping",
        "dispatcher.onIdle": "delivery bookkeeping",
        "dispatcher.onSettled": "delivery bookkeeping",
        "dispatcher.onCleanup": "delivery bookkeeping",
        "onObservedReplyDelivery": "delivery bookkeeping",
        "onBlockReplyQueued": "delivery bookkeeping",
        "messaging.normalizeTarget": "address tidying",
        "messaging.targetResolver.looksLikeId": "address tidying",
        "messaging.targetResolver.resolveTarget": "address tidying",
        "messaging.inferTargetChatType": "address tidying",
        "groups.resolveRequireMention": "question to the plugin about the channel",
        "actions.describeMessageTool": "question to the plugin about the channel",
        "actions.supportsAction": "question to the plugin about the channel",
        "agentPrompt.messageToolHints": "question to the plugin about the channel",
        "approvalCapability.getActionAvailabilityState": "question to the plugin about approvals",
        "approvalCapability.authorizeActorAction": "question to the plugin about approvals",
        "gateway.startAccount": "the account started",
        "onAssistantMessageStart": "start of a message, before it has text",
        "onPartialReply": "partial text",
        "onToolResult": "formatted line about a tool, a copy of the tool delivery",
    }
    # Only the tool names seen in the recordings. A command is known by commandBearing, not by name.
    TOOL_KINDS = {"write": "edit", "edit": "edit"}
    DECISIONS = {"allow-once": "Allow once", "allow-always": "Always allow", "deny": "Deny"}
    BY_DRIVER = "(none: closed by the driver)"
    # Typed commands that change one setting of the session, and the setting each one changes.
    SETTING_COMMANDS = {"/think": "think", "/thinking": "think", "/t": "think", "/verbose": "verbose", "/v": "verbose",
                        "/reasoning": "reasoning", "/reason": "reasoning", "/fast": "fast", "/trace": "trace",
                        "/usage": "usage", "/queue": "queue", "/activation": "activation", "/send": "send"}
    # Fields of a stored session entry that are settings: field -> (id, label, needs the right to approve).
    ENTRY_SETTINGS = {
        "thinkingLevel": ("think", "Thinking", False), "verboseLevel": ("verbose", "Verbose", False),
        "reasoningLevel": ("reasoning", "Reasoning", False), "fastMode": ("fast", "Fast mode", False),
        "traceLevel": ("trace", "Trace", False), "sendPolicy": ("send", "Send policy", False),
        "elevatedLevel": ("elevated", "Elevated", True), "permissionMode": ("permission_mode", "Permission mode", True),
        "execHost": ("exec_host", "Exec host", True), "execNode": ("exec_node", "Exec node", True),
    }
    HOOKS_NOT_SENT = {
        "session_start": "a session started, which the next run also says",
        "before_reset": "the conversation that is about to be dropped",
    }
    # The release every OpenClaw recording was made with (fixtures/recordings/README.md). OpenClaw
    # names its version to no channel, so the plugin supplies the one it runs in (D-044).
    VERSION = "2026.11.5"

    def __init__(self, version=VERSION):
        super().__init__()
        self.version = version
        self.turn_n = 0
        self.turn_body: dict = {}
        self.driver_turn = False  # the open turn was opened by the driver, not reported by OpenClaw
        self.failed_turn = None  # the last turn, if it failed: its error text arrives after it
        self.route_session = None
        self.model = None
        self.thinking = ""  # the model's thinking so far
        self.tools: dict[str, dict] = {}  # toolCallId -> what is known about the call
        self.ending = None  # a tool that has ended and is held for one call, for its result line
        self.asking = None  # the ask_user call in progress
        self.inbound_text: dict[str, str] = {}  # message id -> what the person sent
        self.commands: list[str] = []  # slash commands handed to OpenClaw and not yet answered
        self.decisions: dict[str, str] = {}  # approval id -> the decision the client sent
        # approval or question item -> OpenClaw's value for each choice or option, by its id: what an
        # answer presses and a resolution names. It stays with the plugin; the item shows the ids only.
        self.natives: dict[str, dict] = {}
        self.denied: set[str] = set()  # tool calls whose approval was denied
        self.route_key = None  # the session key of the last route OpenClaw gave
        self.generation: dict[str, int] = {}  # session key -> how many sessions it has named
        self.known: dict[str, dict] = {}  # session name -> setting id -> the setting
        self.ended: set[str] = set()  # sessions OpenClaw has started afresh
        self.options: dict[str, list] = {}  # setting id -> the values OpenClaw accepts, if the plugin asked
        self.command_list: list[dict] = []  # OpenClaw's command list, if the plugin asked
        self.asked_key = None  # the session key the plugin last asked about
        self.last_run = None  # the text of the message last handed to inbound.run, until that call returns
        self.reset_by_hook = False

    def feed(self, rec):
        m, via, out = rec["msg"], rec.get("via"), rec["dir"] == "out"
        if via == "note":
            return self.skip("recorder note")
        method = m.get("method")
        if via == "result":
            return self.result(method, m)
        # A tool that is not a command reports its end, and its result arrives as text in the tool
        # delivery that follows. Any other call means no result line is coming.
        if self.ending and not (via == "hook" and method in ("onToolResult", "deliver")):
            self.finish_tool()
        if via == "inbound":
            return self.inbound(m)
        if via == "press":
            return self.press(m)
        if via == "plugin_hook":
            return self.plugin_hook(m)
        if via == "call":
            return self.call_out(method, m) if out else self.call_in(method, m)
        p = m.get("params")
        if method in self.NOT_SENT:
            return self.skip(f"{self.NOT_SENT[method]} ({method})")
        handler = {
            "onModelSelected": self.model_selected,
            "onPreparedAgentRunStart": self.run_start,
            "onAgentRunTerminalOutcome": self.run_end,
            "gateway.abort": self.account_stopped,
            "onItemEvent": self.item_event,
            "onToolStart": self.tool_start,
            "onCommandOutput": self.command_output,
            "onApprovalEvent": self.approval_event,
            "onReasoningStream": self.reasoning_stream,
            "onReasoningEnd": self.reasoning_end,
            "deliver": self.deliver,
            "message.send.payload": self.send_payload,
            "message.send.media": self.send_media,
            "approvalCapability.render.exec.buildPendingPayload": self.approval_card,
            "approvalCapability.render.exec.buildResolvedPayload": self.approval_card_resolved,
            "actions.handleAction": self.handle_action,
        }.get(method)
        if handler is None:
            return self.unknown(str(method))
        handler(method, p)

    # -- what the plugin sends, and what its own calls return

    def typed_control(self, text):
        """Which control a typed command is. This counts what was typed. Whether OpenClaw accepted it
        is in the wording of its reply, or in the stored session entry, and nowhere else."""
        word, *args = text.split()
        first = args[0] if args else ""
        if word == "/stop":
            return "interrupt", "/stop, as a message"
        if word in ("/new", "/reset"):
            return "new_session", f"{word}, as a message"
        if word == "/model" and first and first not in ("list", "status"):
            return "set model", "/model default, as a message" if first == "default" else "/model <provider/model>, as a message"
        # The next four change what the agent may do without asking.
        if word in ("/elevated", "/elev") and first:
            return "set (permission) elevated", "/elevated <level>, as a message"
        if word == "/exec" and any(a.startswith(("security=", "ask=")) for a in args):
            return "set (permission) exec", "/exec security=… ask=…, with or without a message"
        if word in ("/config", "/debug", "/mcp", "/plugins", "/allowlist") and first in (
                "set", "unset", "reset", "add", "remove", "install", "enable", "disable"):
            return "(write configuration, typed)", f"{word} {first}"
        if word == "/bash" or text.startswith("!"):
            return "(run a host command, typed)", "/bash <command>" if word == "/bash" else "! <command>"
        if word == "/exec" and args:
            return "set exec host", "/exec host=…, as a message"
        if word in self.SETTING_COMMANDS and first:
            return f"set {self.SETTING_COMMANDS[word]}", f"/{self.SETTING_COMMANDS[word]} <value>, as a message"
        return "(slash command, as a message)", word

    def inbound(self, m):
        text = str(m.get("text") or "").strip()
        self.inbound_text[m.get("message_id")] = text
        word = text.split(" ")[0]
        if word == "/approve":
            # "allow-always" leaves a standing approval behind.
            self.control("(answer an approval, typed)", "/approve <id> allow-always" if "allow-always" in text.split() else word)
            return self.skip("client: answer to an approval, as a slash command")
        if text.startswith(("/", "!")):
            self.control(*self.typed_control(text))
        self.skip("client: slash command" if text.startswith("/") else
                  "client: host command" if text.startswith("!") else "client: chat message")

    def press(self, m):
        if "approvalId" in m:
            return self.skip("client: button press on an approval")
        self.skip("client: button press on a question")

    def call_out(self, method, m):
        if method == "inbound.run":
            # Only a message that is run can be answered. A command is answered by OpenClaw itself.
            text = self.inbound_text.get((m.get("params") or {}).get("messageId"), "")
            self.last_run = text
            if text.startswith(("/", "!")):
                self.commands.append(text)
                parts = text.split()
                if parts[0] == "/approve" and len(parts) >= 3:
                    self.decisions[parts[1]] = parts[2]
        elif method == "session-store-runtime.getSessionEntryAsync":
            self.asked_key = (m.get("params") or {}).get("sessionKey")
        self.skip(f"client: {method}")

    def call_in(self, method, m):
        result = m.get("result") or {}
        if method == "routing.resolveAgentRoute":
            self.route_key = result.get("sessionKey")
            self.route_session = self.name(self.route_key)
            if self.turn is None:
                self.session = self.route_session
        elif method == "inbound.run":
            dropped = (result.get("dispatchResult") or {}).get("beforeAgentRunBlocked")
            if dropped and self.last_run in self.commands:
                # OpenClaw took the message as a command from someone who may not use commands. It ran
                # nothing and sent nothing, so no reply will answer it.
                self.commands.remove(self.last_run)
            self.last_run = None
            if dropped:
                return self.skip("result of inbound.run: OpenClaw dropped the message and sent nothing")
            if self.driver_turn:
                # With no run callbacks registered, the return of inbound.run is the only end there is.
                return self.close_turn("done", "result of inbound.run", result)
        elif method.startswith(("native-command-registry.", "models-provider-runtime.", "session-store-runtime.")):
            return self.asked(method, m.get("result"))
        elif method == "resolveApprovalOverGateway":
            if "error" in m:
                err = m["error"] or {}
                return self.emit(f"error:{self.seq + 1}", "error", "failed", "OpenClaw refused an answer", err.get("message", ""),
                                 {"request": method}, f"error result of {method}", err)
            approval = result.get("approval") or {}
            if not result.get("applied"):
                return self.unknown(f"{method} result that was not applied")
            return self.approval_resolved(approval.get("id"), f"result of {method}", result, approval.get("decision"))
        elif method == "questionGatewayRuntime.resolveOption":
            return self.question_answered(method, result)
        self.skip(f"result of {method}")

    def result(self, method, m):
        """What the plugin returned to OpenClaw."""
        self.skip(f"result of {method}")

    # -- sessions

    def name(self, key):
        """OpenClaw keeps a session's key and id when it starts the session afresh. So the driver
        counts: the second session under a key is named key#2."""
        n = self.generation.get(key, 1)
        return key if n == 1 or key is None else f"{key}#{n}"

    @staticmethod
    def as_text(value):
        """A setting's value as the event carries it: text. OpenClaw stores some as true or false."""
        return value if value is None or isinstance(value, str) else json.dumps(value)

    def put(self, name, id_, label, value, approve=False):
        self.known.setdefault(name, {})[id_] = self.setting(id_, label, self.as_text(value), self.options.get(id_), approve)

    def send_session(self, name, native_kind, native):
        """Send the session item, if anything in it is new."""
        if name not in self.known or name in self.ended:
            return
        # A new dict, so an event already made keeps the options it was sent with.
        for k, x in self.known[name].items():
            self.known[name][k] = {**x, "options": self.options.get(x["id"], x["options"])}
        session, self.session = self.session, name
        self.session_item(name, list(self.known[name].values()), native_kind, native, commands=self.command_list,
                          version=self.version)
        self.session = session

    def session_replaced(self, key, native_kind, native):
        """OpenClaw started this chat's session afresh. Its key and its id stay the same."""
        name = self.name(key)
        prev = next((e for e in reversed(self.events) if e["item"] == f"session:{name}"), None)
        if prev is not None and prev["state"] == "running":
            turn, session, self.turn, self.session = self.turn, self.session, None, name
            self.emit(prev["item"], "session", "done", "Session ended", prev["text"], prev["body"], native_kind, native)
            self.turn, self.session = turn, session
        self.ended.add(name)
        self.generation[key] = self.generation.get(key, 1) + 1
        name = self.name(key)
        self.known[name] = {}
        self.send_session(name, native_kind, native)
        if key == self.route_key:
            self.route_session = name
            if self.turn is None:
                self.session = name

    def plugin_hook(self, m):
        """Typed hooks a plugin may register beside its channel. None is called unless it does."""
        hook, event = m.get("hook"), m.get("event") or {}
        if hook == "session_end":
            if event.get("reason") in ("new", "reset"):
                self.reset_by_hook = True
                return self.session_replaced(event.get("sessionKey"), f"{hook} [{event.get('reason')}]", m)
            return self.skip(f"plugin hook session_end [{event.get('reason')}]: the gateway stopped, and the session is kept")
        if hook in self.HOOKS_NOT_SENT:
            return self.skip(f"plugin hook {hook}: {self.HOOKS_NOT_SENT[hook]}")
        self.unknown(f"plugin hook {hook}")

    def asked(self, method, result):
        """What the plugin SDK returned when the plugin asked for something as data."""
        if method.endswith(".listChatCommands") and isinstance(result, list):
            self.command_list = [command((c.get("textAliases") or [f"/{c.get('key')}"])[0], c.get("description"),
                                         " ".join(f"<{a.get('name')}>" for a in c.get("args") or []))
                                 for c in result]
            for c in result:
                arg = (c.get("args") or [{}])[0]
                choices = arg.get("resolvedChoices") or arg.get("choices")
                if isinstance(choices, list) and len(c.get("args") or []) == 1:
                    self.options[c.get("key")] = [self.as_text(x.get("value") if isinstance(x, dict) else x) for x in choices]
        elif method.endswith(".buildModelsProviderData") and isinstance(result, dict):
            self.options["model"] = [f"{prov}/{x}" for prov, models in (result.get("byProvider") or {}).items() for x in models]
            default = result.get("resolvedDefault") or {}
            self.default_model = f"{default.get('provider')}/{default.get('model')}" if default else None
        elif method.endswith(".getSessionEntryAsync") and isinstance(result, dict):
            name = self.name(self.asked_key)
            self.known.setdefault(name, {})  # the store has an entry, so there is a session to describe
            if result.get("providerOverride") and result.get("modelOverride"):
                self.put(name, "model", "Model", f"{result['providerOverride']}/{result['modelOverride']}")
            elif result.get("modelOverrideSource") == "default" and getattr(self, "default_model", None):
                # The session's own choice was cleared. The entry does not name the default it falls
                # back to; the model list does, if the plugin asked for it.
                self.put(name, "model", "Model", self.default_model)
            for field, (id_, label, approve) in self.ENTRY_SETTINGS.items():
                if field in result:
                    self.put(name, id_, label, result[field], approve)
            self.skip(f"result of {method}")
            return self.send_session(name, method, {k: v for k, v in result.items() if k in self.ENTRY_SETTINGS or "verride" in k})
        for name in list(self.known):  # the lists belong in the item of every session still running
            self.send_session(name, method, {"asked": method})
        self.skip(f"result of {method}")

    # -- turns

    def model_selected(self, method, p):
        self.model = f"{p.get('provider')}/{p.get('model')}"
        self.think = p.get("thinkLevel") or getattr(self, "think", None)
        self.model_native = p
        self.skip("onModelSelected, kept for the turn and the session item")

    def open_turn(self, turn=None):
        # OpenClaw names the model and the thinking level before each run. It says nothing else
        # about a session unless the plugin asks.
        if self.session:
            self.put(self.session, "model", "Model", self.model)
            self.put(self.session, "think", "Thinking", getattr(self, "think", None))
            self.send_session(self.session, "onModelSelected", getattr(self, "model_native", None))
        self.turn_n += 1
        self.turn = turn or f"{self.session}:{self.turn_n}"
        self.failed_turn = None
        self.turn_body = {"started_by": "user"}

    def run_start(self, method, p):
        if self.turn is not None:
            return self.unknown("onPreparedAgentRunStart while a turn is open")
        key = (p.get("transcriptStart") or {}).get("sessionKey")
        self.session = self.name(key) if key else self.session
        if self.last_run in self.commands:
            # The message started a run, so it was a directive with a task, or a command the model
            # answers. OpenClaw sends no reply of its own for it.
            self.commands.remove(self.last_run)
        self.open_turn(p.get("runId"))
        self.emit(f"turn:{self.turn}", "turn", "running", "Working", body=self.turn_body, native_kind=method, native=p)

    def ensure_turn(self):
        """The agent spoke and no run was reported. The plugin registered no run callbacks, so the
        driver opens the turn itself."""
        if self.turn is None:
            self.open_turn()
            self.driver_turn = True
            self.emit(f"turn:{self.turn}", "turn", "running", "Working", body=self.turn_body,
                      native_kind="(none: opened by the driver)", native={"reason": "the agent spoke and no run was reported"})

    def run_end(self, method, p):
        state = {"completed": "done", "failed": "failed"}.get(p)
        if state is None:
            return self.unknown(f"onAgentRunTerminalOutcome [{p}]")
        if self.turn is None:
            if state != "failed":
                return self.unknown("onAgentRunTerminalOutcome with no turn open")
            self.open_turn()  # the run failed before OpenClaw reported it as started
        self.close_turn(state, method, p)

    def close_turn(self, state, native_kind, native, text=""):
        if self.thinking.strip():  # thinking that never reported its end
            self.emit(f"reasoning:{self.seq + 1}", "reasoning", "done", "Thinking", self.thinking, {}, self.BY_DRIVER,
                      {"reason": "the turn ended"})
        self.thinking = ""
        self.close_open_items(f"the turn ended: {state}")
        title = {"done": "Finished", "failed": "Failed", "cancelled": "Interrupted"}[state]
        self.emit(f"turn:{self.turn}", "turn", state, title, text, self.turn_body, native_kind, native)
        self.failed_turn = self.turn if state == "failed" else None
        self.turn, self.driver_turn, self.asking = None, False, None
        self.session = self.route_session or self.session

    def account_stopped(self, method, p):
        """OpenClaw asked the account to stop. Nothing in progress will report again."""
        if not [e for e in self.open.values() if e["type"] != "task"]:
            return self.skip(method)
        if self.turn is not None:
            return self.close_turn("cancelled", method, p, "The account stopped before the turn finished.")
        self.close_open_items("the account stopped")

    # -- tools

    def is_inner(self, tid):
        """A call made through dispatch_action arrives twice: under the model's id, and again
        under an id built from it. The second is the copy."""
        parts = str(tid).split(":")
        return len(parts) > 1 and parts[0] == "tool_call" and parts[1] in self.tools

    @staticmethod
    def tool_title(kind, state):
        if kind == "command":
            return {"running": "Running a command", "done": "Ran a command", "failed": "Command failed",
                    "declined": "Command not allowed"}[state]
        return Claude.tool_title(kind, state)

    def item_event(self, method, p):
        tid, phase, status = p.get("toolCallId"), p.get("phase"), p.get("status")
        if self.is_inner(tid):
            return self.skip("inner copy of a call made through dispatch_action")
        if phase == "start":
            self.tools[tid] = {"name": p.get("name"), "title": p.get("title"), "command": bool(p.get("commandBearing")), "mode": "tool"}
            return self.skip("onItemEvent start, kept until onToolStart gives the arguments")
        t = self.tools.get(tid)
        if t is None or "body" not in t:
            return self.unknown("onItemEvent for a tool call that never started")
        if phase == "update":
            return self.skip("onItemEvent update with nothing new")
        if phase != "end":
            return self.unknown(f"onItemEvent [{phase}]")
        if t.get("ended"):
            return self.skip("onItemEvent end, repeated")
        t["ended"] = True
        state = {"completed": "done", "failed": "failed", "blocked": "failed"}.get(status)
        if state is None:
            return self.unknown(f"onItemEvent end [{status}]")
        if t["mode"] == "question" and t.get("question"):
            if t["question"] not in self.open:
                return self.skip("end of a tool call that is really a question (ask_user)")
            # The tool ended and no answer went through the plugin. The result line says why, in
            # words; the callback does not.
            prev = self.open[t["question"]]
            return self.emit(prev["item"], "question", "cancelled", prev["title"], "Closed with no answer from the chat",
                             prev["body"], "onItemEvent [end of ask_user]", p)
        if t["mode"] == "send" and t.get("message"):
            if state == "done":
                return self.skip("end of a tool call that is really a message (message send)")
            prev = t["message"]
            return self.emit(prev["item"], "message", "failed", prev["title"], prev["text"], prev["body"], "onItemEvent [end of message send]", p)
        if t["command"]:
            return self.skip("onItemEvent end of a command, which closes on onCommandOutput")
        self.ending = {"tid": tid, "state": state, "native": p}  # sent by finish_tool, with the next call

    def tool_start(self, method, p):
        tid, phase = p.get("toolCallId"), p.get("phase")
        if self.is_inner(tid):
            return self.skip("inner copy of a call made through dispatch_action")
        if phase == "update":
            return self.skip("onToolStart update with no arguments")
        if phase != "start":
            return self.unknown(f"onToolStart [{phase}]")
        t = self.tools.setdefault(tid, {"name": p.get("name"), "title": None, "command": False, "mode": "tool"})
        name, args = t["name"] or p.get("name"), p.get("args") or {}
        if p.get("name") == "dispatch_action":  # a wrapper: the real tool and its arguments are inside
            name, args = args.get("id") or name, args.get("args") or {}
        kind = "command" if t["command"] else self.TOOL_KINDS.get(name, "other")
        body = {"kind": kind, "name": name}
        if kind == "command":
            body["command"] = args.get("command")
        else:
            if kind == "edit":
                body["path"] = args.get("path")
            body["input"] = clip_native(args)
        t.update(name=name, args=args, body=body, text=body.get("command") or body.get("path") or t.get("title") or name)
        if name == "ask_user":
            # A question dressed as a tool call. It becomes a question when it reaches the chat. If
            # OpenClaw rejects the call first, it never does, and is sent as a failed tool.
            t["mode"], self.asking = "question", tid
            return self.skip("tool call that is really a question (ask_user)")
        if name == "message" and args.get("action") == "send":
            t["mode"] = "send"
            return self.skip("tool call that is really a message (message send)")
        self.emit(tid, "tool", "running", self.tool_title(kind, "running"), t["text"], body, f"{method} [{name}]", p)

    def command_output(self, method, p):
        tid, phase = p.get("toolCallId"), p.get("phase")
        if phase == "delta":
            return self.skip("partial output (onCommandOutput delta)")
        if phase != "end":
            return self.unknown(f"onCommandOutput [{phase}]")
        if "itemId" not in p:
            return self.skip("onCommandOutput end with no fields; a second call carries them")
        t = self.tools.get(tid)
        state = {"completed": "done", "failed": "failed"}.get(p.get("status"))
        if t is None or tid not in self.open or state is None:
            return self.unknown("onCommandOutput end for a command that is not open")
        if state == "failed" and tid in self.denied:
            state = "declined"
        t["body"] = {**t["body"], "cwd": p.get("cwd"), "exit_code": p.get("exitCode"), "duration_ms": p.get("durationMs"),
                     "output": clip(p.get("output"), 2000)}
        self.emit(tid, "tool", state, self.tool_title("command", state), t["text"], t["body"], f"{method} [end]", p)

    def finish_tool(self, output=None, delivery=None):
        """Close a tool that is not a command. Its result exists only as a formatted line."""
        e, self.ending = self.ending, None
        t = self.tools[e["tid"]]
        if output is not None:
            t["body"] = {**t["body"], "output": clip(output, 2000)}
        native = {"onItemEvent": e["native"], "deliver": delivery} if delivery is not None else e["native"]
        self.emit(e["tid"], "tool", e["state"], self.tool_title(t["body"]["kind"], e["state"]), t["text"], t["body"],
                  "onItemEvent [end]" + (" and its tool delivery" if delivery is not None else ""), native)

    def approval_event(self, method, p):
        tid, status = p.get("toolCallId"), p.get("status")
        t = self.tools.get(tid)
        if status == "failed":
            return self.skip("onApprovalEvent: the approval request failed, and the tool item already failed")
        if status != "denied" or t is None or "body" not in t:
            return self.unknown(f"onApprovalEvent [{status}]")
        prev = self.events_for(tid)
        if prev and prev["state"] == "declined":
            return self.skip("onApprovalEvent: the denial is already known from the approval")
        # The command was reported as failed one call ago. Only this call says a person said no.
        self.emit(tid, "tool", "declined", self.tool_title(t["body"]["kind"], "declined"), t["text"], t["body"], f"{method} [denied]", p)

    def events_for(self, item):
        return next((e for e in reversed(self.events) if e["item"] == item), None)

    # -- the agent's message tool

    def handle_action(self, method, p):
        """OpenClaw asks the plugin to carry out an action of the agent's message tool."""
        action, params = p.get("action"), p.get("params") or {}
        key = str(params.get("idempotencyKey") or "")
        tid = next((i for i in self.tools if key.endswith(f":{i}")), None)
        t = self.tools.get(tid)
        if t is None or "body" not in t:
            return self.unknown("actions.handleAction with no tool call")
        if action == "send" and t["mode"] == "send":
            body = {}
            if t["args"].get("final") is not None:
                body["phase"] = "final" if t["args"]["final"] else "commentary"
            t["message"] = self.emit(f"message:{tid}", "message", "done", "Message", params.get("message"), body, f"{method} [send]", p)
            return
        # react and delete. No item type says "the agent acted on the chat", so the call stays a
        # tool item, which shows the call's arguments.
        self.skip("actions.handleAction: the plugin carries out an action that the tool item shows")

    # -- thinking

    def reasoning_stream(self, method, p):
        self.thinking = str(p.get("text") or "")
        self.skip("partial thinking (onReasoningStream)")

    def reasoning_end(self, method, p):
        text, self.thinking = self.thinking, ""
        if not text.strip():
            return self.skip("onReasoningEnd with no thinking text")
        self.emit(f"reasoning:{self.seq + 1}", "reasoning", "done", "Thinking", text, {},
                  f"{method}, with the last onReasoningStream", {"text": text})

    # -- everything that arrives through deliver

    def deliver(self, method, p):
        payload, info = p[0] or {}, p[1] or {}
        kind, text = info.get("kind"), payload.get("text")
        if kind == "tool":
            if (payload.get("channelData") or {}).get("askUser"):
                return self.question_asked(payload, p)
            if self.ending:
                return self.finish_tool(output=text, delivery=p)
            return self.skip("deliver [tool]: formatted line about a tool that is already an item")
        if self.ending:
            self.finish_tool()
        if payload.get("isError"):
            # A failed run reports its outcome first and its error text after.
            turn, self.turn = self.turn, self.turn or self.failed_turn
            self.emit(f"error:{self.seq + 1}", "error", "failed", "Error", text, {}, f"{method} [{kind}, isError]", p)
            self.turn = turn
            return
        if payload.get("isStatusNotice") and kind != "final" and "assistantMessageIndex" not in info:
            # OpenClaw's own line about a directive it took out of a message, sent before the run that
            # the rest of the message starts. "/exec security=full ask=off <task>" is answered this way.
            if self.last_run in self.commands:
                self.commands.remove(self.last_run)
            self.emit(f"notice:{self.seq + 1}", "notice", "done", "Directive taken", text,
                      {"kind": "command_output"}, f"{method} [{kind}, isStatusNotice]", p)
            return
        if "assistantMessageIndex" in info:  # only the agent's own words carry a message index
            self.ensure_turn()
            self.emit(f"message:{self.seq + 1}", "message", "done", "Message", text,
                      {"phase": "final"} if kind == "final" else {}, f"{method} [{kind}]", p)
            return
        if kind == "final":
            return self.own_reply(method, text, p)
        self.unknown(f"deliver [{kind}] with no message index")

    def own_reply(self, method, text, p):
        """OpenClaw answers a slash command itself. The reply carries no mark of which command it
        answers, so it is taken as the answer to the oldest one still waiting."""
        if not self.commands:
            return self.unknown("deliver [final] that is not the agent's, with no command waiting")
        command = self.commands.pop(0).split()[0]
        if command != "/stop":
            body, title = {"kind": "command_output"}, "Command output"
            if command in ("/new", "/reset") and (p[0] or {}).get("isStatusNotice"):
                # The session was started afresh. Without the plugin hook this reply is the only sign.
                title = "New session"
                if not self.reset_by_hook:
                    self.session_replaced(self.route_key, f"{method} [final, isStatusNotice, reply to {command}]", p)
                self.reset_by_hook = False
            self.emit(f"notice:{self.seq + 1}", "notice", "done", title, text,
                      body, f"{method} [final, reply to {command}]", p)
            return
        self.emit(f"notice:{self.seq + 1}", "notice", "done", "Stopped", text, {"kind": "command_output"},
                  f"{method} [final, reply to {command}]", p)
        if self.turn is not None:
            # A stopped run reports no outcome: this reply is OpenClaw's word that it stopped, and the
            # turn's end carries it. One the driver made up would show no effect (D-059).
            self.close_turn("cancelled", f"{method} [final, reply to {command}]", p)

    # -- questions

    def question_asked(self, payload, p):
        ask = payload["channelData"]["askUser"]
        # The delivery names the question, not the tool call. It is taken to belong to the one
        # ask_user call in progress, whose arguments hold the question in full.
        t = self.tools.get(self.asking) or {}
        buttons = [b for blk in (payload.get("presentation") or {}).get("blocks") or [] if blk.get("type") == "buttons"
                   for b in blk.get("buttons") or []]
        allow_text = any((b.get("action") or {}).get("intent") == "custom-input" for b in buttons)
        qs, values = [], []  # values: OpenClaw's for each option of the first question, which a press answers
        for n, q in enumerate((t.get("args") or {}).get("questions") or []):
            options = [o if isinstance(o, dict) else {"label": o} for o in q.get("options") or []]
            if n == 0:
                values = [o.get("value", o.get("label")) for o in options]
            qs.append({"id": q.get("id") or f"q{n}", "header": q.get("header"), "text": q.get("question"), "multiple": bool(q.get("multiSelect")),
                       "allow_text": allow_text,
                       "options": [{"id": f"o{k}", "label": o.get("label"), "description": o.get("description")}
                                   for k, o in enumerate(options)]})
        if not qs:
            values = ask.get("optionValues") or []
            qs = [{"id": "q0", "text": payload.get("text"), "multiple": False, "allow_text": allow_text,
                   "options": [{"id": f"o{k}", "label": v} for k, v in enumerate(values)]}]
        item = f"question:{ask.get('questionId')}"
        t["question"] = item
        self.natives[item] = {f"o{k}": v for k, v in enumerate(values)}
        self.emit(item, "question", "waiting", "Question", qs[0]["text"],
                  {"answer_via": "request", "subject": self.asking, "questions": qs}, "deliver [tool, channelData.askUser]", p)

    def question_answered(self, method, result):
        item = (self.tools.get(self.asking) or {}).get("question")
        prev = self.open.get(item) if item else None
        if prev is None or result.get("status") != "answered":
            return self.unknown(f"{method} result [{result.get('status')}]")
        # The press names the question as OpenClaw does, which is not the id of one of its questions:
        # a press answers the first, as a button does.
        q = prev["body"]["questions"][0]
        values = self.natives.get(item) or {}
        chosen = [o["id"] for o in q["options"] if o["id"] in values and values[o["id"]] == result.get("optionValue")]
        answer = [{"question": q["id"], "options": chosen, "text": None if chosen else result.get("optionValue")}]
        self.emit(item, "question", "done", prev["title"], "Answered", {**prev["body"], "answer": answer}, f"result of {method}", result)

    # -- approvals

    def choices(self, item, allowed):
        """An approval's choices, one for each decision OpenClaw allows; the decisions are kept for its item."""
        self.natives[item] = {f"c{n}": d for n, d in enumerate(allowed or [])}
        return [{"id": f"c{n}", "label": self.DECISIONS.get(d, d), "effect": "deny" if d == "deny" else "allow"}
                for n, d in enumerate(allowed or [])]

    def approval_card(self, method, p):
        """The plugin claims the approval capability, so the request arrives with its fields."""
        req = p.get("request") or {}
        inner = req.get("request") or {}
        item = f"approval:{req.get('id')}"
        self.emit(item, "approval", "waiting", "Allow this command?", inner.get("command"),
                  {"subject": inner.get("toolCallId"), "choices": self.choices(item, inner.get("allowedDecisions"))}, method, p)

    def approval_card_resolved(self, method, p):
        resolved = p.get("resolved") or {}
        self.approval_resolved(resolved.get("id"), method, p, resolved.get("decision"))

    def send_media(self, method, p):
        """Media OpenClaw sends outside a reply: its caption is the agent's words. Its file goes to the
        core apart (D-090)."""
        if not str(p.get("text") or "").strip():
            return self.skip("message.send.media with no caption: its file goes to the core")
        self.emit(f"message:{self.seq + 1}", "message", "done", "Message", p.get("text"), {}, f"{method} [caption]", p)

    def send_payload(self, method, p):
        """A message OpenClaw sends outside a reply. In the recordings every one is an approval."""
        payload = p.get("payload") or {}
        approval = (payload.get("channelData") or {}).get("execApproval")
        if not approval:
            return self.unknown("message.send.payload that is not an approval")
        aid, state = approval.get("approvalId"), approval.get("state")
        if state == "resolved":
            return self.approval_resolved(aid, f"{method} [execApproval resolved]", p)
        if state != "pending":
            return self.unknown(f"message.send.payload [execApproval {state}]")
        if f"approval:{aid}" in self.open:
            return self.skip("message.send.payload: an approval prompt as text, already an item")
        # Without the approval capability the prompt names no tool call. If exactly one command is
        # running, the approval is taken to be about it.
        running = [i for i, e in self.open.items() if e["type"] == "tool" and e["body"].get("kind") == "command"]
        item = f"approval:{aid}"
        body = {"subject": running[0] if len(running) == 1 else None, "choices": self.choices(item, approval.get("allowedDecisions"))}
        self.emit(item, "approval", "waiting", "Allow this command?", payload.get("text"), body,
                  f"{method} [execApproval pending]", p)

    def approval_resolved(self, aid, native_kind, native, decision=None):
        """An approval can report its outcome three times. The first closes the item."""
        prev = self.open.get(f"approval:{aid}")
        if prev is None:
            return self.skip(f"{native_kind.split(' [')[0]}: an approval outcome that is already known")
        # The resolved message does not say which way. The decision is the one the client sent.
        decision = decision or self.decisions.get(aid)
        decisions = self.natives.get(prev["item"]) or {}
        chosen = next((c for c in prev["body"]["choices"] if c["id"] in decisions and decisions[c["id"]] == decision), None)
        if chosen is None:
            return self.unknown("an approval resolved, and which way is only in the wording")
        allow = chosen["effect"] == "allow"
        self.emit(prev["item"], "approval", "done" if allow else "declined", prev["title"], f"Answered: {chosen['label']}",
                  {**prev["body"], "answer": {"choice": chosen["id"]}}, native_kind, native)
        if not allow and prev["body"].get("subject"):
            self.denied.add(prev["body"]["subject"])


# ---------------------------------------------------------------------------- Pi


class Pi(Translator):
    """Pi's RPC mode: commands go in, and a response to each and session events come out, as JSON
    lines. A recording is one Pi process at a time, serving one chat; the recorder notes when it
    started another.

    Pi has no turn id. A turn here is a run, from `agent_start` to `agent_settled`, which covers
    Pi's automatic retries and any message steered into it. It is named after the first message
    the run reports, which is normally the person's, by the session and that message's timestamp,
    so a resumed session never reuses the id of a turn from before Pi restarted."""

    harness = "pi"
    # Records that never become an event of their own.
    NOT_SENT = {
        "turn_start": "one model call started",
        "turn_end": "one model call ended; its message was already sent",
        "agent_end": "a low-level run ended; agent_settled ends the turn",
        "queue_update": "the queue of steered messages changed",
        "entry_appended": "an entry was added to the session file",
        "message_update": "partial text and tool arguments",
        "tool_execution_update": "partial tool output",
        "auto_retry_end": "a retry ended; the turn says how",
        "bash_execution_update": "output of a command the client ran itself",
    }
    # Tools Pi ships, and the kind of each. Anything else is `other`.
    TOOL_KINDS = {"bash": "command", "edit": "edit", "write": "edit", "read": "read",
                  "grep": "search", "find": "search", "ls": "search"}
    # The extension UI requests that wait for an answer.
    DIALOGS = {"select", "confirm", "input", "editor"}
    # Extension UI requests that only decorate a terminal.
    DECORATIONS = {"setStatus", "setWidget", "setTitle", "set_editor_text"}

    def __init__(self):
        super().__init__()
        self.version = None  # Pi's version, which the driver asks for once, from `pi --version`
        self.sent: dict = {}  # command id -> the command, until Pi responds
        self.prompted = False  # Pi started a run for a prompt since the last turn started
        self.starting = False  # a run has started and its turn is not yet named
        self.turn_body: dict = {}
        self.failure = None  # the last model call's error, until a call succeeds
        self.usage = None  # [input, output] tokens of the open turn
        self.settings: dict = {}
        self.models = None
        self.levels = None
        self.commands = None
        self.ready = False  # the driver has asked for everything a session item shows
        self.questions: dict[str, dict] = {}  # extension UI request id -> its question's options
        self.compaction_n = 0
        self.aborting = False  # the client asked Pi to abort the running turn

    def feed(self, rec):
        m, out = rec["msg"], rec["dir"] == "out"
        if "_recorder" in m:
            if m["_recorder"] == "pi --version":
                self.version = m.get("version")
            elif "new one started" in m["_recorder"]:
                self.harness_stopped()
            return
        t = m.get("type")
        if out:
            return self.command(t, m)
        if t == "response":
            return self.response(m)
        if t in self.NOT_SENT:
            return self.skip(f"{t}: {self.NOT_SENT[t]}")
        handler = {
            "agent_start": self.agent_start,
            "agent_settled": self.agent_settled,
            "message_start": self.message_start,
            "message_end": self.message_end,
            "tool_execution_start": self.tool_start,
            "tool_execution_end": self.tool_end,
            "auto_retry_start": self.retry,
            "compaction_start": self.compaction_start,
            "compaction_end": self.compaction_end,
            "thinking_level_changed": self.thinking_changed,
            "session_info_changed": self.named,
            "extension_ui_request": self.extension_ui,
            "extension_error": self.extension_error,
        }.get(t)
        if handler is None:
            return self.unknown(str(t))
        handler(m)

    # -- what the client sent

    def command(self, t, m):
        if "id" in m:
            self.sent[m["id"]] = m
        if t == "prompt":
            text = m.get("message") or ""
            if text.startswith("/"):
                self.control("(slash command, as a message)", text.split()[0])
            if self.turn is not None or self.starting:
                self.control("(message during a turn)", "prompt with streamingBehavior steer")
            return self.skip("client: prompt")
        if t == "extension_ui_response":
            return self.answered(m)
        if t == "abort" and (self.turn is not None or self.starting):
            self.aborting = True
        self.control(*{"abort": ("interrupt", "abort"), "new_session": ("new_session", "new_session"),
                       "set_model": ("set model", "set_model"),
                       "set_thinking_level": ("set thinking", "set_thinking_level"),
                       "compact": ("(action) compact", "compact")}.get(t, (f"(client) {t}", t)))
        self.skip(f"client: {t}")

    def response(self, m):
        self.sent.pop(m.get("id"), None)
        command, data = m.get("command"), m.get("data") or {}
        if not m.get("success"):
            if command == "compact" and f"compaction:{self.session}:{self.compaction_n}" not in self.open \
                    and self.compaction_n:
                return self.skip("response to compact, refused: the compaction notice already says why")
            # Pi refused a command. The turn is not affected; the chat is told.
            return self.emit(f"refused:{m.get('id')}", "error", "failed", "Pi refused a request", m.get("error") or "",
                             {"request": command}, f"response to {command}", m)
        if command == "get_state":
            sid = data.get("sessionId")
            if self.session is not None and sid != self.session:
                self.end_session(self.session, "a new session was started")
                self.ready = False
            self.session = sid
            model = data.get("model") or {}
            self.settings["model"] = f"{model['provider']}/{model['id']}" if model else None
            self.settings["thinking"] = data.get("thinkingLevel")
            self.settings["title"] = data.get("sessionName")  # the session's name is its title (D-177)
        elif command == "get_available_models":
            self.models = [f"{x.get('provider')}/{x.get('id')}" for x in data.get("models") or []]
        elif command == "get_available_thinking_levels":
            self.levels = list(data.get("levels") or [])
        elif command == "get_commands":
            self.commands = [command_entry(c.get("name"), c.get("description")) for c in data.get("commands") or []]
            self.ready = True
        elif command == "set_model":
            if data.get("provider"):
                self.settings["model"] = f"{data['provider']}/{data.get('id')}"
        elif command == "set_thinking_level":
            # Pi says the level it set, which can differ from the one asked for, in
            # thinking_level_changed, before it responds; and nothing if the level is unchanged.
            return self.skip("response to set_thinking_level")
        elif command == "new_session" and data.get("cancelled"):
            # An extension kept the session. Nothing changed; the chat is told.
            return self.emit(f"refused:{m.get('id')}", "error", "failed", "Pi refused a request",
                             "An extension cancelled the new session.", {"request": command},
                             f"response to {command}", m)
        elif command == "prompt":
            # A run Pi started for a prompt: its turn was started by the person. Pi says so before
            # the run reports anything, and only after the run before it has ended.
            if data.get("disposition") == "started":
                self.prompted = True
            return self.skip("response to prompt")
        elif command == "new_session":
            if self.session is not None:
                self.end_session(self.session, "a new session was started")
                self.session, self.ready = None, False
            return self.skip("response to new_session")
        else:
            return self.skip(f"response to {command}")
        self.announce(f"response to {command}", m)

    def announce(self, native_kind, native):
        """Send the session item, or an edit of it, once the driver has asked for everything it
        shows. Pi does not say its own version over RPC; the driver asks `pi --version` once."""
        if self.session is None or not self.ready:
            return self.skip(f"{native_kind}, before the session item is complete")
        g = self.settings.get
        before = len(self.events)
        self.session_item(self.session, [
            self.setting("model", "Model", g("model"), self.models),
            self.setting("thinking", "Thinking", g("thinking"), self.levels),
        ], native_kind, native,
            actions=[{"id": "compact", "label": "Compact",
                      "description": "Summarise the conversation so far, to free up context"}],
            commands=self.commands or [], version=self.version or "", title=g("title"))
        if len(self.events) == before:
            self.skip(f"{native_kind}, nothing new for the session item")

    # -- turns

    def agent_start(self, m):
        if self.turn is None:
            self.starting = True  # named by the first message the run reports
        self.skip("agent_start: the turn is named by its first message")

    def open_turn(self, m, timestamp):
        self.starting = False
        self.turn = f"{self.session}:{timestamp}"
        self.turn_body = {"started_by": "user" if self.prompted else "agent"}
        self.prompted = False
        self.failure, self.usage = None, [0, 0]
        self.emit(f"turn:{self.turn}", "turn", "running", "Working", body=self.turn_body,
                  native_kind=m.get("type"), native=m)

    def ensure_turn(self, m):
        if self.turn is None:
            stamp = (m.get("message") or {}).get("timestamp")
            self.open_turn(m, stamp if stamp is not None else f"seq{self.seq + 1}")

    def agent_settled(self, m):
        if self.turn is None:
            self.starting = False
            return self.skip("agent_settled after a run that reported nothing")
        aborted = m.get("aborted")
        self.close_open_items("the turn ended" + (" because it was aborted" if aborted else ""))
        state = "cancelled" if aborted else "failed" if self.failure else "done"
        title = {"done": "Finished", "cancelled": "Interrupted", "failed": "Failed"}[state]
        body = {**self.turn_body, "usage": {"input_tokens": self.usage[0], "output_tokens": self.usage[1]}}
        self.emit(f"turn:{self.turn}", "turn", state, title, (self.failure or "") if state == "failed" else "",
                  body, "agent_settled", m)
        self.turn, self.aborting = None, False

    def harness_stopped(self):
        """Pi ended. Nothing it was doing will report again: close the open items and the turn."""
        self.close_open_items("the harness process ended")
        item = f"turn:{self.turn}"
        if item in self.open:
            self.emit(item, "turn", "cancelled", "Interrupted", "The harness stopped before the turn finished.",
                      self.open[item]["body"], "(none: closed by the driver)", {"reason": "the harness process ended"})
        self.turn, self.starting, self.prompted, self.aborting = None, False, False, False
        self.sent.clear()
        self.questions.clear()

    # -- messages

    def message_start(self, m):
        msg = m.get("message") or {}
        if self.starting and msg.get("role") == "user":
            return self.open_turn(m, msg.get("timestamp"))
        self.skip(f"message_start ({msg.get('role')}): the message is sent when it ends")

    def message_end(self, m):
        msg = m.get("message") or {}
        role = msg.get("role")
        if role != "assistant":
            return self.skip({"user": "echo of the person's message", "system": "the system prompt",
                              "toolResult": "a tool's result, also in tool_execution_end"}.get(role, f"message ({role})"))
        self.ensure_turn(m)
        usage = msg.get("usage") or {}
        self.usage[0] += usage.get("input") or 0
        self.usage[1] += usage.get("output") or 0
        stop = msg.get("stopReason")
        self.failure = (msg.get("errorMessage") or "The model call failed.") if stop == "error" else None
        for n, b in enumerate(msg.get("content") or []):
            bt = b.get("type")
            item = f"{msg.get('timestamp')}:{n}"
            if bt == "text":
                if not (b.get("text") or "").strip():
                    self.skip("an empty text block")
                    continue
                self.emit(item, "message", "done", "Message", b.get("text"), {}, "message_end", m)
            elif bt == "thinking":
                if not (b.get("thinking") or "").strip():
                    self.skip("an empty thinking block")
                    continue
                self.emit(item, "reasoning", "done", "Thinking", b.get("thinking"), {}, "message_end", m)
            elif bt == "toolCall":
                self.skip("a tool call, sent when it runs (tool_execution_start)")
            else:
                self.unknown(f"message_end block [{bt}]")

    # -- tools

    @staticmethod
    def tool_title(kind, state):
        return Claude.tool_title(kind, state)

    def tool_start(self, m):
        self.ensure_turn(m)
        name, args = m.get("toolName"), m.get("args") or {}
        kind = self.TOOL_KINDS.get(name, "other")
        body = {"kind": kind, "name": name}
        if kind == "command":
            body["command"] = args.get("command")
        elif kind in ("edit", "read"):
            body["path"] = args.get("path")
        elif kind == "search":
            body["query"] = args.get("pattern") or args.get("path")
        else:
            body["input"] = args
        text = body.get("command") or body.get("path") or body.get("query") or name
        self.emit(m.get("toolCallId"), "tool", "running", self.tool_title(kind, "running"), text, body,
                  "tool_execution_start", m)

    def tool_end(self, m):
        item = m.get("toolCallId")
        prev = self.open.get(item)
        if prev is None:
            return self.skip("tool_execution_end for a tool that never started")
        result = m.get("result") or {}
        body = dict(prev["body"])
        out = "".join(c.get("text", "") for c in result.get("content") or [] if c.get("type") == "text")
        # A tool Pi stops because the client aborted the turn ends as an error: it was cancelled.
        state = ("cancelled" if self.aborting else "failed") if m.get("isError") else "done"
        structured = result.get("structuredContent")
        if isinstance(structured, dict) and structured.get("exit_code") is not None:
            body["exit_code"] = structured["exit_code"]
        if m.get("durationMs") is not None:
            body["duration_ms"] = m["durationMs"]
        patch = (result.get("details") or {}).get("patch")
        if body["kind"] == "edit" and patch and state == "done":
            change = "add" if m.get("toolName") == "write" else "update"
            body["changes"] = [{"path": body.get("path"), "diff": patch, "change": change}]
        if state != "done" and body["kind"] != "command":
            body["error"] = out  # what went wrong; a command's output and exit code say it themselves
        else:
            body["output"] = out
        self.emit(item, "tool", state, self.tool_title(body["kind"], state), prev["text"], body,
                  "tool_execution_end", m)

    # -- notices

    def retry(self, m):
        self.ensure_turn(m)
        self.emit(f"retry:{self.turn}:{m.get('attempt')}", "notice", "done", "Retrying", m.get("errorMessage") or "",
                  {"kind": "retry"}, "auto_retry_start", m)

    def compaction_start(self, m):
        self.compaction_n += 1
        self.emit(f"compaction:{self.session}:{self.compaction_n}", "notice", "running", "Compacting the conversation",
                  "", {"kind": "compaction"}, "compaction_start", m)

    def compaction_end(self, m):
        item = f"compaction:{self.session}:{self.compaction_n}"
        state = "cancelled" if m.get("aborted") else "failed" if m.get("errorMessage") else "done"
        title = {"done": "Conversation compacted", "cancelled": "Compaction stopped", "failed": "Compaction failed"}[state]
        self.emit(item, "notice", state, title, m.get("errorMessage") or "", {"kind": "compaction"}, "compaction_end", m)

    def thinking_changed(self, m):
        self.settings["thinking"] = m.get("level")
        self.announce("thinking_level_changed", m)

    def named(self, m):
        """The session was named, or its name cleared, with no `name` (D-177)."""
        self.settings["title"] = m.get("name")
        self.announce("session_info_changed", m)

    def extension_error(self, m):
        self.emit(f"extension-error:{self.seq + 1}", "error", "failed", "An extension failed", m.get("error") or "",
                  {"request": m.get("event")}, "extension_error", m)

    # -- what an extension asks

    def extension_ui(self, m):
        method = m.get("method")
        if method in self.DECORATIONS:
            return self.skip(f"extension_ui_request ({method}): decorates a terminal")
        if method == "notify":
            # What a command an extension ran has to say, or a warning.
            kind = "command_output" if m.get("notifyType", "info") == "info" else "warning"
            return self.emit(f"notify:{m.get('id')}", "notice", "done", "Notice", m.get("message") or "",
                             {"kind": kind}, "extension_ui_request (notify)", m)
        if method not in self.DIALOGS:
            return self.unknown(f"extension_ui_request ({method})")
        if method == "select":
            labels = [str(o) for o in m.get("options") or []]
        elif method == "confirm":
            labels = ["Yes", "No"]
        else:
            labels = []
        options = [{"id": f"o{n}", "label": label} for n, label in enumerate(labels)]
        title = m.get("title") or ""
        text = f"{title}\n\n{m['message']}" if m.get("message") else title
        question = {"id": "q0", "text": text, "options": options, "multiple": False,
                    "allow_text": method in ("input", "editor"), "secret": False}
        item = f"question:{m.get('id')}"
        self.questions[m.get("id")] = {"method": method, "labels": labels}
        self.emit(item, "question", "waiting", "Question", text, {"answer_via": "request", "questions": [question]},
                  f"extension_ui_request ({method})", m)

    def answered(self, m):
        asked = self.questions.pop(m.get("id"), None)
        item = f"question:{m.get('id')}"
        prev = self.open.get(item)
        if asked is None or prev is None:
            return self.skip("client: extension_ui_response to nothing waiting")
        if m.get("cancelled"):
            return self.emit(item, "question", "cancelled", prev["title"], "Not answered", prev["body"],
                             "extension_ui_response", m)
        if "confirmed" in m:
            chosen = "Yes" if m["confirmed"] else "No"
        else:
            chosen = m.get("value")
        answer = {"question": "q0", "options": [], "text": None}
        if chosen in asked["labels"]:
            answer["options"] = [f"o{asked['labels'].index(chosen)}"]
        else:
            answer["text"] = chosen
        self.emit(item, "question", "done", prev["title"], "Answered", {**prev["body"], "answer": [answer]},
                  "extension_ui_response", m)


def command_entry(name, description=None):
    return {"name": name, "description": description, "hint": ""}


# ---------------------------------------------------------------------------- driver


def translate(path: Path) -> Translator:
    recs = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    if any(r.get("via") == "hook" and r["msg"].get("method") == "gateway.startAccount" for r in recs):
        t = OpenClaw()  # Hermes and OpenClaw are both recorded as hooks; only OpenClaw starts an account
    elif any(r.get("via") == "hook" for r in recs):
        t = Hermes()
    elif any("via" in r for r in recs):
        t = Claude()
    elif any(r["msg"].get("jsonrpc") == "2.0" for r in recs):
        t = Acp()  # Codex leaves out the JSON-RPC version; ACP agents send it
        if path.parent.parent.name == "acp":
            t.harness = path.parent.name  # what the driver calls the agent, for one that never names itself
    elif any(r["msg"].get("type") == "response" for r in recs):
        t = Pi()  # Pi's records have a type; Codex's are JSON-RPC
    else:
        t = Codex()
    for r in recs:
        t.feed(r)
    return t


def check(dirs: list[Path]) -> int:
    empty = []  # a mistyped folder or an empty file must not pass as "nothing without a rule"
    total_native = total_events = 0
    unmapped, not_sent, types = collections.Counter(), collections.Counter(), collections.Counter()
    left_open = []
    sessions = collections.defaultdict(lambda: [0, 0, 0, 0])  # harness -> items, edits, largest body, recordings
    controls = collections.Counter()
    for d in dirs:
        paths = sorted(d.glob("*.jsonl"))
        if not paths:
            empty.append(str(d))
        for path in paths:
            t = translate(path)
            n = sum(1 for line in path.read_text(encoding="utf-8").splitlines() if line.strip())
            if not n:
                empty.append(str(path))
            total_native += n
            total_events += len(t.events)
            unmapped.update({f"{t.harness}: {k}": v for k, v in t.unmapped.items()})
            not_sent.update({f"{t.harness}: {k}": v for k, v in t.not_sent.items()})
            types.update(f"{e['type']}" for e in t.events)
            evs = [e for e in t.events if e["type"] == "session"]
            row = sessions[t.harness]
            row[0] += len(t.sessions)
            row[1] += len(evs) - len(t.sessions)
            row[2] = max([row[2]] + [len(json.dumps(e["body"], ensure_ascii=False).encode("utf-8")) for e in evs])
            row[3] += 1
            controls.update({(t.harness, *k): v for k, v in t.controls.items()})
            still = [e for e in t.open.values() if e["type"] not in ("task", "session")
                     and not (e["type"] == "question" and e["body"].get("answer_via") == "message")]
            if still:
                left_open.append((path.name, [f"{e['type']}:{e['state']}" for e in still]))
            print(f"{t.harness:8s} {path.stem:18s} {n:4d} native messages -> {len(t.events):3d} agent events")
    print(f"\n{total_native} native messages -> {total_events} agent events")
    print("\nagent events by type:")
    for k, v in types.most_common():
        print(f"  {v:4d}  {k}")
    print("\nsession items:")
    for h, (items, edits, largest, n) in sessions.items():
        print(f"  {h:8s} {n:3d} recordings  {items:3d} sessions  {edits:3d} edits  largest body {largest} bytes")
    print("\ncontrols, and the native call each was seen as:")
    for (h, name, native), v in sorted(controls.items()):
        print(f"  {v:4d}  {h:8s} {name:32s} {native}")
    print("\nnot sent, on purpose:")
    for k, v in sorted(not_sent.items(), key=lambda x: (-x[1], x[0])):
        print(f"  {v:4d}  {k}")
    print("\nitems left open at the end of a recording:", left_open or "none")
    print("\nnative messages with no translation:", "none" if not unmapped else "")
    for k, v in unmapped.most_common():
        print(f"  {v:4d}  {k}")
    if empty or not dirs:
        print("\nno recordings in:", ", ".join(empty) or "no folder was given")
    return 1 if unmapped or empty or not dirs else 0


# Fields the Rust types leave out when they are false or empty, rather than writing them.
LEFT_OUT_WHEN_FALSE = {"secret", "approve"}
LEFT_OUT_WHEN_EMPTY = {"changes", "entries"}


def crate_shape(value, key=None):
    """An event as `marmot-agent-events` writes it: no null, and nothing the types leave out when it
    is false or empty. The native payload is kept exactly as it is."""
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            if (key == "native" and k == "payload") or (key == "body" and k == "input"):
                out[k] = v  # the harness's own JSON, kept as it is
                continue
            if v is None or (k in LEFT_OUT_WHEN_FALSE and v is False) or (k in LEFT_OUT_WHEN_EMPTY and v == []):
                continue
            if key == "answer" and k == "options" and v == []:
                continue
            out[k] = crate_shape(v, k)
        return out
    if isinstance(value, list):
        return [crate_shape(v, key) for v in value]
    return value


# The harnesses whose drivers are tested against the prototype's events (D-074).
DRIVEN = {
    "codex": "Codex", "claude": "Claude Code", "opencode": "OpenCode", "goose": "Goose", "cursor": "Cursor",
    "antigravity-acp-server": "Antigravity", "pi": "Pi", "openclaw": "OpenClaw", "hermes": "Hermes",
}


def expected(folder: Path, check_only: bool) -> int:
    """The events a driver must produce for each recording, beside it under expected/. Every
    recording in the folder must be of one harness, and one that has a driver."""
    paths = sorted(folder.glob("*.jsonl"))
    out_dir = folder / "expected"
    stale = []
    harness = None
    for path in paths:
        t = translate(path)
        if t.harness not in DRIVEN or harness not in (None, t.harness):
            print(f"{path}: not a {DRIVEN.get(harness, ' or '.join(DRIVEN.values()))} recording")
            return 1
        harness = t.harness
        text = "".join(json.dumps(crate_shape(ev), ensure_ascii=False) + "\n" for ev in t.events)
        target = out_dir / path.name
        if check_only:
            if not target.exists() or target.read_text(encoding="utf-8") != text:
                stale.append(target.name)
        else:
            out_dir.mkdir(exist_ok=True)
            target.write_text(text, encoding="utf-8")
    extra = sorted({p.name for p in out_dir.glob("*.jsonl")} - {p.name for p in paths}) if out_dir.exists() else []
    if not paths or stale or extra:
        print("no recordings in", folder) if not paths else None
        for name in stale:
            print(f"out of date: {out_dir / name}")
        for name in extra:
            print(f"no recording for: {out_dir / name}")
        print(f"run: python3 tools/prototype/translate.py --expected {folder}")
        return 1
    print(f"{len(paths)} recordings: expected events {'are current' if check_only else 'written'}")
    return 0


def main() -> int:
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        return 2
    if args[0] == "--check":
        return check([Path(a) for a in args[1:]])
    if args[0] == "--expected":
        folders = [a for a in args[1:] if not a.startswith("--")]
        if len(folders) != 1:
            print(__doc__)
            return 2
        return expected(Path(folders[0]), "--check" in args)
    brief = "--brief" in args
    for ev in translate(Path(next(a for a in args if not a.startswith("--")))).events:
        if brief:  # leave out the native payload and the ids, to read the flow at a glance
            ev = {k: ev[k] for k in ("seq", "type", "state", "title", "text", "body")}
        print(json.dumps(ev, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
