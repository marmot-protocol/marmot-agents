"""The adapter's own work, without Hermes: what it asks Hermes in the background, and where the answer
goes. Hermes's `gateway` module is replaced by a stand-in that holds only what the adapter imports."""

import asyncio
import contextvars
import dataclasses
import enum
import importlib.util
import itertools
import json
import logging
import os
import sys
import tempfile
import threading
import time
import types
import unittest
from pathlib import Path
from unittest import mock


# What Hermes binds for whatever runs, by the names it has for a plugin (`gateway.session_context`), and with it the
# message of the turn.
BOUND = contextvars.ContextVar("bound", default={})
TURN = contextvars.ContextVar("turn", default=None)


def get_session_env(name, default=""):
    """Hermes's own: once somebody else's message has joined a turn, the turn has no sender any more."""
    if name == "HERMES_SESSION_ACTOR_ID" and getattr(TURN.get(), "user_id", None) == "":
        return ""
    return BOUND.get().get(name, default)


def stand_in_for_gateway():
    config = types.ModuleType("gateway.config")
    base = types.ModuleType("gateway.platforms.base")
    session_context = types.ModuleType("gateway.session_context")
    session_context.get_session_env = get_session_env

    class Platform:
        def __init__(self, value):
            self.value = value

    class BasePlatformAdapter:
        def __init__(self, config, platform):
            self.config, self.platform = config, platform

        async def handle_message(self, event):
            # Hermes's own: it starts a task for the message, and comes back.
            self.task = asyncio.create_task(self.run_message(event))

        async def send_image(self, chat_id, image_url, caption=None, reply_to=None, metadata=None):
            # Hermes's own: the address as text.
            return await self.send(chat_id=chat_id, content=image_url, reply_to=reply_to, metadata=metadata)

        async def send_slash_confirm(self, chat_id, title, message, session_key, confirm_id, metadata=None):
            # Hermes's own: a platform without buttons is sent the message as text instead.
            return SendResult(success=False, error="Not supported")

    class MessageType(enum.Enum):
        TEXT = "text"

    @dataclasses.dataclass
    class MessageEvent:
        text: str
        message_type: MessageType
        source: object
        raw_message: object = None
        message_id: str | None = None
        timestamp: object = None
        user_id: str | None = None  # the sender, where it is not the source's
        channel_context: str | None = None  # what Hermes puts before the text for the model

        def absorb_turn_input(self, other):
            # Hermes's own: the turn takes in another message too, and from somebody else it loses its sender.
            if other.source.user_id != self.source.user_id:
                self.user_id = ""

        def is_command(self):
            # Hermes's own passes over what a desktop app puts before the words.
            return self.text.removeprefix("@file:/work/notes.md ").startswith("/")

    @dataclasses.dataclass
    class SendResult:
        success: bool
        message_id: str | None = None
        error: str | None = None
        raw_response: object = None
        retryable: bool = False

    config.Platform = Platform
    base.BasePlatformAdapter, base.MessageType, base.MessageEvent, base.SendResult = (
        BasePlatformAdapter, MessageType, MessageEvent, SendResult)
    for name, module in (("gateway", types.ModuleType("gateway")), ("gateway.config", config),
                         ("gateway.platforms", types.ModuleType("gateway.platforms")),
                         ("gateway.platforms.base", base), ("gateway.session_context", session_context)):
        sys.modules.setdefault(name, module)


stand_in_for_gateway()
from gateway.platforms.base import MessageEvent, MessageType  # noqa: E402
from marmot_hermes import adapter as adapter_module  # noqa: E402
from marmot_hermes.adapter import MarmotAdapter  # noqa: E402
from marmot_hermes.core import CoreConnection, Refusal  # noqa: E402
from marmot_hermes.translate import Translator  # noqa: E402
from protocol import event_problems, problems  # noqa: E402


def checked_send(test):
    """Keeps each event the adapter sends in `test.sent`, and what is not as the core's types say
    (`fixtures/socket`) in `test.invalid`."""
    test.sent, test.invalid = [], []

    def send(event):
        test.invalid += [f"an event: {p}" for p in event_problems(json.loads(json.dumps(event)))]
        test.sent.append(event)
    return send


@dataclasses.dataclass
class Source:
    chat_id: str
    user_id: str
    chat_type: str = "group"
    platform: str = "marmot"


class ModelReads(unittest.IsolatedAsyncioTestCase):
    """Hermes says a session's model only when asked. The adapter asks in the background when a
    session's first turn starts, so two senders' reads, or a read and a new session, can overlap."""

    async def asyncSetUp(self):
        self.folder = tempfile.TemporaryDirectory()
        with mock.patch.dict("os.environ", {"HERMES_HOME": self.folder.name}):
            self.adapter = MarmotAdapter({})
        self.adapter.loop = asyncio.get_running_loop()
        self.adapter.connector.send_event = checked_send(self)
        self.gates = {"u-1": threading.Event(), "u-2": threading.Event()}
        self.failing = False
        self.adapter.get_session_model_settings = self.settings

    async def asyncTearDown(self):
        for gate in self.gates.values():
            gate.set()
        await asyncio.gather(*self.adapter.reading)
        self.folder.cleanup()
        self.assertEqual(self.invalid, [], "every event is as the core's types say")

    def settings(self, source):
        """Hermes's answer, in a worker thread, once the test lets it through."""
        self.gates[source.user_id].wait(5)
        if self.failing == "unusable":
            return None
        if self.failing == "blank":
            # Hermes's getter with no model configured: the session named, its model blank.
            return {"session_key": f"agent:main:marmot:group:c-2:{source.user_id}", "model": "",
                    "provider": "custom", "base_url": ""}
        if self.failing:
            raise RuntimeError("Hermes failed")
        return {"session_key": f"agent:main:marmot:group:c-2:{source.user_id}", "model": f"model-{source.user_id}",
                "provider": "custom", "base_url": "https://example.invalid"}

    async def start(self, message_id, user):
        event = MessageEvent(text="hello", message_type=MessageType.TEXT, source=Source("c-2", user),
                             message_id=message_id)
        await self.adapter.on_processing_start(event)

    async def answered(self, user):
        """Lets Hermes answer the read for `user`, and waits until the adapter has taken it."""
        before = len(self.adapter.reading)
        self.gates[user].set()
        while len(self.adapter.reading) >= before:
            await asyncio.sleep(0.01)

    def shown(self, session):
        return [e["text"] for e in self.sent if e["type"] == "session" and e["session"] == session][-1]

    async def test_overlapping_reads_reach_their_own_sessions(self):
        await self.start("m-a", "u-1")
        await self.start("m-b", "u-2")
        self.assertEqual(len(self.adapter.reading), 2)
        # Alice's read comes back while Bob's turn is the latest.
        await self.answered("u-1")
        await self.answered("u-2")
        self.assertEqual(self.shown("group:c-2:u-1"), "Model: model-u-1, Provider: custom")
        self.assertEqual(self.shown("group:c-2:u-2"), "Model: model-u-2, Provider: custom")

    async def test_each_read_and_its_answer_carry_one_id_of_their_own(self):
        """Two reads of one session may be under way at once, as one at a turn's start and one after a
        `/model`: each answer names its own read, so neither is taken for the other."""
        lines = []
        record = self.adapter.connector.record
        self.adapter.connector.record = lambda line, chat: (lines.append(line), record(line, chat))
        await self.start("m-a", "u-1")
        self.adapter.read_settings(Source("c-2", "u-1"))
        await self.answered("u-1")
        await asyncio.gather(*self.adapter.reading)
        reads = [(line["dir"], line["msg"].get("id")) for line in lines
                 if line["msg"].get("method") == "get_session_model_settings"]
        asked = [r for d, r in reads if d == "out"]
        self.assertEqual(len(set(asked)), 2)
        self.assertEqual(sorted(r for d, r in reads if d == "in"), sorted(asked))

    async def test_a_read_overtaken_by_a_new_session_failed_or_unusable_is_not_kept(self):
        connector = self.adapter.connector
        await self.start("m-a", "u-1")
        # Alice starts a new session while the read of her first one is under way.
        connector.record({"dir": "out", "via": "inbound", "msg": {
            "message_id": "n-1", "chat": "c-2", "chat_type": "group", "user": "u-1", "text": "/new"}}, "c-2")
        connector.record({"dir": "in", "via": "hook", "msg": {"method": "send", "params": {
            "chat_id": "c-2", "content": "✨ Session reset! Starting fresh.", "reply_to": "n-1",
            "metadata": {"notify": True}}}}, "c-2")
        self.assertEqual(self.shown("group:c-2:u-1#2"), "")
        await self.answered("u-1")
        self.assertEqual(self.shown("group:c-2:u-1#2"), "")
        # The new session's first turn asks again; when that fails, the next turn asks once more.
        self.gates["u-1"].clear()
        self.failing = True
        await self.start("m-c", "u-1")
        await self.answered("u-1")
        self.assertEqual(self.shown("group:c-2:u-1#2"), "")
        self.assertTrue(connector.wants_model("group", "c-2", "u-1"))
        # An answer that is no use ends its read too. No read that has ended is kept.
        self.gates["u-1"].clear()
        self.failing = "unusable"
        self.adapter.read_settings(Source("c-2", "u-1"))
        await self.answered("u-1")
        self.assertEqual(self.shown("group:c-2:u-1#2"), "")
        self.assertEqual(connector.chats["c-2"].translator.reads, {})

    async def test_a_first_read_with_no_model_is_asked_again(self):
        """A session's first read that names it but gives a blank model shows nothing, and the next turn
        asks again, as after a read that failed."""
        connector = self.adapter.connector
        self.failing = "blank"
        await self.start("m-a", "u-1")
        await self.answered("u-1")
        self.assertEqual(self.shown("group:c-2:u-1"), "")
        self.assertEqual(connector.chats["c-2"].translator.reads, {})
        self.gates["u-1"].clear()
        self.failing = False
        await self.start("m-b", "u-1")
        await self.answered("u-1")
        self.assertEqual(self.shown("group:c-2:u-1"), "Model: model-u-1, Provider: custom")


