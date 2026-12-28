#!/usr/bin/env python3
"""Checks the TLA+ models: every case must end as it says.

    python3 tools/tla/check.py [--out DIR] [--bounds small|larger] [--model NAME]
                               [--only NAME ...] [--except NAME ...] [--counterexamples]
                               [--limit MINUTES]

The models, each with its README: CoreLifecycle (formal/tla/README.md), SocketProtocol
(formal/tla/SocketProtocol.md), whose cases are named `socket-...`, DriverTransport
(formal/tla/DriverTransport.md), whose cases are named `driver-...`, InstallUpgrade
(formal/tla/InstallUpgrade.md), whose cases are named `install-...`, and ActivityHoldBack
(formal/tla/ActivityHoldBack.md), whose cases are named `hold-...`. The cases on the small
bounds, the default, which CI runs when a model changed, and the nightly workflow always (D-240):

- the fair configurations (CoreLifecycle's, SocketProtocol's for each kind of connector, and
  DriverTransport's for each harness's shape), and those that let a send be refused or given up,
  pass every property;
- the unfair ones, the configurations that drop an assumption, and those that show what a model
  found in the code and is not fixed yet, fail as stated;
- each deliberate defect (`Bug`) fails the property it is named for: each check is shown to
  catch its bug;
- each reachability probe fails: the states the properties speak of are reached, so no pass is
  empty.

With --bounds larger, CoreLifecycle's fair configuration on the larger bounds of
formal/tla/README.md runs instead, safety only, which must pass; the nightly workflow runs it.
--bounds larger-liveness checks the liveness properties on the same bounds, which did not finish
in two hours on a CI runner, so it is run by hand. The other models have no larger bounds.

Each case runs TLC through tools/tla/run.sh in a folder of its own under --out, which keeps its
configuration and its log. A line per case gives the result and the state counts TLC reported.
TLC can hang, so with --limit, which the nightly workflow sets, a case that takes longer is
stopped and runs once more.

A case that is a committed counterexample has its schedule made from TLC's trace by
tools/tla/schedule.py (tools/tla/schedule_driver.py for DriverTransport), in the model's action
names, and compared with the committed formal/tla/counterexamples/<name>.json: a schedule that
changed fails the check. With --counterexamples, the schedules are written again instead.
"""

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from schedule import constants_of, named_steps_of, schedule_of  # noqa: E402
import schedule_driver  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
MODEL_DIR = ROOT / "formal" / "tla"
COUNTEREXAMPLES = MODEL_DIR / "counterexamples"
CORE, SOCKET, DT = "CoreLifecycle", "SocketProtocol", "DriverTransport"
IU, AH = "InstallUpgrade", "ActivityHoldBack"
MODELS = (CORE, SOCKET, DT, IU, AH)
RUN = ROOT / "tools" / "tla" / "run.sh"

PASS = "pass"
TEMPORAL = "temporal"


def invariant(name):
    return "invariant " + name


FAIR = "CoreLifecycle.fair.cfg"
GIVEUP = "CoreLifecycle.giveup.cfg"
REFUSE = "CoreLifecycle.refuse.cfg"
READFAIL = "CoreLifecycle.readfail.cfg"
SAFETY = {"PROPERTIES": None}  # drops the liveness properties: safety only


class Case:
    """A configuration, the changes to it, what TLC must say, and the counterexample it is."""

    def __init__(self, name, cfg, expected, changes=None, counterexample=None, what=None,
                 fixed=False):
        self.name = name
        self.model = cfg.split(".")[0]
        self.cfg = cfg
        self.expected = expected
        # A change replaces the line that starts with its key; INVARIANTS and PROPERTIES lines
        # are added when the configuration has none, and removed when the value is None.
        self.changes = changes or {}
        self.counterexample = counterexample
        self.what = what
        self.fixed = fixed


def mutant(bug, prop, cfg=FAIR, name=None, **more):
    return Case(name or f"bug-{bug}", cfg, invariant(prop),
                {"Bug": f'"{bug}"', "INVARIANTS": prop, **SAFETY, **more})


def temporal_mutant(bug, prop, cfg, name=None, **more):
    return Case(name or f"bug-{bug}", cfg, TEMPORAL,
                {"Bug": f'"{bug}"', "INVARIANTS": None, "PROPERTIES": prop, **more})


def probe(name, cfg=FAIR, label=None, **more):
    return Case(f"reach-{label or name}", cfg, invariant(name),
                {"INVARIANTS": name, **SAFETY, **more})


# The cases about telling the chat of a dropped version have no prompt: it plays no part there.
NO_PROMPT = {"Prompts": "{}"}
# MDK refuses two sends to the live group: the last resort is reached again, as it is not with one.
TWICE = {"MaxRefusals": "2", **NO_PROMPT}


