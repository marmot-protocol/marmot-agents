//! Runs the nightly campaign found failing, cut down to the steps that matter and kept here so
//! every test run covers them. Each names the run it came from and the issue.

use marmot_agent_sim::{
    Action, BugSet, Family, Faults, Outcome, Posted, Report, RunName, Schedule, What, run,
};

fn property(report: &Report) -> Option<(String, String)> {
    (report.failure.as_ref()).map(|f| (f.failure.property.clone(), f.failure.detail.clone()))
}

fn schedule(messages: Vec<Posted>, steps: Vec<Action>) -> Schedule {
    Schedule {
        name: RunName::new(Family::Driver, 0, 0),
        chats: 1,
        bugs: BugSet::default(),
        faults: Faults::default(),
        messages,
        steps,
    }
}

const PROMPT: Posted = Posted {
    chat: 0,
    what: What::Prompt { approval: false },
};

const SET: Posted = Posted {
    chat: 0,
    what: What::Set,
};

// `driver/v2/45539714087/3755` (#198). The harness showed a setting's effect in time, while the
// core waited on the driver to take a slow request; by the time the driver answered, the net's
// deadline had passed, and the core's loop took its tick before the driver's event, which was
// already waiting: it settled the setting as having no effect, and then sent the effect (S1).
#[test]
fn an_effect_shown_while_the_core_waits_on_the_driver_is_not_settled_by_the_net() {
    // m1 is shown by the session's item (`take_control`, its message number modulo 3).
    let messages = vec![PROMPT, SET, PROMPT];
    // The core's clock ticks every 10 s, and each tick is a turn of its loop, which changes which
    // of the things it waits for it looks at first. So each wait, 10 s apart, comes out of the slow
    // request at another place in that turn, the tick before the driver's event or after it.
    for wait in (55_000..=115_000).step_by(10_000) {
        let steps = vec![
            Action::Invite { chat: 0 },
            Action::Store { msg: 0 },
            Action::Hear { msg: 0 },
            // The session starts, so the setting has a session to change.
            Action::Emit {
                pick: 0,
                force: false,
            },
            Action::Store { msg: 1 },
            Action::Ask { msg: 1 },
            Action::Tick { ms: wait },
            // The next request holds the core for 70 s, past the net's deadline.
            Action::Slow { ms: 70_000 },
            Action::Store { msg: 2 },
            Action::Hear { msg: 2 },
            // Meanwhile, before the net could fire, the harness shows the setting's effect: the
            // second of the two things it has to emit, the turn and the effect.
            Action::Emit {
                pick: 1,
                force: false,
            },
        ];
        let emit = steps.len() - 1;
        let report = run(&schedule(messages.clone(), steps));
        let shown = (report.trace.iter()).any(|t| {
            t.step == Some(emit) && t.what.starts_with("Emit(sess-") && t.what.contains("settles")
        });
        assert!(
            shown,
            "wait {wait}: the effect is not shown in time\n{:#?}",
            report.trace
        );
        assert_eq!(property(&report), None, "wait {wait}\n{:#?}", report.trace);
    }
}

// Review of #198: the net waited for the driver to have nothing ready, and a driver that keeps
// output ready, a busy chat, held it off for as long as it did (D-087, L1). Here a setting the
// harness takes but never shows waits past its deadline while every prompt holds the core for
// 15 s, and the harness shows the other turns meanwhile, so the driver has output ready each time
// the core looks. Before, the net settled it only once the schedule was over and the harness
// went quiet.
#[test]
fn a_busy_driver_does_not_hold_off_the_net() {
    let mut messages = vec![PROMPT, SET];
    let mut steps = vec![
        Action::Invite { chat: 0 },
        Action::Store { msg: 0 },
        Action::Hear { msg: 0 },
        Action::Emit {
            pick: 0,
            force: false,
        },
        Action::Ignore,
        Action::Store { msg: 1 },
        Action::Ask { msg: 1 },
    ];
    for _ in 0..12 {
        let msg = messages.len();
        messages.push(PROMPT);
        steps.extend([
            Action::Slow { ms: 15_000 },
            Action::Store { msg },
            Action::Hear { msg },
        ]);
        steps.extend(
            [Action::Emit {
                pick: 0,
                force: false,
            }; 3],
        );
        steps.push(Action::Tick { ms: 15_000 });
    }
    let report = run(&schedule(messages, steps));
    // The core's own item in this chat is the net's notice: nothing else here makes one.
    let net = (report.trace.iter()).find(|t| t.what.starts_with("Send(c0 core-"));
    let settled = net.is_some_and(|t| t.step.is_some() && t.ms < 140_000);
    assert!(
        settled,
        "the net waited for the driver to go quiet\n{:#?}",
        report.trace
    );
    assert_eq!(property(&report), None, "{:#?}", report.trace);
}