class Phrases(unittest.TestCase):
    """Hermes answers a command in text from its catalog: the adapter reads it from Hermes's own `t`."""

    def test_a_phrase_is_hermess_own(self):
        i18n = types.ModuleType("agent.i18n")
        i18n.t = lambda key, **fields: f"{key}|{fields['model']}"
        with tempfile.TemporaryDirectory() as home, mock.patch.dict("os.environ", {"HERMES_HOME": home}), \
                mock.patch.dict(sys.modules, {"agent": types.ModuleType("agent"), "agent.i18n": i18n}):
            adapter = MarmotAdapter({})
            self.assertEqual(adapter.phrase("gateway.model.switched", model="m"), "gateway.model.switched|m")


def stand_in_for_slash_confirm():
    """Hermes's `tools.slash_confirm`, as the pinned commit has it: one confirmation waits in a session,
    a new one replaces it, and `resolve` runs the one it names and no other, once, while it is fresh, by
    Hermes's clock (`time.time`). What its handler gives that is not text comes back as None, as when it
    ran none."""
    module = types.ModuleType("tools.slash_confirm")
    module.waiting, module.DEFAULT_TIMEOUT_SECONDS = {}, 300

    def register(session_key, confirm_id, command, handler, authority=None):
        module.waiting[session_key] = {"confirm_id": confirm_id, "command": command, "handler": handler,
                                       "created_at": time.time(), "authority": authority}

    def get_pending(session_key):
        entry = module.waiting.get(session_key)
        return dict(entry) if entry else None

    def clear_if_stale(session_key, timeout=300):
        entry = module.waiting.get(session_key)
        stale = bool(entry and time.time() - entry["created_at"] > timeout)
        if stale:
            module.waiting.pop(session_key)
        return stale

    async def resolve(session_key, confirm_id, choice, timeout=300):
        entry = module.waiting.get(session_key)
        if not entry or entry["confirm_id"] != confirm_id:
            return None
        module.waiting.pop(session_key)
        if time.time() - entry["created_at"] > timeout:
            return None
        result = await entry["handler"](choice)
        return result if isinstance(result, str) else None

    module.register, module.get_pending, module.clear_if_stale, module.resolve = (
        register, get_pending, clear_if_stale, resolve)
    return module


def stand_in_for_approval_actor(asked):
    """Hermes's `gateway.approval_actor`, as far as a confirmation goes: with an admin list for the chat's
    scope (`group_allow_admin_from` in the platform's `extra`), only an admin may answer, as the answer
    runs an admin-only command. Each check is kept in `asked`."""
    module = types.ModuleType("gateway.approval_actor")

    def slash_confirm_refusal(session_key, confirm_id, actor_id, *, admin_ids=(), extra=None, admitted=True):
        asked.append((session_key, confirm_id, actor_id, extra))
        admins = (extra or {}).get("group_allow_admin_from") or []
        return None if not admins or actor_id in admins else "\0admin-only:new"

    def refusal_text(requester):
        return f"⛔ /{requester.split(':')[-1]} is admin-only here."

    module.slash_confirm_refusal, module.refusal_text = slash_confirm_refusal, refusal_text
    return module


class Clock:
    """Hermes's clock, read in turn: each reading is the next of `readings`, and then the last again."""

    def __init__(self, *readings):
        self.readings = list(readings)

    def __call__(self):
        return self.readings.pop(0) if len(self.readings) > 1 else self.readings[0]