CASES = [
    Case("fair", FAIR, PASS),
    Case("unfair", "CoreLifecycle.unfair.cfg", TEMPORAL,
         counterexample="unfair-mdk-never-answers",
         what="Without FairMdk, MDK never takes a step again once a send is queued: the notice "
              "that settles r1 is never posted (L1). The send stays enabled; it is never taken, "
              "so the trace ends in a stutter."),
    Case("no-token-dedupe", "CoreLifecycle.duplicate.cfg", invariant("S3"),
         counterexample="duplicate-first-event",
         what="Without TokenDedupe, as before MDK 0.19.0's token-based sends: a send MDK posted, "
              "a failed save, a restart, and the send tried again, which MDK does not know for "
              "the one it posted; the chat has two first events for one item (S3)."),
    Case("live-out-of-order", FAIR, invariant("S10"),
         {"Bug": '"MarkFromLive"', "INVARIANTS": "S10", **SAFETY},
         counterexample="live-out-of-order",
         what="MarkFromLive, the core before MDK #3606: MDK hands a later message over first, "
              "the core handles it and moves the read mark to its place, past the earlier one, "
              "which is then never read (S10). The core now reads from the mark instead."),
    Case("live-before-store", "CoreLifecycle.livestore.cfg", TEMPORAL,
         counterexample="live-before-store",
         what="Without LiveAfterStore and without TickCatchUp: MDK hands a message over before "
              "storing it; the chat's reader finds nothing new, and MDK does not hand it over "
              "again once stored. Nothing reads it until the core starts again (L3)."),
    # With the core's tick, which reads every chat from its mark, such a message is read (L3).
    Case("live-before-store-tick", "CoreLifecycle.livestore.cfg", PASS, {"TickCatchUp": "TRUE"}),
    # A read that fails for a moment (NotNow) leaves the mark alone and waits for ReadAgain.
    Case("read-fails", READFAIL, PASS),
    Case("skip-unread", READFAIL, TEMPORAL,
         {"Bug": '"SkipUnread"', "Requests": "{}", "NewSession": "{}",
          "INVARIANTS": None, "PROPERTIES": "L3"},
         counterexample="skip-unread",
         what="SkipUnread, the core before #88 (#83): MDK cannot read a message for a moment "
              "(NotNow), and the core moves the read mark past it without handling it. The "
              "message is never read again (L3; S10 too).",
         fixed=True),
    # A dropped send has something in its place (conversation.rs refused): the item is closed,
    # the requests settled, and the chat told of the gap.
    Case("give-up-closes-item", GIVEUP, PASS),
    Case("give-up-settles", "CoreLifecycle.giveup-notice.cfg", PASS),
    Case("refuse-closes-item", REFUSE, PASS),
    Case("refuse-settles", "CoreLifecycle.refuse-notice.cfg", PASS),
    # Two refusals, so a failed notice in place of a version is refused too, and what stands in
    # for it settles and tells of the gap; MDK never refuses a last resort (LastResortTaken).
    Case("refuse-twice", REFUSE, PASS, {"PROPERTIES": "L1 L2 L3 S3Told", **TWICE}),
    Case("last-resort-refused", REFUSE, invariant("S2"),
         {"LastResortTaken": "FALSE", **SAFETY, **TWICE},
         counterexample="last-resort-refused",
         what="The accepted limit: MDK refuses an item's closing version in a live group, then "
              "the core's close that stands in for it, though it is as small as the core makes "
              "anything. Nothing stands in for a last resort, so nothing loops, and the item "
              "stays open in the chat (S2; L2 too)."),
    Case("last-resort-given-up", REFUSE, invariant("S2"),
         {"MaxRejected": "1", "RejectedTries": "1", **SAFETY, **NO_PROMPT},
         counterexample="last-resort-given-up",
         what="The same limit, reached by a give-up: MDK refuses an item's closing version in a "
              "live group, and MDK takes the core's close that stands in for it and drops it "
              "before it goes out, which gives it up after its tries (one here; the code: ten). "
              "LastResortTaken speaks only of refusals. Nothing stands in for a last resort, so "
              "the item stays open in the chat (S2)."),
    Case("gone-group", "CoreLifecycle.gone.cfg", PASS),
    mutant("SaveAfterSend", "S1"),
    mutant("SettleUnpending", "S1"),
    mutant("RecoverKeepsOpen", "S2"),
    mutant("FreshTokenOnRestart", "S3"),
    mutant("NewTokenResend", "S3"),
    temporal_mutant("NoFailedNotice", "S3Told", REFUSE, **NO_PROMPT),
    temporal_mutant("NoRetell", "S3Told", REFUSE, **TWICE),
    mutant("NoReplacement", "S2", GIVEUP),
    temporal_mutant("NoReplacement", "L1", "CoreLifecycle.refuse-notice.cfg",
                    name="bug-NoReplacement-L1"),
    mutant("DeliverBeforeSave", "S4"),
    mutant("MarkNotLoaded", "S10"),
    mutant("CatchUpAnyOrder", "S10"),
    mutant("SkipUnread", "S10", READFAIL),
    # A second prompt in the chat, in the same run of the driver, is what it names a session for.
    mutant("ResumeAlways", "S12", Prompts='{"p1", "p2"}'),
    mutant("KeepEndedSession", "S12"),
    mutant("NewSessionUntaken", "S12"),
    probe("NeverSettled"),
    probe("NeverSettledByEvent"),
    probe("NeverResumed"),
    probe("NeverClosedByCore"),
    probe("NeverDedupedAfterCrash"),
    probe("NeverSentAfterDrop"),
    probe("NeverDeliveredInCatchUp"),
    probe("NeverPromptAfterNewSession"),
    probe("NeverGivenUp"),
    # Nothing is refused or given up in the fair configuration; MDK refuses every send here.
    probe("NeverDropped", "CoreLifecycle.gone.cfg"),
    probe("NeverTold", REFUSE, "NeverTold-refused", **NO_PROMPT),
    probe("NeverTold", GIVEUP, "NeverTold-given-up", **NO_PROMPT),
    probe("NeverClosedUndelivered", REFUSE, "NeverClosedUndelivered-refused", **NO_PROMPT),
    probe("NeverClosedUndelivered", GIVEUP, "NeverClosedUndelivered-given-up", **NO_PROMPT),
    probe("NeverResettled", "CoreLifecycle.refuse-notice.cfg", "NeverResettled-refused"),
    probe("NeverResettled", "CoreLifecycle.giveup-notice.cfg", "NeverResettled-given-up"),
    # NeverResettled depends on a posted notice that settles a request, not on the token's shape:
    # a retold failed notice for a dropped version that settled nothing must not trip it.
    Case("no-false-resettle", REFUSE, PASS,
         {"INVARIANTS": "NeverResettled", "Requests": "{}", "NewSession": "{}",
          **SAFETY, **TWICE}),
    probe("NeverReadFailed", READFAIL),
    probe("NeverDroppedEarly", "CoreLifecycle.livestore.cfg"),
]
# SocketProtocol: the socket between the core and one connector of each kind, across connections.
EXITS, FRESH, KEPT = (f"{SOCKET}.{kind}.cfg" for kind in ("exits", "fresh", "kept"))
CASES += [
    Case("socket-exits", EXITS, PASS),
    Case("socket-fresh", FRESH, PASS),
    Case("socket-kept", KEPT, PASS),
    Case("socket-kept-remembers", KEPT, invariant("S2"),
         {"Bug": '"NoReset"', "INVARIANTS": "S2", **SAFETY},
         counterexample="kept-connector-remembers",
         what="NoReset, the Hermes plugin before the fix: one connector across connections, which "
              "forgets nothing of the old core's. The connection goes while the turn runs, and the "
              "core closes the turn as cut short; Hermes runs on, the connector comes back and "
              "sends the turn's end, and the core changes the closed turn to done (S2). A held end "
              "let go after the connection does the same."),
    Case("socket-answer-on-effect", EXITS, invariant("S11"),
         {"Bug": '"AnswerOnEffect"', "INVARIANTS": "S11", **SAFETY},
         counterexample="answer-on-effect",
         what="AnswerOnEffect, Claude Code's interrupt and Hermes's /new and /model before the "
              "fix: the connector answers a control only once its effect shows. The harness is "
              "slow to show it, the core's patience runs out, and it gives up a connector that "
              "was there and working (S11): the turn is cut short and the request fails."),
    Case("socket-not-taken-in-time", KEPT, invariant("S11"),
         {"TakenInTime": "FALSE", "INVARIANTS": "S11", **SAFETY}),
    mutant("AnswerBeforeHandoff", "S11", KEPT, name="socket-bug-AnswerBeforeHandoff"),
    mutant("SettleUnpending", "S1", KEPT, name="socket-bug-SettleUnpending"),
    Case("socket-unsupervised", EXITS, TEMPORAL,
         {"Supervised": "FALSE", "INVARIANTS": None, "PROPERTIES": "L4"}),
    Case("socket-prompt-in-flight", KEPT, invariant("UndeliveredNotRun"),
         {"INVARIANTS": "UndeliveredNotRun", **SAFETY},
         counterexample="prompt-in-flight",
         what="The accepted limit of D-037: the connector hands the prompt to the harness and "
              "answers, and the connection goes before the core reads the answer. The core tells "
              "the chat it may not have been delivered and never sends it again; the gateway runs it."),
    probe("NeverCut", KEPT, "socket-NeverCut"),
    probe("NeverReconnected", KEPT, "socket-NeverReconnected"),
    probe("NeverSettledByEffect", KEPT, "socket-NeverSettledByEffect"),
    probe("NeverEventBeforeAnswer", KEPT, "socket-NeverEventBeforeAnswer"),
    probe("NeverHoldDropped", KEPT, "socket-NeverHoldDropped"),
    probe("NeverRunOnAfterDrop", KEPT, "socket-NeverRunOnAfterDrop"),
]

