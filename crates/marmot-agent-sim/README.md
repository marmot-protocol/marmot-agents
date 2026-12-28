# marmot-agent-sim

A deterministic simulator of the core: layer 3 of [the verification plan](../../docs/design/verification.md#3-a-deterministic-simulator).
It runs the real core (`marmot_agent::run::Core`) with a simulated MDK and a scripted harness, on tokio's paused clock,
from a seed, and checks the properties after every step.

## What is real and what is simulated

| Real | Simulated |
| --- | --- |
| The run loop, the conversation, the outbox, the save points, the state on disk (in `/dev/shm` when there is one), the carrier that writes and reads items | MDK, behind the core's `marmot::Side` trait: storage with insert order, read a page at a time after a place as MDK's `messages_after_insert_order` gives it, live events in any order and sometimes again (MDK #3606), invitations, sends and their outcomes, the checks MDK makes of an item it is sent, the token MDK keeps each send under (a send tried again under it gets the same event, or the same drop, and posts nothing), reads of what arrived |
| The `no_effect` net, retries, how many dropped tries give a send up: production values, on a virtual clock | The harness, behind a `Driver`: sessions, turns, approvals, words, the effects of controls, and the time it takes to get ready for a chat |

Not simulated: MDK's own failures beyond what the core can tell apart (busy, still queued, outcome unknown, refused,
dropped before it went out, a read that fails for a moment),
files the agent sends, a person without rights, group chats with mentions, and the socket connector. A connector that
drops mid-request needs real Unix sockets, whose readiness tokio's paused clock does not order, so it belongs to the
conformance suite (layer 2), which owns the socket.

## The properties

Checked from outside the core only: what the simulated MDK stored and refused, and what the harness was handed and
emitted (`src/oracle.rs`).

| Id | Checked | How |
| --- | --- | --- |
| S1 | every step | Each request is settled at most once, only in its own chat, and never by the `no_effect` net when the harness showed its effect before the net could first fire: 119 s after it took the request, which is when the driver answered the core (after a `Slow` move's time) and the core set its deadline, since the core waits `EFFECT_LIMIT_SECS` (120 s) on a clock of whole seconds and looks on a 10 s tick. For a Stop it is 14 s, since this harness is one that only a restart stops and the core waits `STOP_LIMIT_SECS` (15 s); one notice can answer several Stops of a turn, and then the first of them counts (D-247) |
| S3 | every step | Each item's stored versions rise by one from v1, skipping only versions MDK refused (before the first stored one too); every later version is an edit naming the first; MDK's reading of an item (`cgka_traits::agent_events`) takes every version the core sends, and the simulated MDK refuses one it would not; the agent's words go out as a new message once |
| S4 | every step | No prompt reaches the harness twice, across every crash |
| S5 | every step | A chat id stands for one chat; an item, the agent's words (a subagent's are a thread comment, D-122) and a settle reach only their own chat, and an edit of the agent's words edits their own message there |
| S10 | every step | What reaches the harness from a chat comes in storage order, each message once: a prompt by its text, an answer or a control as the request message the core read last, which it hands on before reading another |
| S11 | every step | The core's half of it: a message or a control other than a Stop is handed over only while the driver is ready for its chat, since a driver handed one sooner would have to wait itself, and every chat with it (D-244). The drivers' half is the conformance suite's (layer 2) |
| S12 | every step | A prompt names a session only on a driver's first prompt for the chat, only one the chat had, never one whose end was stored before the prompt reached the harness (by storage order), nor one that was opened for a message and never had a turn (D-244) |
| S14 | every step | A subagent's item, which every third scripted turn makes with a command and words, is in its thread or in the main chat: a first event with NIP-22's tags names, as its parent, the first event of its subagent's `task` item in the chat, stored before it, and that item's root as its root; an edit carries the root its first event carries |
| S15 | every step | In a run of an agent moved over (`moved`), what arrived in its chats by the second its first start was saved in is history (D-111, D-231): it reaches no harness, and nothing the agent sends answers it |
| S16 | every step | The core never refuses an answer or a Stop as naming an item it does not know (`unknown_item`) when the chat shows that item. The harness here never refuses for that reason. Checked until the agent has sent more than `KEPT` (2,048) events: once more items than that have ended, the core forgets the oldest by design |
| S17 | every step | No two session items of a chat go out in the same second, by the whole seconds of the first events: which of them apps find the newest would be left to chance (#632). Checked only between two that one life of the core sent: the core does not keep the time over a restart, which takes no virtual time here |
| L1, L2, L3 | at the end | Every chat joined and everything posted stored; every request settled once; every turn ended, the latest emission of each item of the running driver stored or refused, known by its `seq` (nothing waits in the outbox for good), no harness work left and no send still to land; every prompt handled; within 900 s of virtual time from the start of the fair part |
| S2 | at the end | Before the last stop, nothing an earlier driver left is open; after it, nothing at all |

The end is fair: faults stop, everything posted is stored and heard, a harness that hangs is restarted once, the
harness finishes its turns, a send that lands late lands, and the clock runs. By design, and so not counted as failures:

- A prompt whose delivery a crash cut off is lost (D-037: at most once, not at least once).
- What S15 counts as history is never handled.
- A request with no target read more than five minutes late is dropped (D-028), also when it was read in time and a
  crash undid that before it was saved.
- A send MDK refuses, or that the core gives up after its tries, is answered once, and what answers it is the last: a
  request whose settling notice was dropped must be settled by the `failed` notice in its place, and an item whose
  closing version was dropped must be closed by the core's own close (`not_delivered`), unless the chat already showed
  it closed by the version before; only when that one is dropped too is the request or the item let off, since the core
  then takes the group as one MDK refuses everything for, as a gone one, and stops so nothing loops. The request is
  let off only by two different notices of its own chat, and the item only while the dropped close is the newest of
  its versions. These two were let off whenever the first send was refused, until the TLA+ model showed the core left
  them for good; with that limit removed, 80 of 1,200 gate runs failed (seed 0, 200 runs per family) until the core
  was fixed.
- The world records a give-up right when the core gives a send up: after MDK drops `REJECTED_TRIES` tries of it
  (`side.rs` `dropped_try`), it is recorded with the sends MDK refused, even if nothing is tried in that chat after
  it. Sends whose outcome is unknown are retried under their token and never given up.

A run also fails, with its schedule and trace, when the core's task panics, ends when no stop, driver end or failed
save explains it, or does not end cleanly after the last stop, within the 4 seconds that every stop has
([D-220](../../docs/decisions.md#d-220-the-core-ends-a-stop-by-itself-within-4-seconds)).

A schedule written by hand, or kept in a capsule, that names a chat or a message it does not have fails at once as the
property `schedule`, naming the step, before anything runs: the world would otherwise skip that step, and the run could
pass without doing what it was written to check. Every generated schedule names only what it has.

## Families

A run is named `family/vVERSION/SEED/INDEX`. The name makes the schedule (`src/schedule.rs`); a change to what a name
makes raises the family's version.

| Family | Faults | In the gate |
| --- | --- | --- |
| `calm` | none | yes |
| `crash` | `Crash` before any effect (a save, a send, a request to the driver, an accept), `SaveFails`, `Stop`, a send that goes out just before a crash, `Unready` | yes |
| `sends` | `Send` outcomes `Busy`, `Ambiguous` (gone out or not), `Refused`, `Rejected` (taken and dropped before it went out), `Pending` (still queued, and shown), a person who answers at once, crashes | yes |
| `live` | `Lag`, live messages that come late and in any order, `Reannounce` (MDK announces a stored message again, as its recovery may), `ReadFails`: a read of what arrived that fails for a moment (where a message's group is, the groups a catch-up lists, a page of what it reads) | yes |
| `driver` | `Refuse`, `Slow` (taken, and acted on, only after its time), `Unready` (not ready for the chat of the next message or control the driver is asked about, for 0.2, 5 or 40 s), `Hang` (the very next request, then a crash), `Ignore` (taken, never shown; at times for the first of two Stops of one turn, and at the second the core has the harness given up, `GivesUp`, D-247), `DriverStops` | yes |
| `mixed` | all of the above | yes |
| `disorder` | beyond MDK's contract: a message heard before it is stored | no: shows what the core does. Since the core reads every group from its mark on its tick, it loses nothing here (200 of 200 runs pass, seed 0, 2026-11-22) |
| `late` | a send of unknown outcome that lands 20 to 90 s later, while the core tries it again under its token; it found the accepted duplicate while the core looked sends up instead. `Pending` too, and a person who answers at once | yes |
| `moved` | an agent moved over: it is in its chats, with what people wrote there, before its core first starts. Up to three starts come to nothing, each with more written meanwhile: `StartFails` (the program ends before its core runs), or a core that ends while MDK cannot list its groups; the save of when it started can fail too. Then crashes, stops, failed reads and saves, late and repeated live messages, and more `StartFails` | yes |

**What waits for the harness.** A message or a control whose chat the harness is not ready for stays with the core, and
the other chats go on (D-244). Crashes, stops and the driver's own end come while one waits: it is then traced as
`Unready(core down, …)`, and the harness of the next life gets the message, or the run fails L1 to L3. For a message it
opens the chat's session first and shows it, as the real ones do. If no turn begins in that session, the harness has
forgotten it in its next life (`Forgets`), as Codex has. A session that a person asked for (`/new`) it keeps: there the
core still names one that Codex would not know (#470).

**Who answers at once.** People see an item a moment before the core learns that it went out (#491, #534). `Send` sets
what the core's very next send meets. With `Pending`, MDK takes that send and the chat shows it, but for 0.2, 2 or 20 s
MDK says that it still has it queued. An `Ambiguous` send that went out is the other way in: MDK's answer is lost. After
each `Pending`, and after half of those `Ambiguous` ones, a person answers the approval that the chat shows, or stops
the item that runs there, before any time passes. So a Stop (`interrupt`) names the latest item that the chat shows as
running, or none, as `item` says.

The steps are named as the shared vocabulary names them (`Hear`, `Store`, `Ask`, `Reannounce`, `Emit`, `Send`, `ReadFails`,
`SaveFails`, `Crash`, `Restart`, `StartFails`, `DriverStops`, `Stop`, `Tick`, `Unready`), and so is the trace, which adds
what the core did:
`CatchUp`, `Deliver` with `Take` or `Refuse`, `GivesUp`, `Save`, the outcome of each `Send` (and, for a send tried again under a
token MDK keeps, `Sent before, same token`, `still queued, same token`, `still to land, same token` or `Rejected
again`), `Outcome` when the core asks MDK what became of a send, `AskAgain` when the harness has got ready for a chat,
and each read that failed (`Place`, `Groups` or
`Stored`: `Error`). A read that finds nothing new, as most of the tick's do, is not traced. `Names` says which item a
person's answer or Stop names.

## Running it

```sh
cargo test -p marmot-agent-sim --all-features          # the gate, the bug switches, replay
MARMOT_AGENT_SIM_RUNS=200 cargo test --locked --profile simulator -p marmot-agent-sim --all-features   # as hourly canary
MARMOT_AGENT_SIM_SEED=42 MARMOT_AGENT_SIM_RUNS=5000 cargo test --profile simulator -p marmot-agent-sim --test seeds  # nightly

cargo run --profile simulator -p marmot-agent-sim -- run --family gate --seed 0 --runs 100 --out /tmp/sim
cargo run --profile simulator -p marmot-agent-sim -- show crash 0 7         # the schedule a name makes
cargo run --profile simulator -p marmot-agent-sim -- schedule FILE          # run a schedule, print its trace
```

The profile `simulator` (the workspace's `Cargo.toml`) is release with the debug checks of our own crates. The core
saves what it noted as changed, and one of these checks stops it when anything else is not on disk (`Store::save`).
Plain `--release` leaves the checks out, so the simulator does not build with it.

`run` writes each schedule to `--out` before it runs, and removes it when the run passes; a run that hangs or panics
leaves it behind. A schedule that cannot be written stops `run` before that run, and a capsule that cannot be written
is reported and fails it. A failure leaves `NAME.capsule.json`: the schedule shrunk to a short one that fails the same
property, the original, the property and the trace. The seed tests write theirs under the target folder
(`target/tmp/marmot-agent-sim`), and CI keeps that folder as the `simulator-capsules` artifact of a failed run.
A pull request from outside the team runs the gate at the normal count (20), and a team pull request runs it only
when labelled `ci:full`, at 200 ([D-169](../../docs/decisions.md#d-169-team-pull-requests-use-a-fast-static-gate-backed-by-hourly-canary-and-the-bisect-agent)).
Hourly `canary` runs it at 200, and the nightly workflow 5,000 runs from a new seed each night, its run's id, which
the run prints.

## Replaying a capsule

```sh
cargo run --profile simulator -p marmot-agent-sim -- replay path/to/NAME.capsule.json
```

It runs the capsule's schedule and says whether it fails the same property at the same step with the same trace, then
prints the trace. A capsule that puts a bug back needs `--features bugs`.

A failure the nightly run finds is kept in `tests/runner/regressions.rs`, as a schedule written in Rust, cut down to
the steps that matter and named after its run and issue, so every test run covers it. Show it fails before the fix.

## Bug switches

With the `bugs` feature (which turns on `marmot-agent`'s `sim-bugs`), a schedule's `bugs` puts back a bug fixed before:
`save_after_send`, `retry_ambiguous_with_new_token` (a send whose outcome is not known is tried again under a new
token, which MDK cannot know for the send it has), `settles_only_from_items`, `mark_from_live` (a live message moves
the read mark to its place, as before MDK #3606, so one announced before a message stored earlier passes it),
`start_saved_late` (when the program started is saved only once its core runs, as before D-231, so what came
meanwhile is taken for history), `known_once_sent` (the core knows an item only once it learned that its send went out,
as before #533, so an answer given before that is refused). `tests/bugs.rs` shows the simulator finds
each. No release has the feature: the release builds `-p marmot-agent` alone, and nothing outside this crate calls
`Core::with_bugs`.

## Adding a family

1. Add the variant to `Family` in `src/schedule.rs`, with its name, and its weights in `Family::mix`; a new kind of
   fault needs a step in `Action`, a weight in `Mix`, and its handling in `src/sim.rs` (`apply`) and `src/world.rs`.
2. Add it to `Family::GATE` if it must pass in the gate, and a test in `tests/seeds.rs`.
3. A change to what an existing name generates raises that family's `version`.