class Confirmations(unittest.IsolatedAsyncioTestCase):
    """The adapter answers Hermes's request to confirm a command by its id, through Hermes's own call
    (D-146): never another confirmation, never one that no longer waits, and never for someone Hermes's
    own check refuses."""

    async def asyncSetUp(self):
        self.module = stand_in_for_slash_confirm()
        self.checks = []
        patch = mock.patch.dict(sys.modules, {"tools": types.ModuleType("tools"), "tools.slash_confirm": self.module,
                                              "gateway.approval_actor": stand_in_for_approval_actor(self.checks)})
        patch.start()
        self.addCleanup(patch.stop)
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.extra = {}
        with mock.patch.dict("os.environ", {"HERMES_HOME": self.folder.name}):
            self.adapter = MarmotAdapter(types.SimpleNamespace(extra=self.extra))
        self.ran = []

    def asks(self, confirm_id, says="✨ Session reset! Starting fresh.", at=0.0, pause=None):
        """Hermes registers a confirmation whose handler, once run, pauses on `pause` if given, as a `/new`
        closing an old session's tools can, before it says `says`."""
        async def handler(choice):
            self.ran.append((confirm_id, choice))
            if pause is not None:
                await pause.wait()
                self.ran.append((confirm_id, "finished"))
            return says
        with mock.patch("time.time", return_value=at):
            self.module.register("agent:main:marmot:dm:c-1", confirm_id, "new", handler)

    async def resolve(self, confirm_id, choice, actor="u-1", now=1.0):
        clock = now if isinstance(now, Clock) else Clock(now)
        with mock.patch("time.time", clock):
            running = self.adapter.resolve_confirm("agent:main:marmot:dm:c-1", confirm_id, choice, actor)
            return None if running is None else await running

    async def test_hermes_has_taken_the_confirmation_when_the_call_returns_and_the_command_runs_on(self):
        """D-146, D-058. The call returns once Hermes has taken the confirmation, before the command it
        confirms finishes: the core is answered at once, and what Hermes says to it comes later."""
        pause = asyncio.Event()
        self.asks("k-1", pause=pause)
        with mock.patch("time.time", return_value=1.0):
            running = self.adapter.resolve_confirm("agent:main:marmot:dm:c-1", "k-1", "once", "u-1")
        self.assertIsNotNone(running)
        self.assertIsNone(self.module.get_pending("agent:main:marmot:dm:c-1"), "Hermes took it")
        self.assertEqual((self.ran, running.done()), ([("k-1", "once")], False), "the command runs on")
        pause.set()
        self.assertEqual(await running, "✨ Session reset! Starting fresh.")
        self.assertEqual(self.ran, [("k-1", "once"), ("k-1", "finished")])

    async def test_only_the_confirmation_named_is_answered(self):
        self.asks("k-1")
        self.asks("k-2")
        self.assertIsNone(await self.resolve("k-1", "once"))
        self.assertEqual(self.ran, [], "a confirmation another replaced runs nothing, nor the other")
        said = await self.resolve("k-2", "cancel")
        self.assertEqual((said, self.ran), ("✨ Session reset! Starting fresh.", [("k-2", "cancel")]))
        self.assertIsNone(await self.resolve("k-2", "once"))
        self.assertEqual(self.ran, [("k-2", "cancel")], "once only")

    async def test_one_that_waited_too_long_is_not_run(self):
        self.asks("k-1")
        self.assertIsNone(await self.resolve("k-1", "once", now=301))
        self.assertEqual((self.ran, self.module.waiting), ([], {}))

    async def test_one_that_expires_on_the_way_to_hermes_is_not_waiting(self):
        """Fresh when the plugin looks, and too old a moment later when Hermes looks: Hermes runs nothing
        and says None, as it would for a handler that said nothing. The plugin's own look comes earlier
        than Hermes's limit, so what it lets through is what Hermes runs."""
        self.asks("k-1")
        self.assertIsNone(await self.resolve("k-1", "once", now=Clock(299.9995, 300.0001)))
        self.assertEqual(self.ran, [])
        # Fresh at each of the plugin's looks, and too old by Hermes's: the plugin looks a few seconds early.
        self.asks("k-2")
        self.assertIsNone(await self.resolve("k-2", "once", now=Clock(299.9995, 299.9996, 300.0001)))
        self.assertEqual(self.ran, [])
        self.assertEqual(self.checks, [], "nothing past the look")
        # Within a few seconds of Hermes's limit the plugin answers nothing, so a moment's stall between
        # its look and Hermes's, such as a second, does not cross Hermes's limit.
        self.asks("k-3")
        self.assertIsNone(await self.resolve("k-3", "once", now=Clock(298.99, 298.99, 300.01)))
        self.assertEqual((self.ran, self.checks), ([], []))

    async def test_one_hermes_finds_too_old_after_the_plugin_let_it_through_gives_no_reply(self):
        """Fresh by the plugin's look, a few seconds early, and too old by Hermes's after a longer stall:
        Hermes runs nothing and says None, as it does for a handler that said nothing, and the plugin
        cannot tell the two apart. It says only that Hermes gave no reply, never that the command ran."""
        self.asks("k-1")
        self.assertEqual(await self.resolve("k-1", "once", now=Clock(294.9, 294.9, 300.01)), "")
        self.assertEqual((self.ran, self.module.waiting), ([], {}), "Hermes ran nothing")

    async def test_a_confirmation_hermes_says_nothing_to_is_still_answered(self):
        """A handler that ran and said nothing, or gave Hermes something other than text: Hermes says None,
        and the plugin says it was answered with no reply."""
        self.asks("k-1", says=None)
        self.assertEqual(await self.resolve("k-1", "once"), "")
        self.assertEqual(self.ran, [("k-1", "once")])
        self.asks("k-2", says=object())
        self.assertEqual(await self.resolve("k-2", "once"), "")

    async def test_which_confirmation_waits_is_read_from_hermes_and_left_as_it_is(self):
        """D-155. The plugin asks Hermes which confirmation it holds in a session: the latest, whatever its
        age, since one Hermes still holds is one a typed answer did not answer. It only looks: Hermes drops
        one that waited too long itself."""
        key = "agent:main:marmot:dm:c-1"
        self.assertIsNone(self.adapter.confirm_waiting(key))
        self.asks("k-1")
        self.asks("k-2")
        with mock.patch("time.time", return_value=300.5):
            self.assertEqual(self.adapter.confirm_waiting(key), "k-2")
        self.assertEqual(self.module.get_pending(key)["confirm_id"], "k-2")
        self.assertEqual(self.ran, [])

    async def test_hermes_own_check_of_who_may_answer_is_asked_first(self):
        """D-146. With an admin list for the chat, Hermes lets only an admin answer, as its own platforms
        ask (`gateway.approval_actor.slash_confirm_refusal`): a person the core lets prompt is refused, and
        the confirmation still waits for someone who may."""
        self.extra["group_allow_admin_from"] = ["u-admin"]
        self.asks("k-1")
        with self.assertRaises(Refusal) as refused:
            await self.resolve("k-1", "once", actor="u-1")
        self.assertEqual((refused.exception.reason, refused.exception.detail), ("not_supported", "⛔ /new is admin-only here."))
        self.assertEqual(self.ran, [])
        self.assertEqual(self.module.get_pending("agent:main:marmot:dm:c-1")["confirm_id"], "k-1", "still waiting")
        self.assertEqual(self.checks, [("agent:main:marmot:dm:c-1", "k-1", "u-1", self.extra)])
        self.assertEqual(await self.resolve("k-1", "once", actor="u-admin"), "✨ Session reset! Starting fresh.")
        self.assertEqual(self.ran, [("k-1", "once")])

    async def test_a_command_that_runs_long_neither_holds_the_core_nor_stops_when_it_goes(self):
        """The core's `answer`, through the adapter's real connection, is answered as soon as Hermes takes
        the confirmation, while the command runs on, and the core going away does not cancel the command
        (D-058)."""
        self.adapter.loop = asyncio.get_running_loop()
        self.adapter.connector.send_event = checked_send(self)
        pause = asyncio.Event()
        self.asks("k-1", pause=pause)
        self.adapter.connector.record({"dir": "in", "via": "hook", "msg": {"method": "send_slash_confirm", "params": {
            "chat_id": "c-1", "title": "/new", "message": "Confirm /new", "session_key": "agent:main:marmot:dm:c-1",
            "confirm_id": "k-1", "metadata": None}}}, "c-1")
        core = AnsweringCore({"request": "r-2", "item": "confirm:k-1", "by": {"id": "u-1", "name": "Alice"},
                              "given": {"questions": [{"question": "q0", "options": ["o0"]}]}})
        socket = str(Path(self.folder.name) / "core.sock")
        server = await asyncio.start_unix_server(core.serve, socket)
        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(server.close)
        self.adapter.core = connection = await CoreConnection.open(socket)
        with mock.patch("time.time", return_value=1.0):
            await connection.hello({"token": "t", "capabilities": {}}, self.adapter.connector.serve)
            answered = await asyncio.wait_for(core.answered, 2)
        self.assertEqual(answered["result"], {}, "answered while the command still runs")
        self.assertEqual(self.ran, [("k-1", "once")])
        await asyncio.wait_for(connection.done(), 2)
        pause.set()
        for _ in range(5):
            await asyncio.sleep(0)
        self.assertEqual(self.ran, [("k-1", "once"), ("k-1", "finished")], "the core going away cancelled nothing")
        self.assertEqual(self.invalid, [])


class AdminChecks(unittest.TestCase):
    """D-151. Before it answers an approval card or an agent's question, the adapter asks Hermes's own
    check of who may answer it (`gateway.approval_actor`), with the chat's Hermes settings, as Hermes's
    own platforms do: someone Hermes refuses is refused with Hermes's words, and nothing is answered."""

    def setUp(self):
        self.asked, self.resolved = [], []
        # Who Hermes's question check refuses, and its words: a fixture, since whom Hermes lets answer a
        # question is its own policy, which this test does not copy.
        self.clarify_refuses = {}
        actor = types.ModuleType("gateway.approval_actor")
        admins = lambda extra: (extra or {}).get("group_allow_admin_from") or []  # noqa: E731

        def approval_refusal(session_key, actor_id, *, admin_ids=(), request_id=None, extra=None, choice=None,
                             admitted=True):
            self.asked.append(("approval", session_key, actor_id, request_id, choice, extra))
            return None if not admins(extra) or actor_id in admins(extra) else "\0admin-only:approve"

        def clarify_refusal(clarify_id, actor_id, *, admin_ids=(), extra=None, admitted=True):
            self.asked.append(("clarify", clarify_id, actor_id, extra))
            return self.clarify_refuses.get(actor_id)

        actor.approval_refusal, actor.clarify_refusal = approval_refusal, clarify_refusal
        actor.refusal_text = lambda r: f"⛔ /{r.split(':')[-1]} is admin-only here." if r.startswith("\0") else f"Only {r} can answer this."
        approval = types.ModuleType("tools.approval")

        def resolve_gateway_approval_card(session_key, choice, request_id, *, actor_id=None, admin_ids=(),
                                          extra=None, admitted=True):
            self.resolved.append(("card", session_key, choice, request_id, actor_id, extra))
            return 1
        approval.resolve_gateway_approval_card = resolve_gateway_approval_card
        clarify = types.ModuleType("tools.clarify_gateway")

        def resolve_gateway_clarify(clarify_id, text):
            self.resolved.append(("clarify", clarify_id, text))
            return True
        clarify.resolve_gateway_clarify = resolve_gateway_clarify
        patch = mock.patch.dict(sys.modules, {"tools": types.ModuleType("tools"), "tools.approval": approval,
                                              "tools.clarify_gateway": clarify, "gateway.approval_actor": actor})
        patch.start()
        self.addCleanup(patch.stop)
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.extra = {}
        with mock.patch.dict("os.environ", {"HERMES_HOME": self.folder.name}):
            self.adapter = MarmotAdapter(types.SimpleNamespace(extra=self.extra))

    def test_an_approval_card_is_answered_only_for_someone_hermes_lets_answer_it(self):
        self.extra["group_allow_admin_from"] = ["u-admin"]
        with self.assertRaises(Refusal) as refused:
            self.adapter.resolve_card("agent:main:marmot:group:c-2:u-1", "once", "rq", "u-2")
        self.assertEqual((refused.exception.reason, refused.exception.detail), ("not_supported", "⛔ /approve is admin-only here."))
        self.assertEqual(self.resolved, [], "nothing answered: the card still waits")
        self.assertEqual(self.asked, [("approval", "agent:main:marmot:group:c-2:u-1", "u-2", "rq", "once", self.extra)])
        self.assertEqual(self.adapter.resolve_card("agent:main:marmot:group:c-2:u-1", "once", "rq", "u-admin"), 1)
        self.assertEqual(self.resolved, [("card", "agent:main:marmot:group:c-2:u-1", "once", "rq", "u-admin", self.extra)],
                         "Hermes's own call is given the chat's settings too")

    def test_a_question_is_answered_only_for_someone_hermes_lets_answer_it(self):
        """Hermes's check is asked with the person and the chat's settings, and decides alone: whom it
        refuses gets its words and nothing is answered; whom it lets, admin or not, answers."""
        self.extra["group_allow_admin_from"] = ["u-admin"]
        self.clarify_refuses["u-2"] = "Alice"
        with self.assertRaises(Refusal) as refused:
            self.adapter.resolve_question("k-1", "blue", "u-2")
        self.assertEqual((refused.exception.reason, refused.exception.detail), ("not_supported", "Only Alice can answer this."))
        self.assertEqual(self.resolved, [], "nothing answered: the question still waits")
        self.assertEqual(self.asked, [("clarify", "k-1", "u-2", self.extra)])
        self.assertTrue(self.adapter.resolve_question("k-1", "blue", "u-3"))
        self.assertEqual(self.resolved, [("clarify", "k-1", "blue")])
        self.assertEqual(self.asked[-1], ("clarify", "k-1", "u-3", self.extra))


