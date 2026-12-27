"""Every Hermes recording, changed at random (`changed.py`), through the connector, as Hermes's calls go (D-243).
Whatever a line holds then:

- Nothing fails. A line is read inside Hermes's own call on the platform, such as `send`, which would fail with it.
- Every event is one the core reads (`fixtures/socket`): it drops any other, so the chat would lose it all the same.
- D-007: an event's native message is the line's, as it was handed over.

And while each line still says what was recorded, in its order, nothing reopens once it ended, but for a turn, which
Hermes can report complete and then start again (`approval_allowed.jsonl`), and a session, which goes on. The other two
checks of the built-in drivers' test (`crates/marmot-agent-conformance/tests/translators.rs`) have nothing to hold here:
the core numbers a connector's events itself, and closes what is open when Hermes, and the plugin with it, goes."""

import asyncio
import functools
import json
import sys
import traceback
import types
import unittest
from pathlib import Path

from changed import RUNS, changed
from marmot_hermes.connector import Connector
from marmot_hermes.translate import OPEN
from protocol import event_problems

FOLDER = Path(__file__).resolve().parents[2] / "fixtures" / "recordings" / "hermes"
# The plugin records no typing calls (`NOT_RECORDED` in `adapter.py`).
TYPING = ("send_typing", "stop_typing")


@functools.cache
def problems(event: str) -> list[str]:
    """What is wrong with an event, looked at once however many cases make it."""
    return event_problems(json.loads(event))


def wrong_with(lines: list[dict], in_order: bool) -> list[str]:
    """What goes wrong when Hermes hands the connector these lines, by kind and place, never by value."""
    wrong, sent, ended = [], [], set()

    def warn(kind):
        raise sys.exception() or AssertionError(kind)  # what the connector caught, to say where it was raised

    # Of Hermes, a line asks only which confirmation waits. Nothing is held back (`HOLD_SECONDS`), so all is seen.
    hermes = types.SimpleNamespace(confirm_waiting=lambda session_key: None)
    connector = Connector(hermes, sent.append, hold=0, warn=warn)
    connector.boot = "boot"  # the same event then has the same id in every case
    for line in lines:
        sent.clear()
        try:
            connector.record(line, "chat")
        except Exception as e:
            at = traceback.extract_tb(e.__traceback__)[-1]
            return [*wrong, f"{type(e).__name__} at {Path(at.filename).name}:{at.lineno}"]
        for event in sent:
            native = event.get("native")
            if native is not None:
                if native["payload"] is not line["msg"]:
                    wrong.append(f"the native message of a {event['type']} is not the line's")
                event = {**event, "native": {**native, "payload": None}}  # the core takes any
            wrong += [f"a {event['type']}: {problem}" for problem in problems(json.dumps(event))]
            if event["state"] not in OPEN:
                ended.add(event["item"])
            elif in_order and event["item"] in ended and event["type"] not in ("turn", "session"):
                wrong.append(f"a {event['type']} is {event['state']} after it ended")
    return wrong


async def failures() -> list[str]:
    """Each case that fails: its recording and its number, from which `changed` makes it again, and what is wrong."""
    failed = []
    for path in sorted(FOLDER.glob("*.jsonl")):
        recorded = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
        recorded = [line for line in recorded if line["msg"].get("method") not in TYPING]
        as_recorded = json.dumps(recorded)
        for number in range(RUNS):
            wrong = wrong_with(*changed(recorded, path.stem, number))
            if wrong:
                failed.append(f"{path.stem} {number}: {'; '.join(dict.fromkeys(wrong))}")
        if json.dumps(recorded) != as_recorded:
            failed.append(f"{path.stem}: a line was changed as it was read")
    return failed


class Changed(unittest.TestCase):
    def test_whatever_a_recording_is_changed_to_is_read(self):
        failed = asyncio.run(failures())
        if failed:
            self.fail("\n".join([f"{len(failed)} cases, of {RUNS} for each recording:", *failed[:40]]))


if __name__ == "__main__":
    unittest.main()