// Review of #198: the net read first what the driver had ready when it looked, at most 256
// outputs, and settled once it had read them. Here the harness shows a setting's effect in time,
// as in the regression above, but behind the events of 90 other turns, more than 256 outputs, all
// handed over while the core waited on the driver. The net settles only once the core has read
// every output that reached it by the setting's deadline, so the effect settles it. Before, the
// net settled it as having no effect after the first 256, and then the effect came (S1).
#[test]
fn an_effect_shown_in_time_behind_many_outputs_is_not_settled_by_the_net() {
    let turns = 90;
    let mut messages = vec![PROMPT, SET];
    messages.extend(std::iter::repeat_n(PROMPT, turns + 1));
    let slow = messages.len() - 1;
    // As above, each wait comes out of the slow request at another place in the loop's turn.
    for wait in (55_000..=115_000).step_by(20_000) {
        let mut steps = vec![
            Action::Invite { chat: 0 },
            Action::Store { msg: 0 },
            Action::Hear { msg: 0 },
            Action::Emit {
                pick: 0,
                force: false,
            },
            Action::Store { msg: 1 },
            Action::Ask { msg: 1 },
        ];
        // The other turns, each taken at once and shown only later.
        for msg in 2..slow {
            steps.extend([Action::Store { msg }, Action::Hear { msg }]);
        }
        steps.extend([
            Action::Tick { ms: wait },
            Action::Slow { ms: 70_000 },
            Action::Store { msg: slow },
            Action::Hear { msg: slow },
        ]);
        // Meanwhile the harness shows every turn it has, at least three events each, and then the
        // setting's effect, the one thing left to emit.
        let first = steps.len();
        steps.extend(std::iter::repeat_n(
            Action::Emit {
                pick: 0,
                force: false,
            },
            4 * turns,
        ));
        let report = run(&schedule(messages.clone(), steps));
        let effect = (report.trace.iter()).find(|t| {
            t.step.is_some_and(|s| s >= first)
                && t.what.starts_with("Emit(sess-")
                && t.what.contains("settles")
        });
        let behind = (report.trace.iter())
            .filter(|t| t.step.is_some_and(|s| s >= first) && t.what.starts_with("Emit("))
            .take_while(|t| !(t.what.starts_with("Emit(sess-") && t.what.contains("settles")))
            .count();
        assert!(
            effect.is_some_and(|t| t.ms < 120_000) && behind > 256,
            "wait {wait}: the effect is not shown in time behind {behind} outputs\n{:#?}",
            report.trace
        );
        assert_eq!(property(&report), None, "wait {wait}\n{:#?}", report.trace);
    }
}