class AnsweringCore:
    """The core's side of the socket, on a real Unix socket: it takes the hello, sends one `answer`, keeps
    the plugin's response to it in `answered`, and goes away."""

    def __init__(self, answer):
        self.answer = answer
        self.answered = asyncio.get_running_loop().create_future()

    async def serve(self, reader, writer):
        hello = json.loads(await reader.readline())
        writer.write(json.dumps({"jsonrpc": "2.0", "id": hello["id"], "result": {}}).encode() + b"\n")
        writer.write(json.dumps({"jsonrpc": "2.0", "id": 7, "method": "answer", "params": self.answer}).encode() + b"\n")
        while line := await reader.readline():
            m = json.loads(line)
            if m.get("id") == 7 and "method" not in m:
                self.answered.set_result(m)
                break
        writer.close()


class FakeCore:
    """The core's side of the socket, on a real Unix socket: it takes the hello, and answers each
    `send_file` with `answer(path)`, None for sent or a (reason, detail) refusal."""

    def __init__(self, answer):
        self.answer = answer
        self.asked = []
        self.invalid = []

    async def serve(self, reader, writer):
        hello = json.loads(await reader.readline())
        writer.write(json.dumps({"jsonrpc": "2.0", "id": hello["id"], "result": {}}).encode() + b"\n")
        while line := await reader.readline():
            m = json.loads(line)
            if m.get("method") != "send_file":
                continue
            self.asked.append(m["params"])
            self.invalid += [f"from the plugin: {p}" for p in problems("FromConnector", m)]
            no = self.answer(m["params"]["path"])
            reply = {"jsonrpc": "2.0", "id": m["id"], "result": {}} if no is None else {
                "jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": no[0], "data": {
                    "reason": no[0], "detail": no[1]}}}
            writer.write(json.dumps(reply).encode() + b"\n")


class Files(unittest.IsolatedAsyncioTestCase):
    """What Hermes hands a platform to send a file (`send_document`, `send_image_file`, `send_video`,
    `send_voice`, `send_multiple_images`) becomes the core's `send_file`, one request for each file, and
    the answer goes back to Hermes as its SendResult (D-090). The core decides what may be sent."""

    OUTSIDE = ("not_allowed", "The file is outside the folders the agent may send files from.")
    NOT_WHOLE = ("invalid", "The agent did not give a whole path.")

    async def asyncSetUp(self):
        self.folder = tempfile.TemporaryDirectory()
        with mock.patch.dict("os.environ", {"HERMES_HOME": self.folder.name}):
            self.adapter = MarmotAdapter({})
        self.adapter.loop = asyncio.get_running_loop()
        self.adapter.connector.send_event = checked_send(self)
        self.fake = FakeCore(lambda path: self.NOT_WHOLE if not path.startswith("/") else
                             self.OUTSIDE if path.startswith("/etc/") else None)
        socket = str(Path(self.folder.name) / "core.sock")
        self.server = await asyncio.start_unix_server(self.fake.serve, socket)
        self.adapter.core = self.core = await CoreConnection.open(socket)
        await self.adapter.core.hello({"token": "t", "capabilities": {}}, self.adapter.connector.serve)

    async def asyncTearDown(self):
        self.core.close()
        await self.core.done()
        self.server.close()
        await self.server.wait_closed()
        self.folder.cleanup()
        self.assertEqual(self.invalid, [], "every event is as the core's types say")
        self.assertEqual(self.fake.invalid, [], "every send_file is as the core's types say")

    def words(self):
        return [e["text"] for e in self.sent if e["type"] == "message"]

    async def test_a_file_is_sent_and_hermes_is_told(self):
        result = await self.adapter.send_document(chat_id="c-1", file_path="/work/report.pdf")
        self.assertEqual(self.fake.asked, [{"chat": "c-1", "path": "/work/report.pdf"}])
        self.assertTrue(result.success)
        self.assertEqual(self.words(), [])

    async def test_a_refused_file_fails_with_the_cores_reason_and_hermes_adds_no_notice_of_its_own(self):
        result = await self.adapter.send_image_file(chat_id="c-1", image_path="/etc/passwd")
        self.assertFalse(result.success)
        self.assertEqual(result.error, self.OUTSIDE[1])
        # The core shows its own refused notice in the chat; Hermes's would name the file.
        self.assertEqual(result.raw_response, {"failure_notice_sent": True})

    async def test_a_batch_sends_each_file_once_with_one_caption_as_the_agents_words(self):
        images = [("file:///work/one%20chart.png", ""), ("file:///work/two.png", "Two charts"),
                  ("file:///etc/three.png", "Another caption")]
        result = await self.adapter.send_multiple_images(chat_id="c-1", images=images)
        self.assertEqual([a["path"] for a in self.fake.asked], ["/work/one chart.png", "/work/two.png", "/etc/three.png"])
        # One sent is enough for Hermes to count the batch delivered.
        self.assertTrue(result.success)
        self.assertEqual(self.words(), ["Two charts"])

    async def test_a_path_that_is_not_whole_goes_as_it_is_and_the_core_refuses_it(self):
        # Hermes hands a platform only whole paths, once its own checks resolved them: no folder of
        # Hermes's is guessed at for one that is not, from its environment or the plugin's own.
        with mock.patch.dict("os.environ", {"TERMINAL_CWD": "/work/project"}):
            video = await self.adapter.send_video(chat_id="c-1", video_path="out/clip.mp4", caption="The clip")
            voice = await self.adapter.send_voice(chat_id="c-1", audio_path="~/notes.ogg")
        self.assertEqual([a["path"] for a in self.fake.asked], ["out/clip.mp4", "~/notes.ogg"])
        for result in (video, voice):
            self.assertFalse(result.success)
            self.assertEqual(result.raw_response, {"failure_notice_sent": True})
        self.assertEqual(self.words(), ["The clip"])

    async def test_an_image_on_the_web_is_left_to_hermes(self):
        result = await self.adapter.send_multiple_images(chat_id="c-1", images=[("https://example.invalid/a.png", "")])
        self.assertEqual(self.fake.asked, [])
        self.assertTrue(result.success)
        self.assertEqual(self.words(), ["https://example.invalid/a.png"])

    async def test_with_no_core_nothing_is_sent_and_hermes_says_so(self):
        self.adapter.core.close()
        self.adapter.core = None
        result = await self.adapter.send_document(chat_id="c-1", file_path="/work/report.pdf")
        self.assertFalse(result.success)
        self.assertNotEqual(result.raw_response, {"failure_notice_sent": True})

    async def test_a_send_from_another_thread_reaches_the_core(self):
        def elsewhere():
            return asyncio.run(self.adapter.send_document(chat_id="c-1", file_path="/work/a.txt"))

        result = await asyncio.to_thread(elsewhere)
        self.assertTrue(result.success)
        self.assertEqual(self.fake.asked, [{"chat": "c-1", "path": "/work/a.txt"}])


class Diagnostics(unittest.TestCase):
    def test_the_plugins_lines_go_to_its_own_file_and_nothing_else_does(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "plugin.log"
            with mock.patch.dict("os.environ", {"MARMOT_LOG": str(path)}), self.assertLogs("marmot_hermes"):
                MarmotAdapter.warn("the core closed the socket")
                logging.getLogger("gateway").warning("marmot: what Hermes logs")
            lines = path.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 1)
            self.assertTrue(lines[0].endswith(" marmot: the core closed the socket"))


