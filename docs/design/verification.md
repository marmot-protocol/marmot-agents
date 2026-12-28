# Testing and verification

Status: the approach is decided
([D-093](../decisions.md#d-093-the-core-and-the-drivers-are-verified-in-layers-with-tla-models-at-the-top)), and
so is the CI budget ([D-094](../decisions.md#d-094-ci-on-a-pull-request-stays-under-15-minutes-and-the-rest-runs-nightly)),
on 2026-11-21, and CI's tiers ([D-169](../decisions.md#d-169-team-pull-requests-use-a-fast-static-gate-backed-by-hourly-canary-and-the-bisect-agent), replacing [D-130](../decisions.md#d-130-ci-runs-in-three-tiers-with-one-required-check)),
updated on 2026-11-26, and the flaky job and test tracker
([D-143](../decisions.md#d-143-one-issue-tracks-the-ci-jobs-that-flake), [D-171](../decisions.md#d-171-the-flaky-tracker-names-individual-tests-from-machine-readable-junit-results)), updated on 2026-11-27. The property list, the models and the layers below are the plan; their details are internal and
change as the work goes. It comes from reading all the code after M3 and the M4 work in progress, and from how MDK
tests itself (its simulator, its TLA+ and Tamarin models, and its testing rules). Under
[first, fix what is known](#first-fix-what-is-known), the behaviour the fixes made visible is provisional: built,
and waiting for the owner. Of the models, `CoreLifecycle` is built (2026-11-22), and so are `SocketProtocol` and
`DriverTransport` (2026-11-23), and `InstallUpgrade` and `ActivityHoldBack` (2026-11-24), after an
[inventory of every state machine in the code](../../formal/tla/inventory.md); the others are planned. The
conformance suite's first phase, for the built-in drivers, is built (2026-11-22); its second, for the socket
connectors, is built for four contracts (2026-11-24). The core's sends went over to MDK 0.19.0's token-based sends on 2026-11-22, which ends
the duplicate a restart could make; how often a send is tried is decided
([D-109](../decisions.md#d-109-how-the-cores-sends-survive-a-crash-as-built)). The same day the core moved to MDK
master after 0.19.0 (`7f7dcc6ca`) and reads each chat from its mark in MDK's insertion order. The
[model double](#11-a-model-double) is decided ([D-127](../decisions.md#d-127-real-harnesses-run-in-ci-on-the-model-double-with-no-model-key), 2026-11-23): real harnesses run in CI on it,
with no model key in CI. What a save costs under a backlog was [measured](#what-a-save-costs) on 2026-11-24. Property tests, fuzz targets and Kani proofs are built (2026-11-24), and so is where CI
runs each ([D-144](../decisions.md#d-144-property-tests-run-on-every-pull-request-kani-in-the-full-gate-and-fuzzing-nightly-on-a-pinned-nightly-compiler)); what each covers is under its layer, and the bug the
property tests found is fixed. The connectors' translators have theirs since 2026-12-27
([D-243](../decisions.md#d-243-the-connectors-translators-are-tested-on-changed-recordings-too-and-no-line-fails-hermess-call)).
Their details are internal.

## Why

All testing today is by example: each recording replayed against its expected events, hand-written cases,
scripted stand-in harnesses, and one ignored scenario per harness against the real thing. That caught the first
bug of each kind. Review then found the rest, and most of what it found were **interleavings**: a request and its
reply crossing, a dropped wait cutting a write in half, a restart racing a pending request, chat A's answer
reaching chat B. Reviews of four drivers did not converge, because each round found a narrower interleaving of the
same machinery. Examples do not find those. A model checker or a simulator that tries every order does.

Reading the core for this plan also found gaps that no test covers. They are listed under
[first, fix what is known](#first-fix-what-is-known).

## How we work

These rules come from MDK's own testing rules, which this project adopts:

- **One owner per contract**, at the cheapest layer that runs the real code. A property is proven or tested in
  one place, and the others point to it.
- **A check must be shown to catch its bug.** Put the defect back, and the check fails for the stated reason. A
  test that has never failed proves nothing.
- **No empty passes.** A model check also checks that the states it says are safe are reachable.
- **A bounded result is stated with its bounds.** "Checked for 3 chats, 4 requests and 2 crashes" is honest;
  "the core is verified" is not, and is never said.
- **Names match across layers**, so a property, its model, its test and its mutant can be found with one search.

## What must hold

The properties come from the decisions. Each gets an id that the models, tests and mutants use.

**Safety** (never happens):

| Id | Property | From |
| --- | --- | --- |
| S1 | Every answer and control is settled exactly once: by the event that shows its effect, by a refusal, by the core's `no_effect` net, or as failed when the driver or core stops | D-028, D-070, D-087 |
| S2 | No item is left open after the driver stops or the core restarts | D-058, D-070 |
| S3 | An item's versions rise by one, and every later version is an edit of its first event; MDK reads each one. Where MDK moves a chat to a new group, its session item may take over the first event of one the group had already, and goes on above the versions of both | D-025, D-112, D-175 |
| S4 | A prompt reaches the harness at most once, across any crash, unless the harness refused it | D-037, D-070 |
| S5 | An event, an answer or a file reaches only the chat it belongs to | D-060 |
| S6 | Nobody prompts, approves or sets something without the right to, in any form the harness reads | D-010, D-032, D-047, D-084 |
| S7 | Nothing sent is over 64 KB, and only the core cuts | D-026, D-057 |
| S8 | No log, debug output or recording holds message text, model output, keys, identifiers or paths | D-071 |
| S9 | No file outside the allowed folders is ever read or sent | D-090 |
| S10 | Catch-up delivers every message once, in storage order, with no gaps | D-037 |
| S11 | A request is handed to the harness before the driver returns, but for a message that waits behind one Codex refused, or behind a new session of OpenClaw's, and dropping a wait never loses or halves anything. Nor does the core hand over a message that would have to wait for the harness first, as for its chat's session: the driver says when it is ready, and the other chats go on | D-066, D-218, D-229, D-244 |
| S12 | A prompt names a session only to resume it, never an ended one, nor one that was opened for a message and never had a turn | D-065, D-244 |
| S13 | Item ids never repeat for a chat, across sessions and restarts | D-059 |
| S14 | A subagent's item is in its thread, under its `task` item sent before it. It is in the main chat only when that `task` item never went out to that chat, or MDK reports the thread gone. The place a send took is kept for every retry under its token and every later version: an edit never moves it | D-121, D-133, D-142 |
| S15 | An agent that was in its chats before its core first started never acts on what arrived there before that start | D-111, D-231 |
| S16 | The core never refuses an answer or a Stop as naming an item it does not know when the chat shows that item, unless it forgot the item by design: of those that ended it keeps the last 2,048 | D-028 |
| S17 | The newest session item of a chat is its current session's, or the core's own before the first session: no two of them go out in the same second, within which MDK's order is left to chance, unless the core was started again in between | D-175 |

**Liveness** (eventually happens, if the network, MDK and the harness keep working):

| Id | Property |
| --- | --- |
| L1 | Every answer and control is eventually settled |
| L2 | Every turn eventually ends |
| L3 | Every message for the agent is eventually handled |
| L4 | A connector that goes away is eventually replaced, and the core goes on |

## First, fix what is known

Reading the core and the drivers found these, all **inferred from the code and not yet reproduced**. Each becomes
a failing test first, then a fix, and later a counterexample the model must find. Those marked **fixed** were
fixed on 2026-11-21, each with a test that failed first.

- **Crash windows in the run loop** (S1, S3). **Fixed.** A version sent but not yet saved was sent again with the
  same number and a new first event after a restart, and the request it settled was settled again as failed. A
  request the core took but had not saved was never settled, including one whose read mark was saved before the
  request was. A failed save of the read mark was ignored, so a crash could run a prompt twice (S4). Closing
  everything on a stop and then crashing sent the closes again. A group accepted just before a failed save
  started, after the restart, at its latest message, skipping what had arrived.
- **Sends that give up** (S1, S3). **Fixed.** The core stopped trying a send after five failures, which lost
  settles and started a new row for the next version. A send whose outcome was not known, as when the wait for
  MDK ran out, may have gone out, and was sent again blindly. Now a send is kept until it goes, and is handed to
  MDK under a token saved with it before MDK has it (MDK 0.19.0's `submit_tagged_text`,
  `submit_tagged_edit_for_local_send` and `submit_custom_event`). MDK keeps the send under that token before it
  answers: tried again under it, after an answer that was lost or a restart, the send gives back the event MDK
  made of it and sends nothing. So a send whose outcome is not known is simply tried again, under the same token,
  a little later each time, with no limit. A try MDK took and dropped before it went out (its status
  `Rejected`) sent nothing; MDK refuses its token from then on, so the next try is under a new one, and after
  ten such tries the send is given up. One MDK refuses is dropped with a notice. Review of the move found four
  more cases, each fixed with a test that failed first, against MDK itself where it is MDK's behaviour. MDK makes
  an event's id from its kind, tags, content and second, and keeps the id of every send it took, even one it
  dropped: a dropped send tried again in the same second under its new token, or a second send of the same
  words in one second, met that id and was given up as refused; now that is MDK busy for the second, and the
  send goes in the next (the tests make MDK drop sends for real, while the agent's own disband of a group is
  under way). A send to a group being disbanded, or one MDK does not have, was tried for ever, and nothing
  after it in the chat went; now, when MDK holds nothing under the token, it is refused for good. The core
  waited in its one loop, up to a minute, for MDK to take each send into its engine, so a send MDK kept queued
  held up every chat and a stop; now MDK is asked once per try, and a group whose send MDK has queued asks again
  through its retry timer while the rest goes on. And the tenth drop of a send was saved before its give-up, in
  a second write; now the two are saved together. A state file that has sends handed to MDK and no salt, which
  only an unreleased core from before tokens could write, stops the core at start rather than risk sending one
  twice.

  **The limit MDK's message retention sets.** MDK forgets a token with the message it made: when a group's
  messages disappear (a period any admin of the group may set, with no lower bound), the token goes with them,
  and a send tried again under it after that would be a new one. So the core keeps, with each send, when it was
  first tried under its token, and once the group's period has passed since then it asks MDK whether it still
  knows the token before it tries again. If MDK does not, the send may have gone out: it is not tried again, and
  is given up as not known, with a `failed` notice that says it may not have been delivered. So is one handed to
  MDK in a form its chat is no longer sent, once someone joined: it is asked after, never handed again
  ([D-152](../decisions.md#d-152-a-send-mdk-was-handed-in-a-form-its-chat-is-no-longer-sent-is-asked-after-never-handed-again)). The period read is
  the group's now; a period made longer after a send went out, while its outcome was not known, is not seen,
  and such a send could go out twice. That needs a lost answer or a crash, a restart later than the old period,
  and the period changed in between; it is accepted as a limit
  ([D-109](../decisions.md#d-109-how-the-cores-sends-survive-a-crash-as-built)).

  **What a restart could not recover, until MDK 0.19.0.** Before, the core looked a send whose outcome was not
  known for in what MDK stored, by its id, version and first event for an item, and by its text and tags for the
  agent's words. A crash between MDK storing a send and the core saving that it went, with a lookup that could
  not tell the send from an earlier one, or that came before MDK had stored it, sent it again, and the chat
  showed a duplicate first event. The token ends that: nothing is looked for any more. The model now assumes
  what MDK's tokens give (`TokenDedupe`) and shows the duplicate without it
  ([`duplicate-first-event`](../../formal/tla/counterexamples/duplicate-first-event.json)); the simulator's
  `late` family, a send that lands long after it was handed over, found the duplicate before and finds none now,
  and is part of the gate. Two things keep no token: an edit of words an older core sent without one, which goes
  as before and, sent again, shows the same text; and a file the agent sends (D-090), whose token form in MDK
  carries no tags, so the file would lose its turn. A file is not tried again after a failure that may have come
  after MDK took it, as before.
- **A message MDK cannot read for a moment is skipped for good** (S10, L3). **Fixed** on 2026-11-22
  ([#83](https://github.com/marmot-protocol/marmot-agents/issues/83)). The core took a message it could not place,
  as when its group's state could not be read for a moment, for one not meant for the agent, and moved its read
  mark past it. A failed lookup of a live message's place in storage, or of what a catch-up reads, did the same
  once the next message came. Now such a failure leaves the mark where it is; the group waits, and is read again
  from its mark, a little later each time up to ten seconds, while other groups go on. Found while looking into a
  flaky test, not by reading; the simulator's `ReadFails` fault failed 114 of 200 `live` runs before the fix.
  Review found three more ways in, each fixed with a test that failed first: a catch-up whose list of groups
  failed read nothing and was not tried again (7 of 200 `live` runs failed); a group the core had never seen, as
  on an imported account, ignored what arrived while MDK could not say where its history ends, then started
  after it; and two groups read again at the same moment were read in no fixed order, so a capsule could not
  replay. Now a failed list is tried again before any live message moves a mark, a new group starts at the first
  message heard live (since replaced: see the next entry), and waiting groups are read again in order.
- **A new group can start at its history** (L3). **Fixed** on 2026-11-22. The test for the new group above failed
  now and then (about 1 run in 6): a message stored while the core was down reached the driver as a prompt. MDK
  stores a message some time after it arrived, and announces a sync's messages live only once it has stored them
  all, so neither where MDK says a group ends nor which message the core hears first tells history from what is new.
  Now that is told by MDK's own time of arrival, in whole seconds. For a group with no read mark, every message that
  arrived by the second the core subscribed to MDK is history, marked read and never a prompt; every one that
  arrived after is read, once, in storage order, whatever order MDK stored or announced them in. The core reads such
  a group from its start, and starts it just before the first new message. The second is taken where the program
  subscribes, before MDK starts and before the harness starts or a connector comes, so a prompt that arrives while a
  slow harness starts is read. A message that arrived in that very second is taken as history
  ([D-111](../decisions.md#d-111-a-group-the-core-has-never-read-starts-after-what-arrived-before-the-core-did)). Review found three ways the first fix still let one through, each with a test that failed first:
  history stored after a new prompt reached the driver; the second was taken only once the harness was up, so a
  prompt that came while it started was dropped; and a read that succeeded after failing jumped the mark past a
  prompt it had found, whose announcement then came too late. A later review found a fourth: the second was kept
  only for the run, so a core that stopped after saving where a new group starts and before it could read the group
  left the next run to read, as a prompt, history stored after a new prompt. The state file now keeps the second
  with the group's first mark, and every run after goes by it (`history_is_history_after_a_restart`, which failed
  first). The simulator did not reach this, as its groups always
  started from an invitation, with a mark; its `moved` family does (see the next entry).
  The import test's check that the agent answers after the move waited for
  MDK: on an imported home, MDK up to 0.19.0 delivered nothing sent once the core had started, even after the pause
  meant to avoid [MDK #3602](https://github.com/marmot-protocol/mdk/issues/3602), and the check passed before only
  because its message arrived in the second the core started, which is now history. MDK's fix for #3602 is in the
  revision the core uses since 2026-11-22 (`7f7dcc6ca`): the check passed 15 runs of 15 there and runs again, as do
  the two tests of a core stopped just after, or five seconds after, a message (`tests/stop.rs`, each 15 of 15).
  The import tests no longer pause before they stop `wn-agent`: stopped at once after the person's last message,
  each of the six that run it, in `tests/import.rs` and `tests/import_coding.rs`, passed 10 runs of 10. Since MDK
  removed `wn-agent` (MDK pull request 4329), the import tests run no `wn-agent`: each starts from a stand-in legacy
  home, made with MDK's runtime, with `wn-agent`'s welcomer allow-list and installer files.
- **A first start that ended early took the time with it** (L3). **Fixed** on 2026-12-26
  ([#543](https://github.com/marmot-protocol/marmot-agents/issues/543),
  [D-231](../decisions.md#d-231-the-first-start-counts-for-what-is-history-also-when-it-ended-early)). The second that tells
  history from what is new was saved only once the harness ran and MDK had listed the groups. When the first start of
  an agent moved over ended before that, the next one counted from its own second, and what had come in between was
  history. Now each start saves its second as it subscribes, and later ones go by it until every group has a mark or
  a second of its own. Four tests failed first: two run the real program against MDK's test relay, with a harness
  that fails and with a stop before a connector came (`tests/stop.rs`), and two run the core on a stand-in MDK, one
  of them with groups that cannot be listed (`tests/new_groups.rs`). The simulator's `moved` family begins with an
  agent that is in its chats before its core first starts, and with starts that come to nothing; put back, the old
  way failed L1 or L3 in 120 of 200 runs (seed 0).
- **A live notice could move the mark past a message** (S10, L3). **Fixed** on 2026-11-22, on MDK master after
  0.19.0 (`7f7dcc6ca`), which can page a chat forward from a saved place in the order messages were stored here
  ([MDK #3603](https://github.com/marmot-protocol/mdk/issues/3603)). The core moved a chat's read mark to the place of
  each message MDK announced live. MDK does not promise to announce messages in the order it stored them, can
  announce one again in its recovery, and stores some with no announcement, as an import does; so a message
  announced before one stored earlier passed it, and the earlier one was never read. A catch-up read all of a chat
  each time. Now a notice only wakes the chat's reader, which reads from the mark, a page of 100 at a time, handling
  each message once and moving the mark past it and past the agent's own messages; a notice of a message already
  read reads nothing. A chat hands on at most 8 messages in each turn of the core's loop and is read on from its
  mark in the next, so a long catch-up for a harness slow to take prompts holds up no stop, no driver output and no
  other chat (`a_long_catch_up_lets_a_stop_through`, which failed first: the stop waited 59 s). The core's 10 s tick reads every chat from its mark too, for a message stored with no notice.
  The simulator's MDK now keeps only that contract: a message heard live brings no earlier one with it, those still
  to be heard come in any order, and `Reannounce` announces a stored one again (version 4 of `live`, 5 of `mixed`).
  On the core before the fix, 163 of 200 `live` runs and 122 of 200 `mixed` runs (seed 0) failed L1 or L3; after,
  every family passes 200 of 200, `disorder` too. The bug switch `mark_from_live` puts the old way back, and the
  simulator finds it. In `CoreLifecycle` the switch `LiveInOrder` is gone, live messages are taken in any order, and
  the deliberate defect `MarkFromLive` fails S10. Three tests on a stand-in MDK
  (`crates/marmot-agent/tests/new_groups.rs`) failed on the old way first.
- **Settles carried by a message are dropped** (S1). **Fixed.** The core read `settles` only from items that are
  not messages. A pending answer whose approval ends without naming it stayed pending until the driver stopped.
  A driver's event could settle another chat's request.
- **An open item can be forgotten** (S2, S3). **Fixed.** The cache of finished items could evict one that opened
  again.
- **Refusals before the rights check** (S6). **Fixed.** Someone with no rights was told an item's state instead
  of `not_allowed`.
- **Only tool output is cut** (S7). **Fixed.** A long message or plan went out over 64 KB, and the general cutter
  could still return an oversized item or drop a session's commands.
- **An owner key in the wrong form locks the owner out** (S6). **Fixed.** An uppercase key or an npub in the
  settings never matched, silently. The installers now convert npubs; the settings file should refuse what it
  cannot read.
- **Two cores on one home** overwrite each other's state. **Fixed:** MDK already refuses the second; a test shows
  it.
- **OpenClaw vouches a sender for every chat** (S5, S6). The core's own check is the backstop.
- **MDK's test relay limits each connection to 60 events a minute** by default. **Fixed:** the tests lift the
  limit, as MDK's own do.
- **A dropped send leaves an item open, or a request unsettled** (S2, L1, L2). **Fixed** on 2026-11-22, found by
  the TLA+ model (`CoreLifecycle`, the give-up and refused configurations) and then by the simulator once its
  oracle stopped letting these cases off. When the core gave up a send after ten unknown outcomes, or MDK refused
  one in a group that stays live, an item's closing version was dropped with the item already closed in the
  core, so nothing closed it in the chat, not even a restart; and a notice that settled requests was dropped
  with nothing in its place, so those requests were settled nowhere. Now the core closes such an item with a
  small version of its own, and settles such requests with a `failed` notice in place of the dropped one. What
  stands in for a dropped send is the last: if it is dropped too, as in a group that is gone, nothing takes its
  place, so nothing loops. The model checks the fix: with one send given up, or one or two refused in a live
  group, every item closes, every request is settled and the chat is told of every gap. Review found three more
  cases, fixed the same way, each with a test that failed first: an item whose close had gone out was closed
  again, as "not delivered", when a later final version was dropped; what stands in for a dropped send carried
  a session id over 64 KB that the driver chose, and was refused for it too; and a dropped `failed` notice that
  settled nothing was not replaced, so the gap went untold. **The accepted limit:** if what stands in for a
  dropped send is dropped too, in a group that stays live, the item stays open in the chat; the model assumes
  MDK does not refuse it (`LastResortTaken`), since it is as small as the core makes anything, and shows what
  happens when it does ([`last-resort-refused`](../../formal/tla/counterexamples/last-resort-refused.json)) or
  when it is given up after its tries
  ([`last-resort-given-up`](../../formal/tla/counterexamples/last-resort-given-up.json)).
- **Requests of the harness that are never answered** (L2). Found on 2026-11-23 by the TLA+ model
  (`DriverTransport`), and each shown by a test that fails against the driver. The ACP driver held a request
  from a session no chat has while a chat's session was picked, and dropped it unanswered once the pick was
  done: **fixed in #122**, which refuses it with -32002 (resource not found); the model's ACP configuration with
  such requests now passes, and the defect `HeldDropped` puts the old way back. The Codex driver never answered
  a request for a thread no chat has, nor one it could not show (a question with two questions of one id, or
  params it cannot read), and Codex waits for a reply to each: **fixed on 2026-11-23**, by refusing each with an
  error, which Codex takes as a refusal; the defects `StrayUnanswered` and `UnshownUnanswered` put the old way
  back. See
  [the model's README](../../formal/tla/DriverTransport.md#what-the-model-found).
- **An answer given before the core knows the item** (S16). **Fixed** on 2026-12-25
  ([#491](https://github.com/marmot-protocol/marmot-agents/issues/491)) and 2026-12-27
  ([#534](https://github.com/marmot-protocol/marmot-agents/issues/534)). People see an item in the chat a moment before
  the core learns that it went out. Whoever answered it in that moment was told "The agent does not know that item", and
  the agent went on waiting. Two tests that failed at random showed it. Since #533 the core finds an item by the event
  that MDK names when it takes the send. One case was left: when MDK's answer was lost, the core has no event. Now it
  asks MDK, once, what became of the chat's oldest send before it refuses. It can be no other send, because a chat's
  sends go one after the other. If MDK cannot say at that moment, the core refuses as before. The simulator had found
  neither case: its MDK never said that it still had a send queued, nobody in it answered at once, and a refusal
  settles a request whatever its reason. Now `sends`, `mixed` and `late` have both, and S16 looks at the reason.
- **Messages missing after an abrupt stop**, seen while building the importer: the next program on the same home
  sometimes never got later messages. This looks like MDK's, and goes to MDK as an issue. A related case was seen
  in the tests: right after a person makes a second group with the agent, messages between them sometimes do not
  arrive.

### Provisional, from these fixes

Built, and not yet accepted by the owner, so not in `docs/decisions.md`. What other programs see is in
[kinds 1201 and 1202](agent-kinds.md#provisional-additions): `settles` on the agent's words, `no_effect`, `failed`
for a refused send, the `cut` tags, the stand-in, and the core's close of an item whose closing version was
dropped. Besides those:

- **The settings refuse a key they cannot read.** `owner`, `invite`, and the people in `prompt` and `approve` are
  read as hex in either case or as an npub; anything else stops the core at start, naming the setting.
- **A failed save stops the core**, as a crash would, and the next start takes up what is on disk.
- **The state file** (`marmot-agent-state.sqlite3` in the home,
  [D-246](../decisions.md#d-246-the-core-keeps-its-state-in-a-database-and-writes-only-what-changed), encrypted since
  [D-249](../decisions.md#d-249-the-core-encrypts-its-state-with-a-key-made-from-the-agents-secret-key)) keeps, besides
  what it kept before: a random salt,
  made once, that is part of every token handed to MDK, so a core whose state file was lost never reuses a token
  MDK holds, and whose start is part of the ids of chats and people
  ([D-233](../decisions.md#d-233-no-agent-is-given-the-ids-of-one-before-it)); the sends not yet made, oldest
  first, each with a name that stays the same across tries, how many
  of its tries MDK dropped (the token MDK keeps it under is a digest of the salt, the name and that count),
  whether it was handed to MDK, when it was first handed to MDK under its token now, the event MDK said it will
  be when it took it under that token,
  whether it stands in for a dropped send (and so is the last), whether it is a `failed` notice that tells of
  a dropped send, for each item whether the latest version of it that went out closed it, and,
  for a turn's version that settles what the agent's words showed, the send of those words; where recently
  forgotten items stood; for a turn, the message that started it; and for the agent's words, the requests they
  settle, held until a message carries them, and the token their first message went under, which an edit names.
- **How often a send is tried.** One whose outcome is not known is tried again under the same token with no
  limit, a little later each time up to ten seconds; one MDK took and dropped is tried again under a new token,
  and given up, with a `failed` notice, after ten such tries. MDK is asked once per try whether its engine has
  taken a send; while MDK has it queued the group asks again a little later each time, up to half a second. A
  core whose driver ended waits up to a minute in all for what MDK has queued; one that is asked to stop sends for
  2.5 seconds, and leaves the rest for the next start
  ([D-220](../decisions.md#d-220-the-core-ends-a-stop-by-itself-within-4-seconds)). A send MDK no longer knows
  the token of, once the group's messages have disappeared since its first try, is given up with a `failed` notice
  that says "Something the agent sent may not have been delivered to the chat."
- **A state file with sends handed to MDK and no salt stops the core at start**, saying to move it away.
- **A group's read mark is saved before the agent accepts the group.**
- **One chat sends at most eight events in each turn of the core's loop**, then the others go; a stop sends all
  it can in its time.

## The layers

From cheapest to most thorough. Each lists what it owns.

### 1. Unit and example tests (kept)

The replay tests, hand-written cases and stand-in harnesses stay. Each regression from review keeps its test. New
rule: every unit test of a state machine checks the properties above on every step, not only the end state.

The core's integration tests, the unit tests of its run loop (`src/run.rs`) and the measurements in `tests/saves.rs`
share one stand-in for MDK and one scripted driver (`crates/marmot-agent/tests/common`). One set of checks, `rules.rs`
there, says what the core takes for granted of its Marmot side. It runs on MDK itself over its test relay, on the
stand-in and on the simulator's side, so that the last two stay true to the first. In the simulator no message
disappears and nobody reacts, so what follows from that is not checked on its side. No rule there covers files, nor a
chat that moves to a new group (`ReInit`), since MDK does that when it sees fit. The stand-in moves one when a test
says so, once the test has put the agent in the new group: that order is read in MDK's code.

**The socket's messages are checked in every language** (built 2026-11-23). The core writes and reads them through
types, and the JSON Schema made from those types is committed with an example of each message,
[`fixtures/socket`](../../fixtures/socket/schema.json); the core's tests fail when either falls behind. The Claude
Code and OpenClaw packages and the Hermes plugin check, in their own tests, that every message they send and every
event their translators make is one the core reads, that their fake cores send only what the core sends, and that
they read only fields the core sends. So a field changed on one side only fails a test.

### 2. A conformance suite for every driver

One suite, written once against the driver trait, that every driver must pass: Codex, ACP (OpenCode, Goose,
Cursor), Pi, and the socket connectors (Claude Code, OpenClaw, Hermes) through a real connector on the socket with
a fake harness behind it. It owns S1, S2, S5, S11, S12 and S13 for drivers, and for a driver whose harness starts
subagents, that each of its events names the subagent it belongs to (S14's half that is a driver's). Three connectors carry their own copy
of the settling logic today; the suite checks all of them the same way.

Each driver gets a scriptable fake harness, grown from the stand-ins that exist (`fake_pi.py`, ACP's in-memory
agent, Codex's fake), that can: write a reply short, answer late or never, answer out of order, die at any step,
serve two chats at once, and replay a recording.

**Built**, phase one (2026-11-22): [`crates/marmot-agent-conformance`](../../crates/marmot-agent-conformance/README.md).
Codex, ACP (OpenCode-, Goose- and Cursor-shaped) and Pi run 17 scenarios on fakes of their harnesses (Goose and
Cursor the ones where they differ), a death at each frame an approval's turn writes, and seven recordings replayed
through the transport, which play on only after the recorded answer. The checker names each failure by its
property: S1, S2, S5, S11, S12, S13, and S4 and `seq` for drivers besides. Twenty-four deliberate faults, put in by a
wrapper driver, are each caught as the property they break, by the check meant for them. One scenario, `send_file`,
covers the file tool of every built-in driver (Codex, Pi and the three ACP shapes, with the ACP driver's listener on, as it is by default,
[D-110](../decisions.md#d-110-an-acp-agent-gets-the-file-tool-from-a-loopback-mcp-server-on-by-default)), with five faults of its own. It found five driver
bugs, each fixed after its scenario failed: the ACP driver took, and showed as given, an
answer the agent could no longer read; the Codex driver waited for ever on a Codex that never answered; and the ACP,
Codex and Pi drivers waited for ever on a harness that stopped reading its input. Each of the last four held up
every chat. Pi's driver now stops only the stuck chat's Pi, and the suite checks that another chat's Pi serves on
meanwhile. Since 2026-12-27 the harness also holds back, or refuses, the request that opens a chat's session: the other
chats must go on meanwhile, and the messages that waited reach the harness in their order, or are refused, each once
([D-244](../decisions.md#d-244-opening-a-session-delays-only-its-own-chat)). All three drivers failed that before.
Bounded result: one or two chats, up to two sessions each, one restart.

**Built**, phase two (2026-11-24), in the suite's README: the shipped Claude Code, Hermes and OpenClaw connectors
over the core's real socket (`crates/marmot-agent/tests/conformance_socket.rs`), each with a scripted harness inside
it, for chat isolation, a request settled once, what the next connection is handed, and a connection that drops
after delivery and before the response. It found two bugs, both fixed: the core refused as failed a request whose
effect an event had already shown before the connection dropped
([D-147](../decisions.md#d-147-a-request-whose-effect-a-connector-showed-before-its-connection-dropped-was-taken)),
and the OpenClaw plugin settled an interrupt with a turn end it made up. It runs in CI's `Conformance (socket)` job.

### 3. A deterministic simulator

A new crate, `marmot-agent-sim`, that runs the real core with a fake Marmot side and scripted drivers, on a virtual
clock, from a seed. It owns S1 to S4, S10, S16, S17, L1 to L3 for the core, and the core's half of S11.

- **Faults it injects:** a crash between any two effects, a failed save, a send that fails (busy, then
  ambiguous), a send that MDK still has queued while the chat shows it, a read of what arrived that fails for a
  moment, a live message that arrives before it is stored or out of order, a lagging event stream, a driver that
  hangs, one that is not ready for a chat for a while, a socket that drops mid-request, a connector that reconnects.
- **Oracles:** the safety properties checked after every step; at the end, with faults stopped, the liveness ones.
- **Reproducible:** a run is named by its seed. A failure writes the schedule to a file that replays it exactly,
  as MDK's failure capsules do, and the simulator shrinks it to a short schedule.
- **Seam:** the core uses MDK through a concrete type today. The simulator needs that behind a small trait, which
  is internal. A second lane runs the same scenarios on MDK's real test relay, with crashes, for what a fake
  cannot show.

**Built** (2026-11-22): [`crates/marmot-agent-sim`](../../crates/marmot-agent-sim/README.md). The seam is
`marmot::Side`, which the real `Marmot` implements; the clock is tokio's, paused in a run; the run loop looks at
what it waits for in turn rather than at random, so a schedule replays exactly. It checks S1, S3, S4, S5, S10
to S12 and S14 to S17 after every step (every third scripted turn starts a subagent, which runs a command and speaks in its thread), and L1, L2, L3 and S2 at the end within 900 s of virtual time, from what the simulated MDK
stored and what the harness saw. Its MDK refuses an item that MDK's own reading of an item refuses
(`cgka_traits::agent_events`, at the revision the core depends on), and S3 fails on any such send. Runs are named `family/vVERSION/SEED/INDEX`; a failure leaves a capsule that
replays exactly, shrunk greedily. Eight families form the gate and run on every pull request. One more shows
what lies beyond an assumption: `disorder` (a message heard before MDK stores it, which MDK does not do) lost
messages until the core read every chat from its mark on its tick, and loses none since. `late` (a send that lands long after it was handed over) found the accepted duplicate
until the sends took MDK's tokens, and joined the gate then.
Six bugs fixed before are put back behind a test-only feature, and each is found. Bounded result, 2026-11-22:
36,000 runs of the gate (6 families, 1,000 runs each, seeds 0 to 5), one or two chats, up to about 120 steps
each, all passing. After `ReadFails` joined `live` and `mixed` (version 3 of each), the same day: 18,000 runs
(seeds 1 to 3), all passing; after it gained a failed list of groups, 6,000 runs of `live` and `mixed` (seeds 1 to
3), all passing. After the sends took MDK's tokens (version 2 of `sends`, 4 of `mixed`, and `late` in the
gate): 21,000 runs (7 families, 1,000 runs each, seeds 0 to 2), all passing. After the core read each chat from its mark in
MDK's insertion order (version 4 of `live`, 5 of `mixed`, and `Reannounce`): 17,600 runs (8 families with
`disorder`, 200 runs each at seed 0 and 1,000 each at seeds 1 and 2), all passing. After `moved` joined the gate, on
2026-12-26: 24,000 runs (8 families, 1,000 runs each, seeds 1 to 3), all passing. After people could answer an item
that the core does not know yet (`Pending`, S16, and a new version of every family), on 2026-12-27: 90,000 runs (all 9
families, 5,000 runs each, seeds 2 and 3), all passing. After a message could wait for the harness (`Unready`, S11, and
a new version of `crash`, `driver` and `mixed`), the same day: 120,000 runs (those 3 families, 10,000 runs each, seeds
2712, 4417, 6283 and 9031), all passing. After the core saved less often, which moves the places of the crashes
([D-246](../decisions.md#d-246-the-core-keeps-its-state-in-a-database-and-writes-only-what-changed), and a new
version of `crash`, `sends`, `live`, `late`, `moved`, `mixed` and `disorder`), on 2026-12-28: 24,000 runs (the 8
families of the gate, 3,000 runs each, seed 7), all passing. Not yet: the connector that
drops mid-request and the one that reconnects (left to the conformance suite, which owns the socket), files, and
the second lane on MDK's real relay.

### 4. Formal models

**TLA+**, checked with TLC, as MDK does, so both projects use one tool and one way of working. Each model has a
fair configuration that must pass, and an unfair one that must produce a counterexample, which is committed as a
simulator scenario. CI checks every model on small bounds when a model changes, and every night. That says nothing about
the code, so when code that a model follows changed, the summary of a pull request's run into `master`, and of
`canary`'s, names the model to look at
([D-240](../decisions.md#d-240-the-tla-models-are-checked-when-they-change-and-every-night)).

| Model | What it covers | Owns | Status |
| --- | --- | --- | --- |
| `CoreLifecycle` | The conversation, the run loop, saving and crashing: requests pending and settled, items and versions, read marks, sessions | S1 to S4, S10, S12, L1 to L3 | Built, in [`formal/tla`](../../formal/tla/README.md): checked on small bounds, with its counterexamples, defects and reachability probes. It found two gaps when a send is given up or refused in a live group (S2, L1, L2), since fixed and checked; see its README |
| `DriverTransport` | One driver's side, for any harness: requests in flight, effects awaiting settlement, a dropped wait, a restart of the harness, two chats | S1, S5, S11, S13, L1, L2 | Built, in [`formal/tla`](../../formal/tla/DriverTransport.md): Codex's, ACP's and Pi's shapes and two chats on one harness, checked on small bounds, with a deliberate defect for each bug #118 and #122 fixed in what it models. It found three requests of the harness that were never answered, all fixed: ACP's, while a session is picked, in #122; two in Codex, on 2026-11-23; see its README |
| `SocketProtocol` | The hello, a request answered while events arrive, a connector going and another coming, one at a time; for each kind of connector, what survives a connection | S11, L4 | Built, in [`formal/tla`](../../formal/tla/SocketProtocol.md): checked on small bounds. It showed that a connector kept across connections must forget what the old core knew, and that a connector must answer a request once its harness has it, both fixed for Hermes and Claude Code; see its page |
| `InstallUpgrade` | An install script's upgrade of the core, the support files, Pi's image tag and a gateway's plugin, killed or stopped at any step, then run again or followed by another harness's install, or another agent's | U1, U2, U3, L1 (its own) | Built, in [`formal/tla`](../../formal/tla/InstallUpgrade.md): checked on small bounds. It found two windows in which a TERM or a kill left Pi's image tag, or the person's Hermes plugin, apart from the files they go with, both fixed; with two Hermes agents since 2026-11-25, it catches a second agent's install ending the first's plugin change half made (#180), fixed; see its page |
| `ActivityHoldBack` | The full activity held back from a chat that is no longer the owner's two-person chat (D-136), while MDK may hold a send already handed to it, or have let go of its token | S1, S3 for D-136 (H1, H2), L1, D-136's privacy (H4), and D-109's untold outcome (H5) | Built, in [`formal/tla`](../../formal/tla/ActivityHoldBack.md): checked on small bounds. It found that a send MDK was handed and the core held back settled its request twice and could start its item twice, fixed; and that a send tried again without the native message it was first handed with, which MDK refuses, did the same, fixed; it catches, since 2026-11-25, a send MDK was handed handed to it again after someone joined, which MDK can take as new, and a send MDK let go of held back as one it never took, both fixed ([D-152](../decisions.md#d-152-a-send-mdk-was-handed-in-a-form-its-chat-is-no-longer-sent-is-asked-after-never-handed-again)); and it shows that MDK posts what it keeps to whoever is in the chat then, a limit accepted for the pilot ([D-148](../decisions.md#d-148-for-the-pilot-a-send-of-the-full-activity-that-mdk-keeps-and-posts-after-someone-joins-is-an-accepted-limit)); see its page |
| `Gateways` | Small models of OpenClaw's approval vouching and Hermes's held turn end | S5, S6, S1 | Planned ([the inventory](../../formal/tla/inventory.md) ranks it fifth) |

Model traces then drive the code: a trace the checker produces is replayed against the real conversation, and
against the simulator, to show the code takes the same steps (trace validation).

### 5. Bounded proofs with Kani

For small pure functions where every input of a bounded size can be checked: cutting an item to fit (S7: never
splits a character, always shrinks, always ends), matching typed commands (S6), the rights check (the owner always
passes, nobody else is ever the owner), token comparison, the socket's line reader, how a message cut short is
finished, and how request and item ids are formed (S13).

**Built** (2026-11-24), with Kani 0.68.0, in `proofs` modules of the core that only `cargo kani -p marmot-agent`
builds. Each proof is over every input up to its bound:

| Proof | Property | Bound |
| --- | --- | --- |
| `s6_the_owner_always_passes`, `s6_nobody_else_is_the_owner` | S6: the owner holds both rights; anyone else holds a right only where the settings give it | three keys in every place (a key is the owner, listed, or neither), up to 2 people listed, every `Who` and right |
| `the_token_is_taken_only_when_it_is_the_cores` | D-038: the token comparison is equality | every pair of ASCII strings of up to 4 bytes |
| `s11_a_take_ends_lines_at_newlines_and_holds_no_more_than_the_limit` | S11, D-033: the line reader ends a line at its first newline only, never over the limit, and holds no more than it | two parts of up to 3 bytes, a limit of up to 3 |
| `s7_a_cut_keeps_whole_characters` | S7: where a cut keeps a text's start and end falls on whole characters, keeps no more than it means to, and the two never overlap | every text of up to 8 bytes, of any characters, and every amount kept short of all of it |

Not built: **how a message cut short is finished**, a few lines inside the asynchronous write to a harness (`Link`) over
tokio's pipe, which Kani cannot run; taking them out to prove a counter is worth less than the test that drops the wait
at every byte, and the conformance suite's death and dropped wait at every frame, which own S11 there. **How ids are formed** (S13): an item's key is the
chat's id and the harness's item id joined, and a request's id a counter, each made with `format!`, whose
machinery is too large for a bound that says anything; the conformance suite and the simulator own S13. **That a
cut always shrinks and keeps its marker**, over whole items: a proof of it, on 140 bytes of text, did not finish in
half an hour (`format!` again), so the carrier's property tests own it, and the proof is of where the cut falls.
**Matching typed commands** (S6, D-047): a proof over every ASCII text of 4 bytes ran past half an hour and 7 GB,
in the lowercasing and the line splitting; the rights property tests own it. **How a request's tags are read** (D-140): a proof over three tags, each a list of strings, took more than 12 GB,
most of a runner's memory, and did not finish; the property test against MDK's reader and the `carrier_request`
fuzz target own it. **What the core takes as an event id**: a proof over 64 bytes did not finish in half an hour;
the same tests own it.

### 6. Property tests

proptest for Rust. For the connectors, in TypeScript and Python, a small generator of our own, with no library
([D-243](../decisions.md#d-243-the-connectors-translators-are-tested-on-changed-recordings-too-and-no-line-fails-hermess-call)).

- The conversation against a small reference model, over random sequences of every input, including restarts.
- Every translator over recordings changed at random: stream chunks split, notifications repeated or reordered,
  replies dropped, restarts inserted. After each: every open item closes when the harness stops, nothing follows
  a final state, and the native message is unchanged.
- The carrier: an item read back equals the item sent, fits whenever it can, and is one MDK reads.
- File confinement against the real file system on generated trees.

Failing cases are committed (`.proptest-regressions`), and a list records each property's normal and nightly case
counts.

**Built** (2026-11-24), with proptest. Every property runs at 256 cases on a pull request and 10,000 nightly:

| Where | Property |
| --- | --- |
| `crates/marmot-agent/tests/properties/carrier.rs` | S7 and the carrier: every expected event of every harness, its strings and lists made long or hard to escape, as a version with any ids and up to 200 `settles`, fits in 64 KB, is one MDK reads as the same item, and reads back with every id, whole when nothing was cut; the agent's words fit, as their start and end around a marker |
| `requests.rs` | S6, D-140, against MDK's own reader: what the core acts on, MDK reads as the same agent, item and action, and the core hears every request MDK reads for it |
| `rights.rs` | S6: the owner always passes, nobody else is the owner; a typed command in any case at the start of any line, or anywhere where it counts there, needs approval; keys in either case or as an npub read as themselves |
| `conversation.rs` | S3 and the outbox: over the driver's events, sends, refusals, drops and restarts from the state file, an item's versions rise by one skipping only refused ones, later versions name the first event, and a send keeps its name and its token across tries and restarts, with a new token only after a drop |
| `debug.rs` | S8, D-071: no value of an event or a request appears in what any of their types prints |
| `lines.rs` | S11, D-033: the socket's lines arrive whole in parts of any size |
| `crates/marmot-agent-conformance/tests/translators.rs` | Codex's, the ACP agents' and Pi's translators over every recording with messages repeated, dropped, swapped, stripped of their `params` and `result`, and the harness dying at any line: D-007 (each native message is the message the translator was reading, or the whole value of one of its fields, byte for byte: `marmot_agent_conformance::native`, which the fuzz targets use too) and `seq` always; S2 (all closed after the harness stops) and no item reopening once ended, when messages were only repeated or the harness died |

**What they found.** The request property found that the core read the first of repeated `p`, `e` or `details`
tags of a kind 1202, and an `e` that is no event id, all of which MDK, and so every app, refuses: the core could
act on a press no app shows. Fixed, with the cases kept. Under swaps and drops, the translators' properties showed
that a translator does not survive a lost or reordered message (Codex's turn stays open when its `turn/completed`
is lost and the next turn starts). A harness writes its messages in order on one stream, so a driver does not meet
that case, and there only what holds under any input is checked.

**Built for the connectors** (2026-12-27,
[D-243](../decisions.md#d-243-the-connectors-translators-are-tested-on-changed-recordings-too-and-no-line-fails-hermess-call)),
in the tests of each package, so on every pull request. Each recording is changed 200 times, or as often as
`MARMOT_AGENT_CHANGED_RUNS` says: 5,000 nightly, the same cases every night. In one case of four its lines are only
repeated or cut off at the end. In the others they are dropped and swapped too, and fields are left out or get a value
of any other kind:

| Where | Property |
| --- | --- |
| `packages/claude-code/test/changed.ts`, and its copy in `packages/openclaw` | Whatever a line holds, the translator does not fail, every event fits the socket's schema, and D-007 holds: a native message is one that a line held, or the whole of one of its fields. The few kinds that OpenClaw's translator puts together itself hold only what came. When lines were only repeated or cut off at the end, nothing but a session opens again once it ended, and S2 holds for Claude Code: all is closed after the session ends |
| `python/tests/test_changed.py`, with `changed.py` | The same for Hermes, through the plugin's `Connector.record`, as Hermes's calls go. A turn may open again too, because Hermes can report one complete and then [start it again](../reference/hermes-messages.md) |

The core numbers a connector's events itself, and closes what is open when a gateway goes, so `seq`, and S2 for OpenClaw
and Hermes, are the core's to hold.

**What they found.** Hermes's plugin failed on 2,700 of 5,400 changed recordings, in 30 places, 763 of them in `send`,
and Hermes's own call would have failed with it. The other two translators failed on none, but 795 of Claude Code's 6,000
and 375 of OpenClaw's 7,800 made an event that the core cannot read, such as a tool whose name is a number. In 576 of
OpenClaw's, an event held another native message than had come, nearly always an empty object. All are fixed.

Not built: **the conversation against a reference model** (the simulator does this for the whole core, and the
outbox property above for the conversation's sends); **file confinement on generated
trees**; and **the read mark only moving forward**, which lives in the run loop that only the simulator drives (S10,
with the `mark_from_live` bug switch). Comparing each translator with the Python prototype on changed recordings was
planned too, and went with the prototype
([D-242](../decisions.md#d-242-each-drivers-replay-test-writes-its-expected-events-and-the-python-prototype-is-gone)).

### 7. Fuzzing

cargo-fuzz targets for everything that reads input from outside: the socket's line reader and messages, the
hello, each driver's translator, Pi's records, the carrier's tags, the settings file, and the saved state. The
recordings are the starting corpus. Run nightly.

**Built** (2026-11-24): [`crates/marmot-agent-fuzz`](../../crates/marmot-agent-fuzz/src/lib.rs), eleven targets,
each asserting more than not failing where it can: the socket's line reader (lines as written, none over the
limit), the hello (one taken has the token and the protocol), everything a connector writes after its hello,
through the real socket reader (each event carries the harness and the next `seq`), a kind 1202 against MDK's
reader, a kind 1201 or an edit read, written again and read back, the settings file (every key lowercase hex),
the saved state (its rows, or the file of a core before 0.3; written back as read, and started on), Codex's, the
ACP agents' and Pi's translators (D-007 and `seq`), and the import's readers of env files and unit lines. The
seeds are the socket's examples, every
recording, the expected events as the core writes them, and settings and state files; a stable test runs every
check over them on each pull request. Nightly, each target runs five minutes from its seeds and what earlier
nights found.

### 8. Mutation testing

cargo-mutants on the core and the drivers, nightly, to find code no test notices changing. MDK's practice is kept
too: a few hand-made mutants per model property, to show each check catches what it claims.

### 9. Privacy checks

For S8: a scan of the source that refuses printing or logging of values, as MDK's `tracing_audit` does; and a
canary test, where the simulator and the real scenarios put unique marker strings in message text, paths and keys,
then check that no log, debug output, file or recording contains one.

### 10. Real harnesses

The scenarios against real harnesses stay. Claude Code's and Codex's run in CI on the
[model double](#11-a-model-double); the gateway tests use it too, and need Docker, so they run in the full
gate only ([In CI](#in-ci)); the rest run by hand. Most tests use recorded
sessions instead of live models. The scenarios that need a model (OpenCode, Goose, Pi, OpenClaw and Hermes), and the
recorders in `tools/record`, read it from these names, with no default anywhere in the code
([D-100](../decisions.md#d-100-the-installers-defaults)):

| Name | What |
| --- | --- |
| `MODEL_BASE_URL` | An OpenAI-compatible endpoint |
| `MODEL_NAME` | The model, as the endpoint names it |
| `MODEL_KEY_FILE` | The file that holds the endpoint's key, readable by its owner alone |
| `OPENCODE_MODEL` | For OpenCode, which reaches models through its own providers: the model as OpenCode names it |

Each comes from the environment, or else from `tests.env` at the top of the repository, which git ignores and
which may give each name once;
[`tests.env.example`](../../tests.env.example) shows it. No model key is in CI ([D-127](../decisions.md#d-127-real-harnesses-run-in-ci-on-the-model-double-with-no-model-key)): in CI, a
scenario runs on the [model double](#11-a-model-double), and one that needs a real model runs by hand, with
these names.

### 11. A model double

Status: decided ([D-127](../decisions.md#d-127-real-harnesses-run-in-ci-on-the-model-double-with-no-model-key), 2026-11-23): real harnesses run in CI on the double, with no model key in CI;
cassettes are recorded through numes on a non-vendor model; replay reports a newer harness version and does not
fail on it; a cassette over 14 days old is a warning on a pull request and a line in the nightly run's summary, failing nothing
([D-221](../decisions.md#d-221-an-old-cassette-is-reported-and-fails-only-when-its-replay-no-longer-matches)); the gateways
stay scripted. Claude Code and Codex run on it; the matching rule and the
formats' details are internal.

The scenarios against real harnesses need a signed-in harness or a model key, so they never run on a pull request,
and Codex and Claude Code have no free model. The model double runs the **real harness program** against a
small local server of ours that speaks the providers' wire formats, so only the model is fake. OpenAI tests
Codex the same way, with a mock server streaming scripted Responses events.
[`tools/model_double`](../../tools/model_double/README.md) has the server, its tests and how to use it.

```text
 scenario ──► core ──► driver ──► real harness ──HTTP──► model double ──(record only)──► real model
                                  (Claude Code,          scripted | replay | record
                                   Codex, Hermes …)
```

**What the spike showed** (each on 2026-11-23):

| Unknown | Result |
| --- | --- |
| Claude Code, as our driver runs it (Agent SDK 0.3.326, Claude Code 2.1.326) | Works. `ANTHROPIC_BASE_URL` and a dummy `ANTHROPIC_API_KEY`, a cleared environment, a new `HOME` and `CLAUDE_CONFIG_DIR`: no sign-in is read. The whole M2 scenario passes through the core: thinking, text, a `Bash` call needing approval, an interrupt while it waits, a new session, a crash mid-command, `send_file`, a move to another folder. About 17 s. |
| Codex (`codex app-server` 0.171.0, as `marmot-agent-codex` runs it) | Works. A new `CODEX_HOME` whose `config.toml` names a `[model_providers.double]` with `wire_api = "responses"` and an `env_key` holding a dummy: no ChatGPT sign-in. The whole M1 scenario passes through the core, including approvals of `exec_command`. About 9 s. |
| Gateways on Chat Completions | Works. The gateway move tests (`tests/import_gateways.rs`) now run on the double, scripted, in place of the stub model they had; Hermes's and OpenClaw's pass, with the old plugin (since MDK pull request 4329, a small stand-in for it) and ours (about 4 min each, most of it Docker). OpenClaw's first run failed: it puts its runtime context in a user message of its own after the person's words, so the key's `prompt` now takes every user message since the model last spoke, as the stub did. OpenCode, Goose and Pi take the same OpenAI-compatible address. |
| Cursor | Not possible. `--endpoint` points at Cursor's own backend (its first call is `POST /auth/exchange_user_api_key`), and the agent's loop runs on Cursor's servers. Left out. |
| Recording through numes | numes serves Chat Completions only (`/api/v1/chat/completions`; `/responses` and `/messages` are 404). The double translates an Anthropic Messages or Responses request to Chat Completions and writes the reply back in the harness's format. A Claude Code turn was recorded this way on a free model and is replayed on every run. A Codex turn recorded the same way, by hand; it is not committed. |

**Modes.** *Scripted*: the test states the model's replies, by words of the prompt and step. *Replay*: from a
committed cassette, refusing (with a 400, which no harness retries) any request it has no exchange for.
*Record*: forwards to a real model and writes the cassette; it runs in a container that has the key file mounted
read-only and nothing else of it. A cassette holds a header (harness, version, date, format) and, per exchange,
only the request's key and the reply: no header, key, system prompt or request body, so it holds little to scrub.

**The matching rule.** A request's key is `kind` (`main` if it offers tools, `side` if not), `prompt` (the last
user message that is a person's words, with every tagged block such as `<system-reminder>` or
`<environment_context>` removed and spaces collapsed), `after` (how many model replies follow that prompt) and
`last` (`prompt`, or the names of the tools whose results came). Replay matches on all four, and when only
`last` differs it says so: the harness renamed a tool, or answers in a different order. A replay test also fails
when an exchange of the cassette was never asked for, and checks the chat got the recorded reply. The system prompt, the
tool list, ids, model names and headers are left out. Evidence: the cassette recorded with Claude Code 2.1.326
replays against 2.1.330 with every request matched, and against 2.1.300 with both main requests matched, though
the three versions' system prompts and tool lists all differ (2.1.300 offers 20 tools, the others 12). 2.1.300
also sent two side requests (an auto-mode safety classifier, in `-p` mode) the cassette does not hold, which
strict replay reported. That is the rule working: a new kind of request is a change to look at.
Until that changes, the gateways stay scripted ({D127}): they put a timestamp, a session id and the host in the prompt itself (OpenClaw writes `[Mon
2026-11-23 08:21 UTC] Conversation info: …`), so a gateway cassette would never match as it is. Before
recording one, the rule needs to drop those, or match the recorded prompt by the scenario's own words, as
scripted mode does.

**Dependencies.** None. The double is Python's standard library (about 700 lines with the translation), as the
Pi fakes already are; the Rust side starts it with `python3`. A mocking crate would not help: the work is the
three wire formats, and no crate has those. Recording uses the `python` image the repository already pins. The stub model the gateway tests had, about 130 lines of Rust, is gone.

**What CI needs.** For scripted and replay: `python3`, Node 24 with `npm ci` in `packages/claude-code`, and a
pinned Codex package, which the core's tests job installs with its checksum (`.github/actions/harnesses`). Codex runs commands in bubblewrap, which is
in the package and not in the `codex` binary, and the job lifts Ubuntu 24.04's limit on unprivileged user namespaces for it. No Docker, key or network to a model. Recording needs Docker and a key, on the owner's
machine.

**Maintenance.** The formats drift. Each harness release can need a new event or field: Claude Code 2.1.326 put
its environment in a `system` message inside `messages`, and retries any 5xx ten times. A drift shows up as a
failing scenario, and the fix is in one file. Scripts drift with the scenarios they serve, in the same file.

**Staleness.** `tools/model_double/check_cassettes.py` needs no model key. It reports cassettes over 14 days old
and newer harness releases: pull requests run it offline in `Recordings` to warn on old cassettes, and the nightly
run also looks up releases for its summary. The script exits 0 whatever it finds and fails nothing; a missing
folder is still an error, exit 2 ([D-221](../decisions.md#d-221-an-old-cassette-is-reported-and-fails-only-when-its-replay-no-longer-matches)). Drift fails the replay test
`claude_code_replays_a_recorded_turn` instead. That test runs in `Rust tests (core)` (hourly canary run,
external pull requests, and those labelled `ci:full`) and nightly in `Coverage report`. It prints the Claude
Code version when it differs from the cassette's and does not fail on that, because every pull request that
bumps a harness would then need a new recording, which needs a key.

## What a save costs

Measured on 2026-11-24 (issue #155), by `crates/marmot-agent/tests/saves.rs`, an ignored test run by hand:

```sh
# MARMOT_AGENT_SAVES_DIR is a folder on the disk to measure, such as /var/tmp
MARMOT_AGENT_SAVES_DIR="/var/tmp" MARMOT_AGENT_SAVES_BACKLOGS=0,50,500,2000 \
    cargo test --release -p marmot-agent --test saves -- --ignored --nocapture
```

The workload: the real core on a stand-in for MDK with two chats. In a group, MDK is busy for every send, so each
thing the agent says there, a 1 KB message, waits in the outbox; in the owner's two-person chat an approval waits.
For each backlog the agent says that many things in the group, the owner answers the approval, and the core
stops. A save was then `Core::save` and `Store::save`: the state cloned, made into JSON, written to a new file, synced,
renamed over the old one, and the folder synced.

The machine: an Intel i9-10850K (20 threads), 62 GB of memory, Linux 6.12, the state on ext4 (`relatime`) on a
software RAID 0 of two NVMe drives, a release build, the system's default write-back, and nothing else told to
sync. The machine was shared, and it had just been rebooted: the rows below, before the change, are from a run at
09:47, two minutes after a reboot, before the other work on it had started again, at a load average of about 6.
Runs at a load of 20 to 45 took up to twice as long, once 8.4 s for the answer at the largest backlog, which a
quiet run did not repeat.

| Waiting in the outbox | State file | Writes per new message there | Last backlog event | Writes before the answer reaches the driver | Answer to driver | Writes in a stop | Stop | One save alone, of which JSON |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0 | 2 KB | (none) | | 1 | 4.9 ms | 12 | 59 ms | 4.9 ms, 4 µs |
| 50 | 183 KB | 2 | 14 ms | 1 | 5.6 ms | 12 | 77 ms | 5.4 ms, 0.1 ms |
| 500 | 1.8 MB | 2 | 23 ms | 1 | 7.3 ms | 12 | 112 ms | 8.6 ms, 1.0 ms |
| 2,000 | 7.3 MB | 2 | 55 ms | 1 | 27 ms | 12 | 299 ms | 25 ms, 8.9 ms |

The bytes written are the writes times the state file: each waiting 1 KB message adds about 3.6 KB to it. What
it showed:

- **The answer waits for one save.** The read mark and the request it admits go to disk in one write before the
  driver has the answer, as they must (D-037, D-070). That write costs the whole state: about 5 ms, the two syncs,
  at any small size, and 25 to 40 ms at 7 MB. Writing the JSON is a fifth of it; the rest is writing and syncing.
  A backlog in another chat slows every chat's step by that much, and no more.
- **A backlog costs most while it grows.** Each new message in a chat that waits was saved twice, the second time
  unchanged: the core saves before each act and again at the end, and the send waited for its group's next try.
  So building a backlog of N wrote about 3.6 KB × N² in all: 0.9 GB for 500, 14 GB for 2,000.
- **A stop** saved 12 times, five of them unchanged, and took 60 to 300 ms. Those runs started counting the stop
  when the driver had the answer, so one of the 12 may be the answering step's own last save.

Built from this: a save of the state the store last wrote now writes nothing. A fault still meets every save, so
the simulator and the crash tests put crashes where they did. The state file's format is unchanged.

After the change the bench counts what the store writes, at the write itself, and starts the stop once the
answering step has ended. The last backlog event is timed from handing it to the core to the driver being asked
for the next, so it is one step: the core reading the event and saving. The table before the change started that
clock once the event was handed over and stopped it when the bench next looked, a millisecond at most later. One
run, at 15:10 on 2026-11-24, on the same machine and disk, with nothing else of this work running but at a load
average of 12 to 13 from other work on the machine:

| Waiting in the outbox | Saves (writes) per new message there | Bytes written building it | Last backlog event | Writes before the answer | Answer to driver | Saves (writes) in a stop | Stop | One save alone, of which JSON |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0 | (none) | (none) | | 1 | 5.5 ms | 11 (7) | 43 ms | 5.4 ms, 4 µs |
| 50 | 2 (1) | 4.7 MB | 6.6 ms | 1 | 6.2 ms | 11 (7) | 47 ms | 6.3 ms, 0.2 ms |
| 500 | 2 (1) | 455 MB | 18 ms | 1 | 9.3 ms | 11 (7) | 84 ms | 9.5 ms, 2.2 ms |
| 2,000 | 2 (1) | 7.3 GB | 39 ms | 1 | 32 ms | 11 (7) | 276 ms | 73 ms, 5.3 ms |

Each new message in a chat that waits is now written once, not twice, so building a backlog writes half what it
did: 7.3 GB for 2,000, measured, where the runs before the change wrote about 14 GB. The answer still waits for
its one write, as it must. A stop writes 7 times of the 11 saves it asks for. Its time is about what it was:
each write is of the whole state. One save alone of the largest state took 73 ms here and 34 ms in an earlier run
at the same load, so a single run's times on this shared machine move by up to twice.

Not built then, and proposed only if backlogs of thousands turn out to happen: a state written without its whole
outbox each time, such as an outbox kept as a file appended to, so a save's cost no longer grows with what
waits; and one write for everything a stop closes, not one for each. Issue #499 has
[built the first](#rows-instead-of-one-file-499), for everything that the core keeps.

### Many finished items (#461)

A busy agent's state file grew to 5 to 15 MB without any backlog: the core keeps its last 2,048 finished items,
and each finished tool item kept everything its command printed. Every save cloned that state and made it into
JSON, even one that then wrote nothing, and a driver event takes about four saves. With the state file at
14 MB, the core's thread was busy with saves, it read the driver's output late, and replies came minutes late.

Now a finished tool or reasoning item keeps its ids, state, version and type, and drops its command, output,
changes and text, which nothing reads again; open items stay whole, and an older state file is slimmed when it
loads. The conversation numbers its state on each change, and a save of the state and marks its store last
wrote makes no JSON. Every save before a send is still there (S3, S4, D-037, D-070, D-109).

Measured on 2026-12-20 by `events_per_second` in `crates/marmot-agent/tests/saves.rs`, an ignored test run by
hand, with a release build on a shared build server and the state in `/tmp`:

```sh
cargo test --release -p marmot-agent --test saves events_per_second -- --ignored --nocapture
```

The core first takes 2,048 tool items that each printed 5 KB, then 300 more, each starting and finishing in the
owner's chat, and the bench times those 600 events.

| | State file | Events per second | Per event | Writes per event | Written per event |
| --- | --- | --- | --- | --- | --- |
| Before | 21.7 MB | 7.7 | 130 ms | 3 | 65 MB |
| After | 1.0 MB | 130 | 7.7 ms | 3 | 3.3 MB |

### Many chats (#469)

MDK announces each message it receives twice: as the message, and among its group's events. The core took the second
for a change of the group. So each message had it read again who is in every chat, and make its state into JSON
once per chat. Now only a change of a group has it look at every chat, and it makes JSON only when something in the
state changed.

Measured on 2026-12-25 by the same `events_per_second`. It then puts the agent in more chats, and times 20 messages
in one of them and 20 changes of its group that no chat shows, one at a time. Each time is the median, from MDK's
announcement to the core waiting for the next one. The machine is that of issue #155, at a load average of 20 to 40
from other work. The state, 1.1 to 1.4 MB, was in memory (`/dev/shm`), so a busy disk does not count.

| Chats | Received message, before | After | Change of a group, before | After |
| --- | --- | --- | --- | --- |
| 3 | 3.7 ms | 1.9 ms | 1.5 ms | 0.2 ms |
| 62 (three runs) | 88 to 140 ms | 1.8 to 2.1 ms | 78 to 95 ms | 0.4 ms |
| 242 | 1,070 ms | 3.6 ms | 1,080 ms | 4.2 ms |

What a message still costs is one write of the state. On a busy disk, two runs with 62 chats took 96 and 185 ms
before, and 17 and 28 ms after.

### Rows instead of one file (#499)

Each save still wrote the whole state, so what an event cost grew with the finished items and the chats that the core
keeps. Now the state is a database with a row for each thing kept, and a save writes the rows that changed
([D-246](../decisions.md#d-246-the-core-keeps-its-state-in-a-database-and-writes-only-what-changed)). The state notes
by itself which rows those are, in place of the number of issue #461. An event that ends in one message in the chat is
saved twice, not three times. Two tests that run with the rest hold both: `an_event_writes_no_more_however_much_is_kept`
and `an_event_that_ends_in_one_message_is_written_twice`.

Measured on 2026-12-28 by the same `events_per_second`, with a release build, on the machine and the disk of issue
#155, at a load average of 8 to 16 from other work. The core before and the core after ran in turns, three times each:

| With 2,048 finished items | Before | After |
| --- | --- | --- |
| Writes per event | 3 | 2 |
| Written per event | 3.5 MB | 9.8 KB |
| Sent to the disk per event | 3.5 MB | 79 KB |
| Per event | 21, 28 and 31 ms | 4.1, 6.2 and 7.6 ms |
| Events per second | 47, 36 and 32 | 242, 161 and 132 |
| Received message, with 62 chats | 8.0, 8.8 and 13 ms | 2.9, 2.6 and 3.8 ms |

More goes to the disk than the rows take, because SQLite writes whole pages of 4 KB, first to a file beside the
database and later into the database itself. A change of a group that no chat shows writes nothing, as before, and
takes 0.3 to 0.5 ms with 62 chats in both (the median of 1,000).

With 2,000 messages waiting in the outbox, as for issue #155, building that backlog wrote 7.5 MB in all, and 7.4 GB
before. The answer reached the driver after 2.7 ms, and after 31 ms before, and a stop took 18 ms, and 249 ms before.
The state then took 12 MB on the disk, where the old file took 7.4 MB.

Since issue #503 this bench uses the stand-in for MDK that the other tests share. It writes out each send, as the real
side does, so an event takes a little longer: 4.7 ms instead of 4.4 ms, run in turns on this disk, and 0.15 ms instead of
0.12 ms with the state in memory. What the core writes is the same.

### The state encrypted (#655)

The database is encrypted now
([D-249](../decisions.md#d-249-the-core-encrypts-its-state-with-a-key-made-from-the-agents-secret-key)), so each save
encrypts the pages that it writes. Measured on 2026-12-28 by the same `events_per_second`, with a release build, on the
machine and the disk of issue #155, at a load average of 12 to 21 from other work. The core before and the core after ran
in turns, four times each on the disk and four times each with the state in memory. SQLCipher's protection of its memory
was switched on by hand for both, because MDK switches it on for the whole program and the stand-in for MDK does not.

| With 2,048 finished items | Before | After |
| --- | --- | --- |
| Per event | 3.3, 4.7, 4.9 and 5.0 ms | 5.0, 5.1, 5.6 and 5.8 ms |
| Per event, with the state in memory | 0.33 to 0.38 ms | 0.73 to 0.78 ms |
| Received message, with 62 chats | 2.5, 2.8, 2.8 and 3.0 ms | 2.8, 2.9, 3.0 and 3.2 ms |
| Sent to the disk per event | 78 KB | 78 KB |

The state takes as much room on the disk as before.

## In CI

Pull requests keep CI fast, by running independent checks as parallel jobs
([D-094](../decisions.md#d-094-ci-on-a-pull-request-stays-under-15-minutes-and-the-rest-runs-nightly)), and CI
runs in three tiers backed by hourly `canary` and the always-on bisect agent
([D-169](../decisions.md#d-169-team-pull-requests-use-a-fast-static-gate-backed-by-hourly-canary-and-the-bisect-agent),
[D-168](../decisions.md#d-168-always-on-revert-only-bisect-agent-watches-hourly-canary-and-activates-meltdown-mode)).
Rows marked "planned" are not built yet.

| When | What |
| --- | --- |
| Fast Team pull request (~45–60 seconds, zero Rust compile; same-repo PR into `master` by a `write`/`maintain`/`admin` collaborator without `ci:full`) | Verified PR commit signatures; `tree-state` gate (fails closed when `"red"` unless labeled `tree-fix` or `revert`); hard-enforced D-162 commit trailers; `Rust format` (`cargo fmt --all --check`); `ShellCheck`; `Recordings` (with cassettes' age as a warning); `TypeScript (claude-code)` and `TypeScript (openclaw)`; `Python` (Hermes tests, socket compatibility guard, and release planner tests); `Documents` (`lychee`); and `CI passed` (`tools/ci` tests + expected-job check) |
| External / fork pull request into `master` (aimed at under 10 minutes), or any PR labeled `ci:full` (full gate) | All of the fast checks above (with trailers advisory for outside contributors), plus Clippy, the workspace's tests in two jobs side by side (with the conformance suite and real Claude Code and Codex on the [model double](#11-a-model-double)), `Conformance (socket)`, `Simulator` (20 runs of each family from seed 0, in release with our own crates' debug checks; 200 on `ci:full`), `Install scripts`, property tests at 256 cases each, fuzz targets' seed checks, and TLC on small bounds when the models changed ([D-240](../decisions.md#d-240-the-tla-models-are-checked-when-they-change-and-every-night)), with the Docker gateway tests and the Kani proofs on `ci:full`. External PRs are merged only by a write collaborator reviewing the head commit. Planned: the privacy scan |
| Pull request whose target is not `master`, and every push to `release/*` ([D-239](../decisions.md#d-239-a-stable-release-is-built-only-from-a-commit-that-passed-the-full-gate)) | The full gate, as hourly `canary` runs it but always with every model, because canary tests only `master`. A stable tag is built only when a full gate passed on exactly its commit |
| Hourly `canary` (`.github/workflows/canary.yml`, skipping when `master == canary`; [D-161](../decisions.md#d-161-ci-no-longer-runs-on-pushes-to-master), [D-163](../decisions.md#d-163-hourly-canary-runs-the-full-gate-on-master-and-refreshes-build-caches), [D-168](../decisions.md#d-168-always-on-revert-only-bisect-agent-watches-hourly-canary-and-activates-meltdown-mode)), aimed at under 30 minutes | All of the above whatever changed, but the models only when they changed since the commit `canary` is at ([D-240](../decisions.md#d-240-the-tla-models-are-checked-when-they-change-and-every-night)); the simulator at 200 runs of each family; the gateway tests, which need Docker and no key (a real Hermes and a real OpenClaw on the model double, scripted, after a fresh install and after an old install moved over); the Kani proofs; refreshes `master` caches and fast-forwards `canary` on green. Watched by the revert-only bisect agent |
| Nightly (`.github/workflows/nightly.yml`, on the verified `canary` branch; [D-164](../decisions.md#d-164-nightly-verification-runs-against-the-verified-canary-branch)) | The simulator on a new seed each night, 5,000 runs of each family, its capsules kept; TLC on every model's small bounds, and on `CoreLifecycle`'s larger bounds, safety only (liveness there takes hours and is run by hand); a coverage report (`cargo llvm-cov`, a report only); mutation testing on a 64th of the core's mutants (leaving out the simulator's hooks, the Kani proofs, and hand-written `Debug::fmt` impls), by the day of the year the run was created (so a rerun tests the same shard), so each shard runs about every two months — missed mutants are reported to a tracking issue without failing the job, while timeouts and failing baselines fail it; the cassettes' age and newer harness releases, reported in the summary without failing the run (`check_cassettes.py`, [the model double](#11-a-model-double)). The property tests at 10,000 cases each, and the connectors' over 5,000 changes of each recording; every fuzz target for five minutes. A failed job opens an issue, with the timeouts or baseline exit code, or the fuzz targets that failed |
| Weekly (planned) | Long simulator campaigns |
| After each run of CI, Canary or Nightly that was run again, and daily (`.github/workflows/flake-report.yml`) | The flaky job tracker: one issue that ranks the jobs that failed and then passed when they were run again, below |

### Flaky tests

A job that fails in one attempt of a run and passes when it is run again, on the same commit, is flaky, and one
issue, "Flaky job tracker", counts both the jobs and the individual tests
([D-143](../decisions.md#d-143-one-issue-tracks-the-ci-jobs-that-flake),
[D-171](../decisions.md#d-171-the-flaky-tracker-names-individual-tests-from-machine-readable-junit-results)).
`tools/ci/flake_report.py` lists the runs of the last 14 days that were run again, and the jobs of each attempt,
and counts each job that failed, or timed out, and then passed, by its workflow and name; the `CI passed` gate
counts only when every other job's latest result up to its attempt passed. A job's name is shown only if the
default branch's workflow files name a job so, since a pull request's CI runs the pull request's own workflow; any
other is counted under one label.

To name individual flaky tests without reading job logs, CI's Rust jobs run through pinned `cargo-nextest`
(`.config/nextest.toml`, `.github/actions/nextest`), TypeScript jobs use Node 24's built-in `--test-reporter=junit`
alongside `spec`, and Python unittest jobs run through `tools/ci/unittest_junit.py` (stdlib-only). Each test job
uploads its JUnit XML only `if: failure()` under `junit-<job-slug>-attempt-<N>`, adding no upload cost to passing
runs. For flaky jobs on trusted same-repository runs (never fork pull requests), `flake_report.py` downloads that
attempt's artifact with strict zip-bomb and DTD/ENTITY limits and extracts only `<testcase>` `classname` and `name`
values from failing cases — never stdout, stderr, stack traces, or failure messages. Missing, expired, oversized,
or malformed artifacts fall back gracefully to counting the job without test names.

The issue ranks both tests (`## Flaky tests`) and jobs (`## Flaky jobs`) by flakes in the last 30 days, then in
all, with where they happened, when they were first and last seen and a link to the latest job. The script keeps
its counts in the comment that ends the issue's body (upgrading version 1 state to version 2 automatically), so a
job is counted once however often it runs; when that comment cannot be read, the body is empty, or the comment no
longer fits, the run fails and the issue is left as it was. A job that failed in every attempt is not counted until
a rerun passes. To fix a flake, start from the named test and the job's log, make the test fail on purpose under
load (many copies at once, or the process stopped for a moment again and again), and fix what it waits on, not its
timeout.

When nothing but tests that the issue names failed in hourly `canary`, `master` stays open: the bisect agent runs the
failed jobs of the run again, tries the commit up to four times in all, and names the tests on the canary issue
([D-217](../decisions.md#d-217-known-flaky-tests-do-not-freeze-master)). It also runs the failed jobs again, once,
when the issue does not name the test yet. If they pass, the tracker counts the test by itself; if they fail again,
`master` freezes ([D-223](../decisions.md#d-223-a-canary-failure-that-may-be-random-is-run-again-in-the-same-run)).
By hand, rerun the failed jobs of the run too, and start no new run, or the tracker does not learn of the test.

## In what order

1. **Fix what is known**, each with its failing test first. This also starts the "sends that survive a crash"
   item of M4.
2. **The simulator seam and the `CoreLifecycle` model**, together, since they share one picture of the core.
3. **The conformance suite and the scriptable fakes.**
4. **Property tests, Kani proofs and fuzzing.**
5. **Trace validation, mutation testing, the nightly lanes.**

## Decided

1. TLA+ with TLC for the models, as MDK uses
   ([D-093](../decisions.md#d-093-the-core-and-the-drivers-are-verified-in-layers-with-tla-models-at-the-top)).
2. The development tools: proptest, Kani, cargo-fuzz (on the nightly compiler, in its own job) and cargo-mutants.
   None ships in the program.
3. The real-harness scenarios run in CI on the model double, with no model key in CI at all
   ([D-127](../decisions.md#d-127-real-harnesses-run-in-ci-on-the-model-double-with-no-model-key), which replaces
   the nightly runs with a key of
   [D-094](../decisions.md#d-094-ci-on-a-pull-request-stays-under-15-minutes-and-the-rest-runs-nightly)).
4. Pull-request CI under 15 minutes, with caching and parallel jobs.
5. The order above, fixing what is known first.