// `sends/v3/0/104` (#534). The chat shows an approval, but MDK's answer to its send was lost, so the
// core does not know the approval's event. A person who answered it at once was told that the agent
// does not know that item (S16). Now the core first asks MDK, once, what became of that send.
#[test]
fn an_approval_is_answered_although_mdks_answer_to_its_send_was_lost() {
    let messages = [What::Prompt { approval: true }, What::Answer];
    let emit = Action::Emit {
        pick: 0,
        force: false,
    };
    let steps = vec![
        Action::Invite { chat: 0 },
        Action::Store { msg: 0 },
        Action::Hear { msg: 0 },
        // The session, which waits for a second after the core's own item (S17), the turn, and the
        // approval.
        emit,
        emit,
        Action::Tick { ms: 1_000 },
        Action::Send {
            outcome: Outcome::AmbiguousLanded,
        },
        emit,
        Action::Store { msg: 1 },
        Action::Ask { msg: 1 },
    ];
    let ask = steps.len() - 1;
    let messages = messages.map(|what| Posted { chat: 0, what });
    let report = run(&schedule(messages.to_vec(), steps));
    assert_eq!(property(&report), None, "{:#?}", report.trace);
    let done: Vec<&str> = (report.trace.iter())
        .filter(|t| t.step == Some(ask))
        .map(|t| t.what.as_str())
        .filter(|what| what.starts_with("Outcome(") || what.starts_with("Deliver("))
        .collect();
    assert_eq!(done, ["Outcome(c0): Went", "Deliver(answer m1), Take"]);
}

// `mixed/v6/52216555667/4336` (#644). The driver ended while MDK had a notice queued. A core that
// ends asks MDK every half second what became of such a send. The last stop came between two of
// these, right after the notice had gone out, and the runner gave the core only 10 ms to end. It has
// the time that every stop has (D-220).
#[test]
fn a_core_that_waits_for_mdk_at_the_last_stop_has_its_time() {
    let messages = vec![Posted {
        chat: 0,
        what: What::Answer,
    }];
    let mut waited = false;
    // The runner looks every 5 s whether all is done, so its last stop comes at about 20 s. By then
    // the core has asked for the notice after it went out, or it is still to ask.
    for ms in (19_400..=20_000).step_by(200) {
        let steps = vec![
            Action::Invite { chat: 0 },
            Action::Send {
                outcome: Outcome::Pending { ms },
            },
            // Nothing waits for this answer, and the core's notice says so.
            Action::Store { msg: 0 },
            Action::Ask { msg: 0 },
            Action::DriverStops,
        ];
        let report = run(&schedule(messages.clone(), steps));
        assert_eq!(property(&report), None, "{ms} ms\n{:#?}", report.trace);
        let mut stopped = report.trace.iter().skip_while(|t| t.what != "Stop");
        waited |= stopped.any(|t| t.what.starts_with("Send("));
    }
    assert!(waited, "every core had asked before its last stop");
}

// `mixed/v9/52670425640/3977` (#680). The owner's second Stop restarts the harness, and the notice
// that says so answers the Stop (D-247). MDK refused that notice and then the one in its place, which
// is the last, so nothing is left to answer it. The simulator counted only refused notices that give
// a reason, and this one gives none, so it found the Stop never settled (L1).
#[test]
fn a_second_stop_is_let_off_once_both_its_notices_are_refused() {
    let stop = What::Interrupt { item: false };
    let messages = [What::Prompt { approval: false }, stop, stop];
    let emit = Action::Emit {
        pick: 0,
        force: false,
    };
    let refused = Action::Send {
        outcome: Outcome::Refused,
    };
    let steps = vec![
        Action::Invite { chat: 0 },
        Action::Store { msg: 0 },
        Action::Hear { msg: 0 },
        // The session, and the turn, which goes on after the first Stop. The chat is told so.
        emit,
        emit,
        Action::Ignore,
        Action::Store { msg: 1 },
        Action::Ask { msg: 1 },
        Action::Tick { ms: 26_000 },
        refused,
        refused,
        Action::Store { msg: 2 },
        Action::Ask { msg: 2 },
    ];
    let messages = messages.map(|what| Posted { chat: 0, what });
    let report = run(&schedule(messages.to_vec(), steps));
    let given_up = report.trace.iter().skip_while(|t| t.what != "GivesUp");
    let notices = given_up.filter(|t| t.what.starts_with("Send(c0 core-"));
    let refused = notices.take_while(|t| t.what.ends_with("Refused")).count();
    assert_eq!(refused, 2, "{:#?}", report.trace);
    assert_eq!(property(&report), None, "{:#?}", report.trace);
}