def registered_platform():
    """The platform callbacks the plugin registers with Hermes."""
    platform = {}
    adapter_module.register(types.SimpleNamespace(
        register_hook=lambda name, hook: None,
        register_platform=lambda **kwargs: platform.update(kwargs),
        platform_actions=object()))
    return platform


class Home(unittest.TestCase):
    """Where the core's socket is: MARMOT_AGENT_HOME, as the container sets it, or else the platform's
    `home` setting, as the installer writes it into the person's own Hermes."""

    def adapter(self, config, variable=None):
        with tempfile.TemporaryDirectory() as folder, mock.patch.dict("os.environ", {"HERMES_HOME": folder}):
            os.environ.pop("MARMOT_AGENT_HOME", None)
            if variable:
                os.environ["MARMOT_AGENT_HOME"] = variable
            return MarmotAdapter(config)

    def test_the_setting_names_the_home(self):
        config = types.SimpleNamespace(extra={"home": "/agents/a/home"})
        self.assertEqual(self.adapter(config).home, Path("/agents/a/home"))

    def test_the_environment_comes_first(self):
        config = types.SimpleNamespace(extra={"home": "/agents/a/home"})
        self.assertEqual(self.adapter(config, "/run/marmot-agent").home, Path("/run/marmot-agent"))

    def test_the_registered_plugin_is_enabled_by_a_configured_home(self):
        platform = registered_platform()
        with tempfile.TemporaryDirectory() as folder, \
                mock.patch.dict("os.environ", {"HERMES_HOME": folder}):
            os.environ.pop("MARMOT_AGENT_HOME", None)
            config = types.SimpleNamespace(extra={"home": folder})
            self.assertTrue(platform["is_connected"](config))
            self.assertTrue(platform["validate_config"](config))
            (Path(folder) / "connector.token").write_text("a-token\n", encoding="utf-8")
            self.assertTrue(platform["is_connected"](config))
            self.assertTrue(platform["validate_config"](config))
            os.environ["MARMOT_AGENT_HOME"] = folder
            self.assertTrue(platform["validate_config"](types.SimpleNamespace(extra={})))

    def test_the_registered_plugin_is_disabled_without_a_home(self):
        platform = registered_platform()
        with mock.patch.dict("os.environ", {"HERMES_HOME": "/"}):
            os.environ.pop("MARMOT_AGENT_HOME", None)
            config = types.SimpleNamespace(extra={})
            with self.assertLogs("marmot_hermes", "WARNING") as logged:
                self.assertFalse(platform["validate_config"](config))
            self.assertEqual(logged.output,
                             ["WARNING:marmot_hermes:marmot: could not connect to the core (no home is configured)"])
            self.assertFalse(platform["is_connected"](config))


class Hello(unittest.IsolatedAsyncioTestCase):
    async def test_the_hello_is_what_the_core_reads(self):
        """The hello the adapter gives, against the core's own schema (`fixtures/socket`)."""
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            (home / "socket").mkdir()
            (home / "connector.token").write_text("a-token\n", encoding="utf-8")
            heard = asyncio.get_running_loop().create_future()

            async def core(reader, writer):
                heard.set_result(json.loads(await reader.readline()))
                writer.close()

            server = await asyncio.start_unix_server(core, str(home / "socket" / "marmot-agent.sock"))
            with mock.patch.dict("os.environ", {"HERMES_HOME": folder, "MARMOT_AGENT_HOME": folder}):
                adapter = MarmotAdapter({})
            running = asyncio.ensure_future(adapter.run_core())
            try:
                hello = await asyncio.wait_for(heard, 5)
            finally:
                running.cancel()
                server.close()
            self.assertEqual(hello["params"]["token"], "a-token")
            self.assertEqual(problems("FromConnector", hello), [])

    async def test_a_registered_adapter_connects_when_the_core_starts_later(self):
        """A missing token does not stop Hermes starting the adapter; its retry loop waits for the core."""
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            platform = registered_platform()
            config = types.SimpleNamespace(extra={"home": folder})
            with mock.patch.dict("os.environ", {"HERMES_HOME": folder}):
                os.environ.pop("MARMOT_AGENT_HOME", None)
                self.assertTrue(platform["validate_config"](config))
                self.assertTrue(platform["is_connected"](config))
                adapter = platform["adapter_factory"](config)
            heard = asyncio.get_running_loop().create_future()
            writers = []

            async def core(reader, writer):
                writers.append(writer)
                heard.set_result(json.loads(await reader.readline()))

            server = None
            with mock.patch.object(adapter_module, "RECONNECT_SECONDS", 0.01), \
                    self.assertLogs("marmot_hermes", "WARNING") as logged:
                running = asyncio.ensure_future(adapter.run_core())
                try:
                    await asyncio.sleep(0.03)
                    self.assertFalse(heard.done(), "the adapter retries before the core starts")
                    (home / "socket").mkdir()
                    server = await asyncio.start_unix_server(core, str(home / "socket" / "marmot-agent.sock"))
                    (home / "connector.token").write_text("a-token\n", encoding="utf-8")
                    hello = await asyncio.wait_for(heard, 5)
                finally:
                    running.cancel()
                    await asyncio.wait([running])
                    for writer in writers:
                        writer.close()
                        await writer.wait_closed()
                    if server is not None:
                        server.close()
                        await server.wait_closed()
            self.assertEqual(hello["params"]["token"], "a-token")
            self.assertEqual(problems("FromConnector", hello), [])
            self.assertEqual(logged.output, [
                "WARNING:marmot_hermes:marmot: could not connect to the core (its token could not be read: ENOENT)"])

    async def test_each_connection_starts_from_what_its_core_knows(self):
        """When a connection goes, the connector forgets what that core was told, before the next hello."""
        with tempfile.TemporaryDirectory() as folder:
            home = Path(folder)
            (home / "socket").mkdir()
            (home / "connector.token").write_text("a-token\n", encoding="utf-8")
            hellos = asyncio.Queue()

            async def core(reader, writer):
                hello = json.loads(await reader.readline())
                writer.write(json.dumps({"jsonrpc": "2.0", "id": hello["id"], "result": {}}).encode() + b"\n")
                await writer.drain()
                await hellos.put(gone.call_count)
                writer.close()

            server = await asyncio.start_unix_server(core, str(home / "socket" / "marmot-agent.sock"))
            with mock.patch.dict("os.environ", {"HERMES_HOME": folder, "MARMOT_AGENT_HOME": folder}):
                adapter = MarmotAdapter({})
            gone = mock.Mock()
            adapter.connector.core_gone = gone
            with mock.patch.object(adapter_module, "RECONNECT_SECONDS", 0.01):
                running = asyncio.ensure_future(adapter.run_core())
                try:
                    first = await asyncio.wait_for(hellos.get(), 5)
                    second = await asyncio.wait_for(hellos.get(), 5)
                finally:
                    running.cancel()
                    server.close()
            self.assertEqual((first, second), (0, 1))