# DriverTransport (formal/tla/DriverTransport.md): one driver's side, for any harness.
CODEX, ACP, PI, CHATS = (f"{DT}.{shape}.cfg" for shape in ("codex", "acp", "pi", "chats"))
ONE_ASK = {"Asks": '{"a1"}'}


def driver(name, cfg, expected, changes=None, counterexample=None, what=None):
    return Case(f"driver-{name}", cfg, expected, changes, counterexample, what)


def driver_mutant(bug, prop, cfg, **more):
    if prop in ("L1", "L2"):
        changes = {"Bug": f'"{bug}"', "INVARIANTS": None, "PROPERTIES": prop, **more}
        return driver(f"bug-{bug}", cfg, TEMPORAL, changes)
    return driver(f"bug-{bug}", cfg, invariant(prop),
                  {"Bug": f'"{bug}"', "INVARIANTS": prop, **SAFETY, **more})


def driver_probe(name, cfg, label=None, **more):
    return driver(f"reach-{label or name}", cfg, invariant(name),
                  {"INVARIANTS": name, **SAFETY, **more})


CASES += [
    driver("codex", CODEX, PASS),
    driver("acp", ACP, PASS),
    driver("pi", PI, PASS),
    driver("chats", CHATS, PASS),
    driver("unfair", f"{DT}.unfair.cfg", TEMPORAL, {"PROPERTIES": "L1"},
           counterexample="driver-unfair-harness-never-reads",
           what="Without FairHarness, the harness never reads what the driver wrote: an interrupt "
                "the driver took is written, and the turn it names never ends, so nothing settles "
                "it (L1)."),
    # A request from a session no chat has is answered (ACP's -32002, #122), also one held while
    # a session was picked.
    driver("stray", f"{DT}.stray.cfg", PASS),
    driver("bug-HeldDropped", f"{DT}.stray.cfg", TEMPORAL,
           {"Bug": '"HeldDropped"', "INVARIANTS": None, "PROPERTIES": "L2"},
           counterexample="driver-stray-while-picking",
           what="HeldDropped, the ACP driver before #122: the agent asks in a session no chat has "
                "while a chat's session is being picked. The driver holds the request (`early`) "
                "in case the pick makes its session known; once no pick is left it drops it, "
                "unanswered, and the agent waits for ever (L2)."),
    # A request for a thread no chat has, and one the driver cannot show, are refused at once
    # by Codex's driver too (since 2026-11-23); the defects put the old way back.
    driver("codex-stray", CODEX, PASS, {"StrayAsks": "TRUE", **ONE_ASK}),
    driver("bug-StrayUnanswered", CODEX, TEMPORAL,
           {"Bug": '"StrayUnanswered"', "StrayAsks": "TRUE", **ONE_ASK, "INVARIANTS": None,
            "PROPERTIES": "L2"},
           counterexample="driver-codex-stray",
           what="StrayUnanswered, the Codex driver until 2026-11-23: a request for a thread no "
                "chat has is counted as unrouted and never answered (only a call of the driver's "
                "tool is refused), so Codex waits for ever (L2)."),
    driver("codex-unshown", CODEX, PASS, {"Unshowable": "TRUE", **ONE_ASK}),
    driver("bug-UnshownUnanswered-codex", CODEX, TEMPORAL,
           {"Bug": '"UnshownUnanswered"', "Unshowable": "TRUE", **ONE_ASK, "INVARIANTS": None,
            "PROPERTIES": "L2"},
           counterexample="driver-codex-unshown",
           what="UnshownUnanswered on Codex's shape, the Codex driver until 2026-11-23: a request "
                "the driver cannot show (a question with two questions of one id, or params it "
                "cannot read) is never answered, and nothing in the chat waits on it, so its turn "
                "waits until someone interrupts it (L2)."),
    driver("reask-after-restart", ACP, invariant("S13"),
           {"ReaskAfterRestart": "TRUE", "INVARIANTS": "S13", **SAFETY},
           counterexample="driver-reask-after-restart",
           what="ACP, if the agent asks again about a tool call after it died and the session "
                "was taken up again: the new driver has forgotten the names it gave, and names "
                "the approval `approval:{session}:{call}` again, an item id the chat has had (S13). "
                "It rests on what an agent does after a restart, which no recording shows."),
    driver_mutant("AnswerAfterTurnEnd", "S11", PI),
    driver_mutant("ResolvedIgnored", "S11", CODEX),
    driver_mutant("ResolvedHeldRefused", "S11", CODEX, StrayAsks="TRUE", **ONE_ASK),
    driver_mutant("SettleOnAnySession", "S1", ACP),
    # Two new-session controls in one chat, and sessions for both.
    driver_mutant("TwoNewSessions", "S1", PI, NewSessions='{"r3", "r4"}', MaxSessions="6"),
    driver_mutant("OneItemPerCall", "S13", ACP),
    # A repeat approval named as a first could be: it collides only with a call whose id is the
    # first call's and the repeat's request joined, asked about first.
    driver_mutant("RepeatLikeFirst", "S13", ACP, Asks='{"a1", "a2", "a3"}',
                  Calls='{"k1", "k1:a2"}', MaxDeaths="0"),
    driver_mutant("EscapedId", "S11", ACP),
    driver_mutant("UnshownUnanswered", "L2", ACP),
    driver_mutant("CallOnly", "S5", CHATS),
    driver_mutant("TakeUnwritten", "S11", CODEX),
    driver_mutant("LoseOnDrop", "L1", CODEX),
    driver_probe("NeverAnswered", CODEX),
    driver_probe("NeverAnswerRefused", CODEX),
    driver_probe("NeverInterruptSettled", CODEX),
    driver_probe("NeverNewSessionSettled", CODEX),
    driver_probe("NeverResolved", CODEX),
    driver_probe("NeverClosedAtTurnEnd", PI),
    driver_probe("NeverLateReply", CODEX),
    driver_probe("NeverRestarted", CODEX, "NeverRestarted-codex"),
    driver_probe("NeverRestarted", PI, "NeverRestarted-pi"),
    driver_probe("NeverTwoChats", CHATS),
    driver_probe("NeverEditWhileNewSession", ACP),
    driver_probe("NeverRepeatAsk", ACP),
    driver_probe("NeverUnshownAnswered", ACP),
    driver_probe("NeverCancelled", ACP),
    driver_probe("NeverFailed", PI),
    driver_probe("NeverStrayAnswered", f"{DT}.stray.cfg"),
]
# InstallUpgrade (formal/tla/InstallUpgrade.md): an install script's upgrade, stopped anywhere.
IPI, IHERMES, ILOCK, IAGENTS = (f"{IU}.{shape}.cfg" for shape in ("pi", "hermes", "lock", "agents"))


