"""A recording changed at random (D-243): a field with something else in it or left out, a line repeated, dropped or
swapped with the next, or nothing more after a line.

A case is a recording's name and a number, and those two alone make it. So a test that fails names both and no value,
and the same case is made again from them. `test/changed.ts` in `packages/claude-code` and in `packages/openclaw`
does the same for the other two connectors."""

from __future__ import annotations

import json
import os
import random

# How many times each recording is changed.
RUNS = int(os.environ.get("MARMOT_AGENT_CHANGED_RUNS", "200"))
if RUNS <= 0:
    raise ValueError("MARMOT_AGENT_CHANGED_RUNS is no number above 0, so nothing would be checked")
# What a field is changed to: something of every kind JSON has.
VALUES = (None, True, 7, -1, 0.5, "", "x", [], ["x"], {}, {"x": "x"})
# What happens to lines. After the first two, each still says what was recorded, in the order it was.
MOVES = ("repeat", "end", "drop", "swap")


def places(value):
    """Every place in a message, at any depth: what holds it, and its key there."""
    inside = value.items() if isinstance(value, dict) else enumerate(value) if isinstance(value, list) else ()
    for key, inner in inside:
        yield value, key
        yield from places(inner)


def changed(recorded: list[dict], name: str, number: int) -> tuple[list[dict], bool]:
    """Case `number` of the recording `name`, and whether its lines are in order: in one case of four they are only
    repeated or cut off at the end. In the others they are dropped and swapped too, and half as many fields change as
    there are lines."""
    rng = random.Random(f"{name} {number}")
    lines, in_order = list(recorded), rng.randrange(4) == 0
    for _ in range(rng.randrange(4)):
        if not lines:
            break
        at, move = rng.randrange(len(lines)), rng.choice(MOVES[:2] if in_order else MOVES)
        if move == "repeat":
            lines.insert(at, lines[at])
        elif move == "end":
            del lines[at:]
        elif move == "drop":
            del lines[at]
        else:
            lines[at:at + 2] = reversed(lines[at:at + 2])
    for _ in range(0 if in_order else (len(lines) + 1) // 2):
        at = rng.randrange(len(lines))
        line = json.loads(json.dumps(lines[at]))  # the recorded line is every other case's too
        found = list(places(line["msg"]))
        if not found:
            continue
        holder, key = rng.choice(found)
        if rng.randrange(len(VALUES) + 1) == 0:
            del holder[key]
        else:
            holder[key] = rng.choice(VALUES)
        lines[at] = line
    return lines, in_order