class Connecting(unittest.IsolatedAsyncioTestCase):
    """The plugin while no core takes it (#585): what its log says, and how long it waits between two tries. The core
    is a stand-in on a real Unix socket, which closes each connection once it has answered the hello. The waits take no
    time: each is over once the test has seen it."""

    async def asyncSetUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.token = Path(folder.name) / "connector.token"
        self.socket = Path(folder.name) / "socket" / "marmot-agent.sock"
        self.socket.parent.mkdir()
        with mock.patch.dict("os.environ", {"HERMES_HOME": folder.name, "MARMOT_AGENT_HOME": folder.name}):
            self.adapter = MarmotAdapter({})
        self.waits = asyncio.Queue()

        async def sleep(seconds):
            self.waits.put_nowait(seconds)
            await self.waits.join()

        self.enterContext(mock.patch.object(adapter_module.asyncio, "sleep", sleep))
        self.log = self.enterContext(self.assertLogs("marmot_hermes", "INFO")).output

    async def asyncTearDown(self):
        """The plugin stops, and a try it had under way is over."""
        self.running.cancel()
        await asyncio.wait([self.running])
        self.server.close()
        await self.server.wait_closed()

    def plugin_starts(self):
        self.running = asyncio.ensure_future(self.adapter.run_core())

    async def wait(self):
        """Lets the plugin's next wait go by, and returns how many seconds it is."""
        seconds = await asyncio.wait_for(self.waits.get(), 5)
        self.waits.task_done()
        return seconds

    async def core_starts(self):
        async def serve(reader, writer):
            await reader.readline()
            if self.answer:
                writer.write(json.dumps({"jsonrpc": "2.0", "id": 1, **self.answer}).encode() + b"\n")
            writer.close()

        self.server = await asyncio.start_unix_server(serve, self.socket)

    async def fails(self, why):
        """At least three more tries fail, and the log says why, once."""
        for _ in range(4):
            await self.wait()
        self.assertEqual(self.log, [f"WARNING:marmot_hermes:marmot: could not connect to the core ({why})"])
        self.log.clear()

    async def test_the_log_says_why_by_kind_only_and_again_only_when_that_changes(self):
        """In the OpenClaw plugin's words (`docs/design/drivers.md`)."""
        self.plugin_starts()
        await self.fails("its token could not be read: ENOENT")
        self.token.write_text("a-token\n", encoding="utf-8")
        await self.fails("its socket could not be opened: ENOENT")
        self.answer = {"error": {"code": -32001, "message": "the core speaks marmot.agent-control.v3"}}
        await self.core_starts()
        await self.fails("it speaks another protocol version")
        for answer, why in (({"error": {"code": -32002, "message": "not this agent's token"}}, "it refused the token"),
                            ({"error": {"code": -32602, "message": "capabilities missing or invalid"}},
                             "it refused the hello: -32602"),
                            ({"error": "no code"}, "the core refused the hello"),
                            ({}, "the connection closed")):
            self.answer = answer
            await self.fails(why)

        # A connection that worked is over, and the next try fails as the last one did.
        self.answer = {"result": {}}
        await self.wait()
        self.answer = {}
        await self.wait()
        self.assertEqual(self.log, ["INFO:marmot_hermes:marmot: connected to the core",
                                    "WARNING:marmot_hermes:marmot: the core closed the socket",
                                    "WARNING:marmot_hermes:marmot: could not connect to the core (the connection closed)"])

    async def test_whatever_goes_wrong_is_a_reason_and_another_try_and_only_a_stop_ends_them(self):
        self.answer = {"error": {"code": -32002, "message": "not this agent's token"}}
        await self.core_starts()
        self.token.write_bytes(b"\xff\xfe no text")
        self.plugin_starts()
        await self.fails("it refused the token")
        for error in (OSError("AF_UNIX path too long"), RuntimeError(self.socket)):
            with mock.patch.object(adapter_module.CoreConnection, "open", side_effect=error):
                await self.fails(type(error).__name__)
        self.running.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await self.running

    async def test_a_core_that_does_not_answer_the_hello_is_a_reason_and_another_try(self):
        async def silent(reader, writer):
            try:
                await reader.readline()
                await reader.read()
            finally:
                writer.close()

        self.server = await asyncio.start_unix_server(silent, self.socket)
        self.token.write_text("a-token\n", encoding="utf-8")
        with mock.patch.object(adapter_module, "HELLO_TIMEOUT_SECONDS", 0.01):
            self.plugin_starts()
            await self.fails("the core did not answer the hello")

    async def test_the_longer_the_core_is_away_the_less_often_the_plugin_tries(self):
        """For two minutes every two seconds, so the agent is back as soon as the core is after an upgrade."""
        self.plugin_starts()
        waits = [await self.wait() for _ in range(1200)]
        self.assertEqual(waits[:66], [2] * 60 + [4, 8, 16, 30, 30, 30])
        self.assertEqual(set(waits[66:]), {30}, "also after a night")
        # A connection that worked starts this again.
        self.token.write_text("a-token\n", encoding="utf-8")
        self.answer = {"result": {}}
        await self.core_starts()
        async with asyncio.timeout(5):
            while "INFO:marmot_hermes:marmot: connected to the core" not in self.log:
                wait = await self.wait()
        self.answer = {}
        self.assertEqual([wait, await self.wait(), await self.wait()], [2, 2, 2])