def install(name, cfg, expected, changes=None, counterexample=None, what=None):
    return Case(f"install-{name}", cfg, expected, changes, counterexample, what)


def install_mutant(bug, cfg, counterexample=None, what=None):
    return install(f"bug-{bug}", cfg, invariant("U1"),
                   {"Bug": f'"{bug}"', "INVARIANTS": "U1", **SAFETY}, counterexample, what)


def install_probe(name, cfg=IPI):
    return install(f"reach-{name}", cfg, invariant(name), {"INVARIANTS": name, **SAFETY})


CASES += [
    install("pi", IPI, PASS),
    install("hermes", IHERMES, PASS),
    install("lock", ILOCK, PASS),
    install("first", f"{IU}.first.cfg", PASS),
    install("all", f"{IU}.all.cfg", PASS),
    install("agents", IAGENTS, PASS),
    install("unfair", f"{IU}.unfair.cfg", TEMPORAL, {"INVARIANTS": None}),
    install_mutant("ImageOutsideRecord", IPI, "install-image-put-back-apart",
                   "ImageOutsideRecord, install/lib.sh before 2026-11-24: Pi's install moves the "
                   "image tag once the agent is started and ends the upgrade; a TERM then, as the "
                   "summary is printed, and the exit trap puts the tag back on the image it found, "
                   "under the new scripts (U1). Killed between the two instead, the next run that "
                   "fails, or another harness's install, puts the old scripts back under the new "
                   "image."),
    install_mutant("ChangeEndsApart", IHERMES, "install-plugin-change-ends-apart",
                   "ChangeEndsApart, install/lib.sh before 2026-11-24: Hermes's install ends the "
                   "upgrade, then the plugin change; a TERM between the two, and the exit trap puts "
                   "the old plugin back over the new core (U1). Killed there instead, the next run "
                   "that fails does the same, as its own upgrade record holds the new core."),
    install_mutant("ChangeOutsideRecord", IHERMES, "install-plugin-put-back-apart",
                   "ChangeOutsideRecord, install/lib.sh before the second fix of 2026-11-24: Hermes's "
                   "install is killed once it has put our new plugin in; Codex's install, which "
                   "cannot finish that upgrade, puts back the core and the support files, and leaves "
                   "the new plugin over the old core, as the upgrade's record does not list the "
                   "plugin change (U1)."),
    install_mutant("TakesOverAnother", IAGENTS, "install-another-agents-change-left",
                   "TakesOverAnother, install/lib.sh before 2026-11-25 (#180): agent a's Hermes install "
                   "is killed once it has put our new plugin into a's Hermes; agent b's install takes "
                   "the upgrade over, as it replaces the same parts, and ends it with its own plugin "
                   "change only. a's Hermes is left with the plugin of a run that did not end, and a's "
                   "record of the change under way, to put back older copies later (U1)."),
    install_mutant("NoLock", ILOCK),
    install_mutant("FreshRecord", IPI),
    install_mutant("KeepOverwrites", IPI),
    install_mutant("RecordAfterCore", IPI),
    install_probe("NeverTakenOver"),
    install_probe("NeverPutBackOther"),
    install_probe("NeverImagePutBack"),
    install_probe("NeverUpgraded"),
    install_probe("NeverRestored"),
    install_probe("NeverChangeFinished", IHERMES),
    install_probe("NeverPluginPutBack", IHERMES),
    install_probe("NeverPutBackAnotherAgent", IAGENTS),
    install_probe("NeverWaited", ILOCK),
]

