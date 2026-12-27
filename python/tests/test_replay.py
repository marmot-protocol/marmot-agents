"""Every Hermes recording, replayed through the translator, gives its expected events
(`fixtures/recordings/hermes/expected`). `MARMOT_AGENT_WRITE_EXPECTED=1` writes them again, for a change to
the translation that is meant: the recording and the event model (`docs/design/event-model.md`) say whether an
event is right, not this test."""

import json
import os
import unittest
from pathlib import Path

from marmot_hermes.translate import Translator

FOLDER = Path(__file__).resolve().parents[2] / "fixtures" / "recordings" / "hermes"


def lines(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def names(folder):
    return sorted(path.name for path in folder.glob("*.jsonl"))


class Replay(unittest.TestCase):
    def test_each_recording_gives_its_expected_events(self):
        for name in names(FOLDER):
            with self.subTest(recording=name):
                translator = Translator()
                made = []
                for line in lines(FOLDER / name):
                    for event in translator.feed(line):
                        if "native" in event:
                            # The native message is the whole line Hermes's call was recorded as (D-059).
                            self.assertIs(event["native"]["payload"], line["msg"])
                        made.append(event)
                self.assertEqual(dict(translator.unknown), {}, "every line has a rule")
                text = "".join(json.dumps(event, ensure_ascii=False) + "\n" for event in made)
                file = FOLDER / "expected" / name
                if os.environ.get("MARMOT_AGENT_WRITE_EXPECTED"):
                    file.write_text(text, encoding="utf-8")
                self.assertEqual(json.loads(json.dumps(made)), lines(file))

    def test_the_recordings_are_here_each_with_its_expected_events_and_no_others(self):
        self.assertTrue(names(FOLDER), "no recordings found")
        self.assertEqual([name for name in names(FOLDER) if not lines(FOLDER / name)], [], "empty recordings")
        self.assertEqual(names(FOLDER / "expected"), names(FOLDER))

    def test_a_confirmation_answered_by_its_id_starts_the_new_session_outside_any_turn(self):
        """No recording holds it: the plugin answers Hermes's request to confirm `/new` through Hermes's
        own call (D-146), in place of the typed `/approve` of `new_session.jsonl`, and records that Hermes
        took it and, once the reset is done, what Hermes said to it. The answer, the old session's end, the
        new session and Hermes's reply follow, outside any turn. Bob, in the same group, has a turn running
        when Alice's answer is taken: what follows is his turn's, and then Alice's own, as recorded."""
        recorded = lines(FOLDER / "new_session.jsonl")
        typed = next(i for i, line in enumerate(recorded)
                     if line.get("via") == "inbound" and line["msg"].get("text") == "/approve")
        after = next(i for i, line in enumerate(recorded) if i > typed and line.get("via") == "inbound")
        # Hermes takes the answer, and once the reset is done, the plugin records what Hermes said to it.
        press = [{"dir": "out", "via": "press", "msg": {
                     "confirm_id": "990865760537", "choice": "once", "user": "alice",
                     "session_key": "agent:main:recorder:group:family:alice"}},
                 {"dir": "out", "via": "press", "msg": {
                     "confirm_id": "990865760537", "session_key": "agent:main:recorder:group:family:alice",
                     "said": "✨ Session reset! Starting fresh."}}]
        source = {**recorded[typed + 1]["msg"]["params"]["event"]["source"], "user_id": "bob", "user_name": "Bob",
                  "message_id": "in-b"}
        bob = [{"dir": "out", "via": "inbound", "msg": {"message_id": "in-b", "chat": "family", "user": "bob",
                                                          "user_name": "Bob", "text": "Hello."}},
               {"dir": "in", "via": "hook", "msg": {"method": "on_processing_start", "params": {"event": {
                   "_type": "MessageEvent", "text": "Hello.", "message_type": "text", "source": source,
                   "message_id": "in-b"}}}}]
        bob_ends = [{"dir": "in", "via": "hook", "msg": {"method": "send", "params": {
                        "chat_id": "family", "content": "Hi, Bob.", "reply_to": "in-b", "metadata": {"notify": True}}}},
                    {"dir": "in", "via": "hook", "msg": {"method": "on_processing_complete", "params": {
                        "message_id": "in-b", "outcome": "success"}}}]
        fed = recorded[:typed] + bob + press + bob_ends + recorded[after:]
        translator, made = Translator(), []
        for line in fed:
            made += translator.feed(line)
        # What comes before the answer, and Alice's turns after it, are as recorded. After it only the numbers
        # differ: `seq`, and the count in the ids the translator makes up.
        want = lines(FOLDER / "expected" / "new_session.jsonl")
        start, end = (next(i for i, e in enumerate(want) if e.get("turn") == turn) for turn in ("in-11", "in-13"))
        rest = len(made) - len(want[end:])
        self.assertEqual(made[:start], want[:start])
        between = [(e["session"], e["seq"], e.get("turn"), e["item"], e["state"], e["text"]) for e in made[start:rest]]
        self.assertEqual(between, [
            ("group:family:bob", 1, None, "session:group:family:bob", "running", ""),
            ("group:family:bob", 2, "in-b", "turn:in-b", "running", ""),
            ("group:family:alice", 20, "in-9", "confirm:990865760537", "done", "Answered: Approve once"),
            ("group:family:alice", 21, None, "session:group:family:alice", "done",
             "Model: z-ai/glm-5.3-flash:free, Provider: custom"),
            ("group:family:alice#2", 1, None, "session:group:family:alice#2", "running", ""),
            ("group:family:alice#2", 2, None, "sent:23", "done", "✨ Session reset! Starting fresh."),
            ("group:family:bob", 3, "in-b", "sent:26", "done", "Hi, Bob."),
            ("group:family:bob", 4, "in-b", "turn:in-b", "done", ""),
        ])
        self.assertEqual(made[start + 2]["body"]["answer"], [{"question": "q0", "options": ["o0"]}])
        unnumbered = [[{**e, "seq": None, "item": None} for e in events] for events in (made[rest:], want[end:])]
        self.assertEqual(*unnumbered)


if __name__ == "__main__":
    unittest.main()