class Reach(unittest.IsolatedAsyncioTestCase):
    """From where Hermes's own tools and commands reach the agent's other chats (D-222, D-230). Each prompt comes as
    the core sends it, and its run asks the hook the plugin registered, from a worker thread, as Hermes does. The
    owner is `u-1`."""

    TOOLS = ("session_search", "cronjob_manage", "cronjob", "kanban_list")

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = folder.name
        self.load(adapter_module)
        self.adapter = self.made()
        self.numbers = itertools.count(1)
        self.ran = []  # the text of each message Hermes was handed

    def load(self, module):
        """Hermes loads the plugin. It says which adapter of a platform runs now for a chat, or that none does."""
        def resolve(platform, chat_id="", thread_id=""):
            if self.adapter and platform == "marmot" and chat_id:
                return self.adapter, None
            return None, {"ok": False, "error": "adapter_not_registered"}

        self.registered = {}
        module.register(types.SimpleNamespace(
            register_hook=self.registered.__setitem__, register_platform=lambda **platform: self.registered.update(platform),
            platform_actions=types.SimpleNamespace(_resolve_adapter=resolve)))

    def made(self):
        with mock.patch.dict("os.environ", {"HERMES_HOME": self.home}):
            adapter = self.registered["adapter_factory"]({})
        adapter.connector.send_event = lambda event: None
        adapter.build_source = lambda **source: Source(source["chat_id"], source["user_id"], source["chat_type"])
        adapter.run_message = self.run_message
        return adapter

    def refused(self, *tools, **args):
        """Which of these tools the plugin does not let run with these arguments, where this is called."""
        said = {tool: self.registered["pre_tool_call"](tool_name=tool, args=args, task_id="t", session_id="s") for tool in tools}
        self.assertTrue(all(no is None or (no["action"] == "block" and no["message"]) for no in said.values()), said)
        return [tool for tool, no in said.items() if no is not None]

    def bind(self, platform, chat, sender):
        """Hermes binds the chat and the sender for a turn. One before v0.23.1 names no sender."""
        bound = {"HERMES_SESSION_PLATFORM": platform, "HERMES_SESSION_CHAT_ID": chat, "HERMES_SESSION_ACTOR_ID": sender}
        BOUND.set({name: value for name, value in bound.items() if value is not None})

    async def run_message(self, event):
        """Hermes binds nothing for what a `/bg` or a `/review` starts. All that a message starts, also a turn's
        helpers, keeps the context that `running` holds, and may run on when the message has long been answered."""
        self.ran.append(event.text)
        if not event.text.startswith(("/bg", "/review")):
            self.bind("marmot", event.source.chat_id, event.source.user_id)
            TURN.set(event)
        self.event, self.running = event, contextvars.copy_context()
        return await asyncio.to_thread(self.refused, *self.TOOLS, "terminal")

    async def prompt(self, chat, text="What did we plan?", by="u-1", owners=False):
        """What is refused in the run of one prompt from the core. `owners` is whether the core says that the owner
        wrote it in their own two-person chat, or the fields in which it says so."""
        params = {"message": f"m-{next(self.numbers)}", "chat": {"id": chat, "group": not owners},
                  "sender": {"id": by, "name": "Alice"}, "text": text, "attachments": []}
        params |= dict.fromkeys(("owners_chat", "from_owner") if owners is True else owners or (), True)
        self.assertEqual(problems("FromCore", {"jsonrpc": "2.0", "id": 1, "method": "prompt", "params": params}), [])
        await self.adapter.connector.serve("prompt", params)
        return await self.adapter.task

    async def test_only_the_owners_own_chat_reaches_the_others(self):
        for text in ("What did we plan?", "/bg Find what we planned"):
            self.assertEqual(await self.prompt("c-1", text, owners=True), [])
            self.assertEqual(await self.prompt("c-2", text), list(self.TOOLS), "a group, or a chat with somebody else")
            # Somebody joined the owner's chat. An older core says nothing either.
            self.assertEqual(await self.prompt("c-1", text), list(self.TOOLS))
            # A core built between D-222 and D-224 says this of what somebody else wrote there, too.
            self.assertEqual(await self.prompt("c-1", text, by="u-2", owners=["owners_chat"]), list(self.TOOLS))

    async def test_from_the_owners_own_chat_a_job_posts_in_no_other_marmot_chat(self):
        """Hermes takes a job's targets as a list, or in one text with commas between them."""
        await self.prompt("c-1", owners=True)
        self.bind("marmot", "c-1", "u-1")
        for given in ("deliver", "failure_deliver"):
            for to in (None, "", "origin", "local", "marmot:c-1", "all", "origin, telegram:7", ["marmot:c-1", "telegram"]):
                self.assertEqual(self.refused("cronjob_manage", **{given: to}), [], f"{given} {to}")
            for to in ("marmot:c-2", "marmot:Team", "marmot", "origin, Marmot:c-2", ["local", "marmot:c-2"], ["origin,marmot:c-2"]):
                self.assertEqual(self.refused("cronjob_manage", **{given: to}), ["cronjob_manage"], f"{given} {to}")

    async def test_a_run_goes_by_what_the_core_said_last(self):
        for text in ("What did we plan?", "/bg Find what we planned"):
            await self.prompt("c-1", text, owners=True)
            running = self.running
            self.assertEqual(running.run(self.refused, "session_search"), [])
            await self.prompt("c-1")
            self.assertEqual(running.run(self.refused, "session_search"), ["session_search"], "somebody joined")
            await self.prompt("c-1", owners=True)
            self.assertEqual(running.run(self.refused, "session_search"), [], "they left")
            self.adapter.connector.core_gone()
            self.assertEqual(running.run(self.refused, "session_search"), ["session_search"], "the core has gone")

    async def test_what_somebody_else_started_there_reaches_none_once_they_have_left(self):
        """The owner has written there again, alone with the agent. What each of the two started runs on: a turn and
        its helper, what a `/bg` started, and the reviewer of a `/review`."""
        for text in ("What did we plan?", "/bg Find what we planned", "/review what we planned"):
            await self.prompt("c-1", text, by="u-2")
            theirs = self.running
            await self.prompt("c-1", text, owners=True)
            self.assertEqual(theirs.run(self.refused, *self.TOOLS), list(self.TOOLS), text)
            self.assertEqual(self.running.run(self.refused, *self.TOOLS), [], text)

    async def test_a_turn_that_took_in_somebody_elses_message_reaches_none(self):
        await self.prompt("c-1", owners=True)
        turn, running = self.event, self.running
        await self.prompt("c-1", "And when?", by="u-2")
        turn.absorb_turn_input(self.event)
        await self.prompt("c-1", owners=True)
        self.assertEqual(running.run(self.refused, *self.TOOLS), list(self.TOOLS))

    async def test_a_turn_goes_by_its_own_chat_and_sender_whatever_started_it(self):
        """Hermes starts a turn by itself to bring a helper's result, and for a goal, a heartbeat or a loop, and says
        whose it is. No message led to it, or any one: its poller keeps the context of the message that started it."""
        started = {"no message": contextvars.copy_context()}
        for chat, by, owners in (("c-2", "u-1", False), ("c-1", "u-2", False), ("c-1", "u-1", True)):
            await self.prompt(chat, "/bg Find what we planned", by=by, owners=owners)
            started[f"{by} in {chat}"] = self.running
        for led_by, running in started.items():
            for platform, chat, sender, refused in (
                    ("marmot", "c-1", "u-1", []), ("marmot", "c-1", "u-2", ["session_search"]),
                    ("marmot", "c-1", "", ["session_search"]), ("marmot", "c-1", None, ["session_search"]),
                    ("marmot", "c-2", "u-1", ["session_search"]), ("telegram", "7", "u-2", [])):
                running.run(self.bind, platform, chat, sender)
                self.assertEqual(running.run(self.refused, "session_search"), refused,
                                 f"{platform} {chat} {sender}, started from {led_by}")

    async def test_the_adapter_that_runs_says_whose_chat_it_is(self):
        """Hermes keeps one for each of its profiles, and may make a new one. Each has a core of its own, and two
        cores count their chats alike: the one's `c-1` is not the other's."""
        await self.prompt("c-1", owners=True)
        first, self.adapter = self.adapter, self.made()
        for text in ("What did we plan?", "/bg Find what we planned"):
            self.assertEqual(await self.prompt("c-1", text), list(self.TOOLS))
        self.adapter = first
        self.bind("marmot", "c-1", "u-1")
        self.assertEqual(self.refused(*self.TOOLS), [])
        self.adapter = None
        self.assertEqual(self.refused(*self.TOOLS), list(self.TOOLS), "none runs, so nobody says")

    async def test_a_plugin_loaded_anew_keeps_to_the_same_rule(self):
        """Hermes may load its plugins again while it runs. The adapter stays that of the copy it was made by."""
        spec = importlib.util.find_spec("marmot_hermes.adapter")
        again = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(again)
        self.load(again)
        for text in ("What did we plan?", "/bg Find what we planned"):
            self.assertEqual(await self.prompt("c-1", text, owners=True), [])
            self.assertEqual(await self.prompt("c-2", text), list(self.TOOLS))

    async def test_what_does_not_come_from_marmot_is_left_as_it_is(self):
        await self.prompt("c-2")
        self.assertEqual(self.refused(*self.TOOLS), [], "a scheduled job, or the command line")
        self.bind("telegram", "7", "u-2")
        self.assertEqual(self.refused(*self.TOOLS), [])

    async def test_a_typed_command_that_reaches_them_is_refused(self):
        far = ("/kanban list", "/Kanban@hermes list", "/tasks", "/bp reminder", "/suggest", "/queue /agents",
               '/loop 10m "/kanban list"', "@file:/work/notes.md /kanban list")
        for text in far:
            with self.assertRaises(Refusal) as no:
                await self.prompt("c-2", text)
            self.assertEqual((no.exception.reason, no.exception.detail), ("not_supported", adapter_module.ONLY_THERE))
        self.assertEqual(self.ran, [])
        near = ("What does /kanban do?", "/queue Read docs/kanban", "/status")
        for text in near:
            await self.prompt("c-2", text)
        for text in far:
            await self.prompt("c-1", text, owners=True)
        self.assertEqual(self.ran, [*near, *far])


class WithCore(unittest.IsolatedAsyncioTestCase):
    """The adapter keeps its own connection here (`run_core`), to a stand-in core on a real Unix socket that comes
    and goes."""

    async def asyncSetUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        home = Path(folder.name)
        (home / "socket").mkdir()
        (home / "connector.token").write_text("a-token\n", encoding="utf-8")
        self.path = str(home / "socket" / "marmot-agent.sock")
        with mock.patch.dict("os.environ", {"HERMES_HOME": folder.name, "MARMOT_AGENT_HOME": folder.name}):
            self.adapter = MarmotAdapter({})
        self.adapter.loop = asyncio.get_running_loop()
        self.logged, self.invalid = [], []
        self.adapter.warn = self.logged.append
        soon = mock.patch.object(adapter_module, "RECONNECT_SECONDS", 0.01)
        soon.start()
        self.addCleanup(soon.stop)
        self.running = asyncio.ensure_future(self.adapter.run_core())
        await self.core_starts()

    async def asyncTearDown(self):
        self.running.cancel()
        await self.core_goes()
        self.assertEqual(self.invalid, [], "every message is as the core's types say")

    async def until(self, true):
        async with asyncio.timeout(5):
            while not true():
                await asyncio.sleep(0.001)

    async def core_starts(self, answers=True):
        """A core starts, and has the adapter's hello. `heard` holds the events this one is sent."""
        self.heard, greeted = [], asyncio.Event()

        async def serve(reader, writer):
            hello = json.loads(await reader.readline())
            if answers:
                writer.write(json.dumps({"jsonrpc": "2.0", "id": hello["id"], "result": {}}).encode() + b"\n")
            greeted.set()
            while line := await reader.readline():
                # The core passes over a line with `NaN` or `Infinity` in it, which is not JSON. Python reads one.
                m = json.loads(line, parse_constant=self.invalid.append)
                self.invalid += problems("FromConnector", m)
                self.heard.append(m["params"])
            writer.close()

        self.server = await asyncio.start_unix_server(serve, self.path)
        await asyncio.wait_for(greeted.wait(), 5)
        if answers:
            await self.until(lambda: self.adapter.core is not None)

    async def core_goes(self):
        """The core stops, and the adapter has seen it go."""
        self.server.close()
        self.server.close_clients()
        await self.server.wait_closed()
        await self.until(lambda: self.adapter.core is None)

    async def shown(self):
        """All a chat was shown since the core started, but for the session items: up to a message sent now."""
        await self.adapter.send(chat_id="c-1", content="The last message.")
        await self.until(lambda: any(e["text"] == "The last message." for e in self.heard))
        return [(e["type"], e["text"]) for e in self.heard if e["type"] != "session"][:-1]