# ActivityHoldBack (formal/tla/ActivityHoldBack.md): the full activity held back from a chat that
# is no longer the owner's, while MDK may hold what is held back.
HFAIR, HPOSTED = f"{AH}.fair.cfg", f"{AH}.posted.cfg"


def hold(name, cfg, expected, changes=None, counterexample=None, what=None):
    return Case(f"hold-{name}", cfg, expected, changes, counterexample, what)


def hold_probe(name):
    return hold(f"reach-{name}", HFAIR, invariant(name), {"INVARIANTS": name, **SAFETY})


CASES += [
    hold("fair", HFAIR, PASS),
    hold("posted", HPOSTED, PASS),
    hold("unfair", HFAIR, TEMPORAL, {"FairMdk": "FALSE", "INVARIANTS": None}),
    hold("bug-HoldAttempted-H1", HPOSTED, invariant("H1"),
         {"Bug": '"HoldAttempted"', "INVARIANTS": "H1", **SAFETY},
         counterexample="hold-settled-twice",
         what="HoldAttempted, conversation.rs hold_back before 2026-11-24: the tool's closing "
              "version, which settles r1, is posted by MDK and its answer lost; someone joins the "
              "owner's chat before the core tries it again; the core holds it back and settles r1 "
              "by the turn's next version, so the chat sees r1 settled twice (H1)."),
    hold("bug-HoldAttempted-H2", HFAIR, invariant("H2"),
         {"Bug": '"HoldAttempted"', "INVARIANTS": "H2", **SAFETY},
         counterexample="hold-first-event-twice",
         what="HoldAttempted again: MDK posts the tool's first version and its answer is lost; "
              "someone joins the owner's chat, and the core holds the version back, not knowing "
              "it went; they leave, and the tool's next version goes as a first event too: the "
              "chat has the tool twice (H2). A version MDK keeps and posts later does the same."),
    hold("bug-RetryChanged-H1", HPOSTED, invariant("H1"),
         {"Bug": '"RetryChanged"', "INVARIANTS": "H1", **SAFETY},
         counterexample="hold-retry-changed",
         what="RetryChanged, conversation.rs as_sent before the second fix of 2026-11-24: the "
              "tool's closing version, which settles r1, goes to MDK with its native message, "
              "and MDK's answer is lost; someone joins the owner's chat, and the core tries it "
              "again under its token without the native message; MDK refuses the token as bound "
              "to another submission, and the core gives the send up with a notice that settles "
              "r1, which MDK's post of the tool settled already (H1)."),
    hold("kept-posted-later", HFAIR, invariant("H4"), {"INVARIANTS": "H4", **SAFETY},
         counterexample="hold-kept-posted-later",
         what="The limit, the code as it is, accepted for the pilot (D-148): MDK keeps a send "
              "of the tool to post later, which the core handed it while the chat was the owner's; "
              "someone joins, and MDK posts it to them (H4). The core cannot take back what MDK "
              "keeps."),
    hold("bug-HandAgain-H4", HPOSTED, invariant("H4"),
         {"Bug": '"HandAgain"', "INVARIANTS": "H4", **SAFETY},
         counterexample="hold-handed-again",
         what="HandAgain, run.rs flush before #194 (2026-11-25): the tool goes to MDK in the "
              "owner's chat and MDK's answer is lost; someone joins; the core asks MDK whether it "
              "keeps the token, and before it hands the tool again, MDK lets go of it, as it does "
              "once the group's messages disappear; handed again, MDK takes it as new and posts "
              "it to the chat as it is now, with someone in it who joined after it went (H4)."),
    hold("bug-ForgotHeld-H5", HPOSTED, invariant("H5"),
         {"Bug": '"ForgotHeld"', "INVARIANTS": "H5", **SAFETY},
         counterexample="hold-forgot-held",
         what="ForgotHeld, run.rs flush before #182 (2026-11-25): the tool goes to MDK in the "
              "owner's chat and MDK's answer is lost; MDK lets go of its token, the post "
              "disappearing with it; someone joins; asked, MDK has no such token, and the core "
              "holds the tool back as a send MDK never took, where D-109 tells the chat it may "
              "not have been delivered (H5)."),
    hold("bug-SettleOwned-H1", HPOSTED, invariant("H1"),
         {"Bug": '"SettleOwned"', "INVARIANTS": "H1", **SAFETY},
         counterexample="hold-settled-owned",
         what="SettleOwned, run.rs flush before the review of 2026-11-25: the tool's closing "
              "version, which settles r1, goes to MDK in the owner's chat, MDK posts it and the "
              "answer is lost, and MDK's status names no event for it; someone joins; asked, MDK "
              "says its engine has it, and, as MDK may let go of the token within the minute, the "
              "core tells the chat it may not have been delivered, with a notice that settles r1, "
              "which MDK's post of the tool settled already (H1)."),
    hold("bug-NoMove", HFAIR, TEMPORAL, {"Bug": '"NoMove"', "INVARIANTS": None}),
    hold("bug-HoldNothing", HPOSTED, invariant("H4"),
         {"Bug": '"HoldNothing"', "INVARIANTS": "H4", **SAFETY}),
    hold_probe("NeverHeldBack"),
    hold_probe("NeverSettledByTurn"),
    hold_probe("NeverSettledByTool"),
    hold_probe("NeverOwnersAgain"),
    hold_probe("NeverHeldAtSend"),
    hold_probe("NeverKeptPosted"),
    hold_probe("NeverAskedOtherwise"),
    hold_probe("NeverToldLost"),
]

# The larger bounds (formal/tla/README.md, "Larger bounds"): CoreLifecycle's fair configuration
# with more in it, the other constants as there. Safety, for the nightly workflow, and liveness,
# which takes hours there, apart.
TWO_ITEMS = {"Items": '{"t1", "s1"}', "MaxDowns": "2"}
TWO_CHATS = {"Requests": '{"r1", "r2"}', "Items": '{"t1"}'}
LIVENESS = {"INVARIANTS": None}
LARGER = [
    Case("larger-two-items", FAIR, PASS, {**TWO_ITEMS, **SAFETY}),
    Case("larger-two-chats", FAIR, PASS, {**TWO_CHATS, **SAFETY}),
]
LARGER_LIVENESS = [
    Case("larger-two-items-liveness", FAIR, PASS, {**TWO_ITEMS, **LIVENESS}),
    Case("larger-two-chats-liveness", FAIR, PASS, {**TWO_CHATS, **LIVENESS}),
]
BOUNDS = {"small": CASES, "larger": LARGER, "larger-liveness": LARGER_LIVENESS}
NAMES = [case.name for cases in BOUNDS.values() for case in cases]
assert len(set(NAMES)) == len(NAMES), "case names must differ"


def configure(text, changes):
    out, done = [], set()
    for line in text.splitlines():
        key = line.strip().split(" ")[0] if line.strip() else ""
        if key in changes:
            done.add(key)
            value = changes[key]
            if value is None:
                continue
            if key in ("INVARIANTS", "PROPERTIES"):
                out.append(f"{key} {value}")
            else:
                indent = line[: len(line) - len(line.lstrip())]
                out.append(f"{indent}{key} = {value}")
        else:
            out.append(line)
    for key in ("INVARIANTS", "PROPERTIES"):
        if key in changes and key not in done and changes[key] is not None:
            out.append(f"{key} {changes[key]}")
            done.add(key)
    missing = set(changes) - done - {"INVARIANTS", "PROPERTIES"}
    if missing:
        raise SystemExit(f"the configuration has no line for {sorted(missing)}")
    return "\n".join(out) + "\n"