class CoreAway(WithCore):
    """What Hermes sends while no core is connected, as while one restarts, reaches no chat. Hermes is told that
    it failed and may be sent again, and what it sends again once a core is back is shown, once."""

    async def test_a_message_sent_while_the_core_is_away_fails_and_is_shown_once_when_sent_again(self):
        """Hermes sends a reply that failed once more, in the same words. The turn it answers is closed by then:
        the core that went closed it (D-070)."""
        asked = MessageEvent(text="hello", message_type=MessageType.TEXT, source=Source("c-1", "u-1"),
                             message_id="m-1")
        reply = {"chat_id": "c-1", "content": "The answer.", "reply_to": "m-1", "metadata": {"notify": True}}
        await self.adapter.on_processing_start(asked)
        await self.core_goes()
        failed = await self.adapter.send(**reply)
        self.assertEqual((failed.success, failed.retryable), (False, True))
        self.assertIn("a message was not sent: no core is connected", self.logged)
        self.assertNotIn("The answer.", " ".join(self.logged), "a log holds no message text (D-071)")
        await self.core_starts()
        self.assertTrue((await self.adapter.send(**reply)).success)
        await self.adapter.on_processing_complete(asked, "success")
        self.assertEqual(await self.shown(), [("message", "The answer.")])
        self.assertEqual((self.heard[0]["turn"], self.heard[0]["body"]["phase"]), ("m-1", "final"))

    async def test_a_core_is_there_from_its_answer_to_the_hello_until_its_connection_closes(self):
        """A connection that just closed is no core, though the adapter has not taken note of it yet. Nor is an
        open one enough: a core that cannot start closes it without an answer (#284)."""
        self.adapter.core.close()
        self.assertFalse((await self.adapter.send(chat_id="c-1", content="The answer.")).success)
        await self.core_goes()
        await self.core_starts(answers=False)
        self.assertFalse((await self.adapter.send(chat_id="c-1", content="The answer.")).success)

    async def test_an_approval_asked_while_the_core_is_away_fails_and_is_not_shown_later(self):
        """A card nobody saw is not shown to the next core, not even as closed when its turn ends."""
        asked = MessageEvent(text="hello", message_type=MessageType.TEXT, source=Source("c-1", "u-1"),
                             message_id="m-1")
        await self.adapter.on_processing_start(asked)
        await self.core_goes()
        failed = await self.adapter._send_exec_approval_prompt({
            "chat_id": "c-1", "session_key": "agent:main:marmot:group:c-1:u-1", "command": "rm -rf build",
            "request_id": "rq-1", "actions": [["Allow Once", "once", "primary"], ["Deny", "deny", "danger"]]})
        self.assertFalse(failed.success)
        await self.core_starts()
        await self.adapter.on_processing_complete(asked, "success")
        self.assertEqual(await self.shown(), [])

    async def test_a_request_to_confirm_nobody_saw_is_shown_as_the_text_hermes_sends_again(self):
        """Hermes hands over a request to confirm a command twice: as a request, and then as text, which the
        plugin does not show beside it. When no core was there for the request, the text is all there is to show."""
        await self.core_goes()
        text = {"chat_id": "c-1", "content": "⚠️ **Confirm /new**", "reply_to": "n-1", "metadata": {"notify": True}}
        await self.adapter.send_slash_confirm(chat_id="c-1", title="/new", message=text["content"],
                                              session_key="agent:main:marmot:dm:c-1", confirm_id="k-1")
        self.assertFalse((await self.adapter.send(**text)).success)
        await self.core_starts()
        self.assertTrue((await self.adapter.send(**text)).success)
        self.assertEqual([words for _, words in await self.shown()], [text["content"]])


class Unexpected(WithCore):
    """Hermes's own call on the platform goes on whatever it hands over, and whatever becomes of it here (#512)."""

    async def test_a_message_is_shown_whatever_kind_of_value_its_fields_hold(self):
        class Odd(enum.Enum):
            ONE = object()

        message = {"chat_id": "c-1", "content": "Hello.", "reply_to": "m-1", "metadata": {"notify": True}}
        # A line of the socket can hold neither half of a character nor a number that is none.
        values = (None, True, 7, 0.5, *map(float, ("nan", "inf", "-inf")), "", "\ud800", b"x", [], ["x"], {},
                  {"notify": {"x": object()}}, object(), Odd.ONE)
        with self.assertNoLogs("marmot_hermes", "WARNING"):
            for name in (*message, "of_a_later_hermes"):
                for value in values:
                    with self.subTest(field=name, value=type(value).__name__):
                        self.assertTrue((await self.adapter.send(**{**message, name: value})).success)
            await self.shown()
        here = [e for e in self.heard if e["type"] == "message" and e["chat"] == "c-1"]
        self.assertEqual(len(here), 4 * len(values) + 1, "all but those for another chat, and the last message")
        self.assertEqual(self.logged, [])

    async def test_a_message_that_cannot_be_translated_is_a_line_in_the_log_and_the_next_is_shown(self):
        asked = MessageEvent(text="hello", message_type=MessageType.TEXT, source=Source("c-1", "u-1"),
                             message_id="m-1")
        await self.adapter.on_processing_start(asked)
        with mock.patch.object(Translator, "send", side_effect=TypeError("The words of a message.")), \
                self.assertLogs("marmot_hermes") as log:
            lost = await self.adapter.send(chat_id="c-1", content="The words of a message.", reply_to="m-1")
        self.assertTrue(lost.success)
        # Its kind and the error's, and no value (D-071).
        self.assertEqual(log.output, ["WARNING:marmot_hermes:marmot: a line could not be translated (send, TypeError)"])
        await self.adapter.send(chat_id="c-1", content="The answer.", reply_to="m-1", metadata={"notify": True})
        self.assertEqual(await self.shown(), [("turn", ""), ("message", "The answer.")])
        answer = next(e for e in self.heard if e["type"] == "message")
        self.assertEqual((answer["turn"], answer["body"]["phase"]), ("m-1", "final"))


class InboundAttachments(unittest.IsolatedAsyncioTestCase):
    """Inbound attachments from the core reach Hermes on MessageEvent.media_urls / media_types."""

    async def test_inject_passes_staged_attachments_and_refuses_missing_files(self):
        self.assertEqual(adapter_module.CAPABILITIES["files_in"], "any")
        with tempfile.TemporaryDirectory() as folder:
            img = Path(folder) / "shot.png"
            img.write_bytes(b"\x89PNG\r\n\x1a\n")
            doc = Path(folder) / "notes.pdf"
            doc.write_bytes(b"%PDF-1.7")
            with mock.patch.dict("os.environ", {"HERMES_HOME": folder}):
                adapter = MarmotAdapter({})
            adapter.build_source = lambda **kw: Source(chat_id=kw["chat_id"], user_id=kw["user_id"], chat_type=kw["chat_type"])
            seen: list[MessageEvent] = []

            async def handle(event):
                seen.append(event)

            adapter.handle_message = handle
            chat = {"id": "c-1", "group": True, "name": "Dev"}
            sender = {"id": "u-1", "name": "Alice"}

            # Captioned image + document reach Hermes with original paths and media types.
            await adapter.inject(
                chat, sender, "m-1", "Check these", None,
                attachments=[
                    {"path": str(img), "name": "shot.png", "media_type": "image/png"},
                    {"path": str(doc), "name": "notes.pdf", "media_type": "application/pdf"},
                ],
            )
            # Uncaptioned image is also accepted.
            await adapter.inject(
                chat, sender, "m-2", "", None,
                attachments=[{"path": str(img), "name": "shot.png", "media_type": "image/png"}],
            )
            self.assertEqual(len(seen), 2)
            self.assertEqual(seen[0].text, "Check these")
            self.assertEqual(seen[0].media_urls, [str(img), str(doc)])
            self.assertEqual(seen[0].media_types, ["image/png", "application/pdf"])
            self.assertEqual(seen[1].text, "")
            self.assertEqual(seen[1].media_urls, [str(img)])
            self.assertEqual(seen[1].media_types, ["image/png"])

            # A missing attachment file is refused clearly so the core can notify the sender.
            with self.assertRaises(Refusal) as ctx:
                await adapter.inject(
                    chat, sender, "m-3", "Missing", None,
                    attachments=[{"path": str(Path(folder) / "gone.png"), "name": "gone.png", "media_type": "image/png"}],
                )
            self.assertEqual(ctx.exception.reason, "failed")


class Context(unittest.IsolatedAsyncioTestCase):
    """What goes to the model before a message is Hermes's own field for it, not the message's text (D-237)."""

    async def test_inject_passes_context_apart_from_the_text(self):
        with tempfile.TemporaryDirectory() as folder, mock.patch.dict("os.environ", {"HERMES_HOME": folder}):
            adapter = MarmotAdapter({})
        adapter.build_source = lambda **kw: Source(chat_id=kw["chat_id"], user_id=kw["user_id"], chat_type=kw["chat_type"])
        seen: list[MessageEvent] = []

        async def handle(event):
            seen.append(event)

        adapter.handle_message = handle
        chat, sender = {"id": "c-1", "group": False}, {"id": "u-1", "name": "Alice"}
        await adapter.inject(chat, sender, "m-1", "yes", None, context="[Alice reacted 👍 to your message: Done.]")
        await adapter.inject(chat, sender, "m-2", "and then?", None)
        self.assertEqual([(e.text, e.channel_context) for e in seen],
                         [("yes", "[Alice reacted 👍 to your message: Done.]"), ("and then?", None)])


if __name__ == "__main__":
    unittest.main()