def run_tlc(command, log, env, limit):
    """Runs TLC with its output in the file `log`, for `limit` seconds at most, if there is a limit.

    Gives whether it ended by itself. TLC 1.7.4 can hang for good: the thread that writes its queue
    to disk can end by itself, and the next write then waits for it (tlaplus issue 1403, fixed in
    1.8.0)."""
    with log.open("w") as out:
        tlc = subprocess.Popen(command, stdout=out, stderr=subprocess.STDOUT, env=env)
        try:
            tlc.wait(limit)
            return True
        except subprocess.TimeoutExpired:
            pass
        # Java answers the first signal by writing what each of its threads does, and goes on.
        for stop in (signal.SIGQUIT, signal.SIGTERM, signal.SIGKILL):
            tlc.send_signal(stop)
            try:
                tlc.wait(10)
                break
            except subprocess.TimeoutExpired:
                pass
        return False


def result(log):
    if "Model checking completed. No error has been found." in log:
        return PASS
    if "Temporal properties were violated." in log:
        return TEMPORAL
    found = re.search(r"Invariant (\w+) is violated", log)
    if found:
        return invariant(found.group(1))
    return "error"


def counts(log):
    found = re.findall(r"([\d,]+) states generated, ([\d,]+) distinct states found", log)
    if not found:
        return "-", "-"
    generated, distinct = found[-1]
    return generated.replace(",", ""), distinct.replace(",", "")


def breaks(case, cfg_text):
    """The property a counterexample breaks: the invariant TLC named, or the one temporal
    property its configuration checks."""
    if case.expected.startswith("invariant "):
        return case.expected.removeprefix("invariant ")
    (props,) = [l.split()[1:] for l in cfg_text.splitlines() if l.startswith("PROPERTIES")]
    (prop,) = props
    return prop


# SocketProtocol's chat: one prompt, and one interrupt of its turn.
SOCKET_MESSAGES = [{"id": "p1", "chat": "c1", "kind": "prompt"},
                   {"id": "r1", "chat": "c1", "kind": "control", "interrupts": "t1"}]


def socket_schedule(log, constants):
    """SocketProtocol names each step in a variable of its own; its chat is always the same."""
    return {"messages": SOCKET_MESSAGES, **named_steps_of(log)}


def steps_schedule(log, constants):
    """A model whose every state names its step, with no messages of a chat: InstallUpgrade and
    ActivityHoldBack."""
    return named_steps_of(log)


# How each model's trace becomes a schedule.
SCHEDULES = {CORE: schedule_of, SOCKET: socket_schedule, DT: schedule_driver.schedule_of,
             IU: steps_schedule, AH: steps_schedule}


def schedule_text(case, cfg_text, log):
    """The committed form of a counterexample: one JSON object, one step to a line."""
    made = SCHEDULES[case.model](log, constants_of(cfg_text))
    head = {
        "case": case.counterexample,
        "model": case.model,
        "config": case.cfg,
        "breaks": breaks(case, cfg_text),
        "what": case.what,
        "generated_by": "python3 tools/tla/check.py --counterexamples",
        "constants": constants_of(cfg_text),
    }
    if "messages" in made:
        head["messages"] = made["messages"]
    lines = ["{"]
    for key, value in head.items():
        lines.append(f"  {json.dumps(key)}: {json.dumps(value)},")
    lines.append('  "steps": [')
    steps = [f"    {json.dumps(s)}" for s in made["steps"]]
    lines.append(",\n".join(steps))
    lines.append("  ],")
    lines.append(f'  "end": {json.dumps(made["end"])}')
    lines.append("}")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, default=ROOT / "target" / "tla")
    parser.add_argument("--bounds", choices=sorted(BOUNDS), default="small",
                        help="the small bounds, every case (the default), or the larger ones: "
                             "safety, or liveness")
    parser.add_argument("--model", nargs="+", choices=MODELS, help="run only these models' cases")
    parser.add_argument("--limit", type=float, metavar="MINUTES",
                        help="stop a case that takes longer than this, and run it once more")
    parser.add_argument("--only", nargs="+", choices=NAMES, metavar="NAME",
                        help=f"run only these cases, from: {', '.join(NAMES)}")
    parser.add_argument("--except", dest="skip", nargs="+", choices=NAMES, metavar="NAME",
                        default=[], help="run every case but these")
    parser.add_argument("--counterexamples", action="store_true",
                        help="write the committed counterexample schedules again")
    args = parser.parse_args()

    chosen = [case for case in BOUNDS[args.bounds]
              if (not args.only or case.name in args.only) and case.name not in args.skip
              and (not args.model or case.model in args.model)]
    if not chosen:
        raise SystemExit(f"no case of --bounds {args.bounds} is chosen")
    failed = []
    print(f"{'case':32} {'expected':18} {'result':18} {'distinct':>10} {'generated':>11} {'secs':>6}")
    for case in chosen:
        folder = args.out / case.name
        if folder.exists():
            shutil.rmtree(folder)
        folder.mkdir(parents=True)
        (folder / f"{case.model}.tla").write_text((MODEL_DIR / f"{case.model}.tla").read_text())
        cfg_text = configure((MODEL_DIR / case.cfg).read_text(), case.changes)
        (folder / f"{case.model}.cfg").write_text(cfg_text)
        began = time.monotonic()
        # A case that must fail runs on one worker, so its trace and its counts are the same on
        # every run; one that must pass may use more ($TLC_WORKERS).
        env = dict(os.environ)
        if case.expected != PASS:
            env["TLC_WORKERS"] = "1"
        # TLC checks liveness on a timer while it searches, so where it finds a temporal
        # counterexample moves from run to run, and so does the order its search takes, which
        # TLC's fingerprint function and seed, picked at random, decide. DriverTransport's
        # committed ones and CoreLifecycle's `skip-unread` (which has two 5-step traces) are
        # checked once, at the end, with both fixed, so their traces repeat; the others repeat
        # as they are.
        options = []
        if (case.model == DT or case.fixed) and case.expected == TEMPORAL and case.counterexample:
            options = ["-lncheck", "final", "-fp", "1", "-seed", "1"]
        command = [str(RUN), str(folder), f"{case.model}.tla", f"{case.model}.cfg", *options]
        limit = args.limit and args.limit * 60
        tlc_log = folder / "tlc.log"
        ended = run_tlc(command, tlc_log, env, limit)
        if not ended:
            print(f"{case.name:32} did not end in time, so it runs once more", flush=True)
            tlc_log.rename(folder / "stopped.log")
            ended = run_tlc(command, tlc_log, env, limit)
        secs = time.monotonic() - began
        log = tlc_log.read_text()
        got = result(log) if ended else "did not end"
        generated, distinct = counts(log)
        ok = got == case.expected
        note = ""
        if ok and case.counterexample:
            path = COUNTEREXAMPLES / f"{case.counterexample}.json"
            text = schedule_text(case, cfg_text, log)
            if args.counterexamples:
                path.write_text(text)
                note = f"   wrote {path.relative_to(ROOT)}"
            elif not path.exists() or path.read_text() != text:
                (folder / path.name).write_text(text)
                ok = False
                note = (f"   <-- its schedule is not the committed {path.relative_to(ROOT)} "
                        f"(the new one is in {folder})")
        elif not ok:
            note = "   <-- not as expected"
        print(f"{case.name:32} {case.expected:18} {got:18} {distinct:>10} {generated:>11} "
              f"{secs:6.0f}{note}", flush=True)
        if not ok:
            failed.append(case.name)
    if failed:
        print(f"not as expected: {', '.join(failed)} (logs in {args.out})", file=sys.stderr)
        sys.exit(1)
    print("every case ended as expected")


if __name__ == "__main__":
    main()
