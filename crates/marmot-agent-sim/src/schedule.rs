//! What a run does: its name, the messages people post, and the steps, each named as the
//! shared vocabulary names it (`docs/design/verification.md`), so a model's trace can later drive
//! a run. A schedule is plain data: it is written to a file before it runs, kept in a failure
//! capsule, and cut down by the shrinker. Any list of steps that names only the chats and
//! messages the schedule has is a valid schedule: a step that makes no sense where it falls, such
//! as a restart while the core runs, does nothing. One that names what the schedule lacks fails
//! the run ([`Schedule::check`]).

use crate::rng::{Rng, hash, mix};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A family of generated runs: which faults its schedules hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// No faults: people post, the driver works, time passes.
    Calm,
    /// Crashes between any two effects, failed saves, clean stops, also while a message waits for a
    /// harness that is not ready for its chat.
    Crash,
    /// Sends MDK is busy for, whose outcome is not known, that it refuses, that it takes and
    /// drops before they go out, or that it still has queued while the chat shows them.
    Sends,
    /// A live stream that lags, live messages that come late, and reads of what arrived that fail
    /// for a moment.
    Live,
    /// A driver that refuses, is slow, is not ready for a chat, hangs, never settles, or stops.
    Driver,
    /// All of the above, less often each.
    Mixed,
    /// Beyond MDK's contract: a live message heard before it is stored. MDK announces a message
    /// only after storing it (its `MessageReceived`, since MDK #3606), so this family is not part
    /// of the gate: it shows what the core would do. That MDK may announce messages out of
    /// storage order, or again, is within its contract, and the gate's `live` family does both.
    Disorder,
    /// A send whose outcome is not known goes out long after, while the core tries it again.
    /// Beyond what the core once assumed, when it looked for such a send in what MDK stored and
    /// found a duplicate here; now that MDK keeps each send's token, it finds none, and the
    /// family is part of the gate.
    Late,
    /// An agent moved over: it is in its chats, with what people wrote there, before its core first
    /// starts, and its first starts can come to nothing while more is written (#543).
    Moved,
}

impl Family {
    /// Every family.
    pub const ALL: [Family; 9] = [
        Family::Calm,
        Family::Crash,
        Family::Sends,
        Family::Live,
        Family::Driver,
        Family::Mixed,
        Family::Disorder,
        Family::Late,
        Family::Moved,
    ];

    /// The families every pull request runs, which must pass.
    pub const GATE: [Family; 8] = [
        Family::Calm,
        Family::Crash,
        Family::Sends,
        Family::Live,
        Family::Driver,
        Family::Mixed,
        Family::Late,
        Family::Moved,
    ];

    /// The family's name, as a run's name gives it.
    pub fn name(self) -> &'static str {
        match self {
            Family::Calm => "calm",
            Family::Crash => "crash",
            Family::Sends => "sends",
            Family::Live => "live",
            Family::Driver => "driver",
            Family::Mixed => "mixed",
            Family::Disorder => "disorder",
            Family::Late => "late",
            Family::Moved => "moved",
        }
    }

    /// The family named `name`.
    pub fn named(name: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.name() == name)
    }

    /// The generator's version for the family. A change to what a seed generates raises it, so
    /// an old name never stands for a new schedule. Version 2 of `live`, `driver` and `mixed`:
    /// a message heard live takes the ones stored before it off the list still to be heard, and
    /// a `Hang` goes ahead of the moves still queued. Version 3 of `live` and `mixed`: reads that
    /// fail for a moment (`ReadFails`). Version 2 of `sends` and 4 of `mixed`: sends MDK drops
    /// (`Rejected`) in place of lookups that fail, which the core no longer makes. Version 4 of
    /// `live` and 5 of `mixed`, MDK's contract since #3606: a message heard live no longer has
    /// those stored before it heard with it, the ones still to be heard are heard in any order,
    /// MDK announces a stored message again (`Reannounce`), and no read of a live message's place
    /// fails, since the core makes none. Version 6 of `mixed`, 5 of `live`, 3 of `driver` and
    /// `sends` and 2 of the others: a Stop can name an item ([`What::Interrupt`]), a send meets the
    /// outcome armed last, and in `sends`, `mixed` and `late` MDK can say that it still has a send
    /// queued which the chat shows ([`Outcome::Pending`]), and a person answers such an item at
    /// once. Version 7 of `mixed`, 4 of `driver` and 3 of `crash`: the harness can take a while to
    /// get ready for a chat ([`Action::Unready`]). Version 8 of `mixed`, 6 of `live`, 4 of `crash`
    /// and `sends` and 3 of `disorder`, `late` and `moved`: the core saves less often (D-246), so a
    /// crash before its nth effect comes at another place. Version 9 of `mixed` and 5 of `driver`: a
    /// person stops a turn twice whose harness ignores the first Stop ([`stopped_twice`]).
    pub fn version(self) -> u32 {
        match self {
            Family::Mixed => 9,
            Family::Live => 6,
            Family::Driver => 5,
            Family::Crash | Family::Sends => 4,
            Family::Disorder | Family::Late | Family::Moved => 3,
            Family::Calm => 2,
        }
    }

    /// Whether the simulated MDK keeps its contract: a message is heard only once it is stored.
    pub fn within_contract(self) -> bool {
        self != Family::Disorder
    }

    /// Whether the agent was moved over: it is in its chats from the start, and the schedule's
    /// steps start its core.
    pub fn moved(self) -> bool {
        self == Family::Moved
    }

    /// How often each kind of step is generated.
    fn mix(self) -> Mix {
        let none = Mix::default();
        match self {
            Family::Calm => none,
            Family::Crash => Mix {
                crash: 6,
                save: 2,
                stop: 1,
                crash_after_send: 2,
                unready: 3,
                ..none
            },
            Family::Sends => Mix {
                busy: 5,
                ambiguous: 6,
                refused: 1,
                rejected: 3,
                pending: 5,
                crash: 2,
                crash_after_send: 2,
                ..none
            },
            Family::Live => Mix {
                lag: 4,
                late_hear: 6,
                reannounce: 3,
                crash: 1,
                read: 4,
                ..none
            },
            Family::Driver => Mix {
                refuse: 3,
                slow: 3,
                unready: 4,
                hang: 1,
                ignore: 3,
                driver_stops: 1,
                ..none
            },
            Family::Mixed => Mix {
                crash: 2,
                save: 1,
                stop: 1,
                crash_after_send: 1,
                busy: 2,
                ambiguous: 2,
                refused: 1,
                rejected: 1,
                pending: 2,
                lag: 1,
                late_hear: 2,
                reannounce: 1,
                read: 1,
                refuse: 1,
                slow: 1,
                unready: 2,
                hang: 1,
                ignore: 1,
                driver_stops: 1,
                ..none
            },
            Family::Disorder => Mix {
                disorder: 6,
                late_hear: 3,
                crash: 1,
                ..none
            },
            Family::Late => Mix {
                late: 5,
                ambiguous: 2,
                pending: 2,
                crash_after_send: 2,
                crash: 1,
                ..none
            },
            Family::Moved => Mix {
                start_fails: 3,
                crash: 3,
                save: 1,
                stop: 2,
                read: 3,
                late_hear: 3,
                reannounce: 3,
                ..none
            },
        }
    }
}

impl fmt::Display for Family {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A run's name: everything that made its schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunName {
    /// The family.
    pub family: Family,
    /// The family generator's version.
    pub version: u32,
    /// The campaign's seed.
    pub seed: u64,
    /// The run's place in the campaign.
    pub index: u32,
}

impl RunName {
    /// The run `index` of `family`'s campaign `seed`, at the family's current version.
    pub fn new(family: Family, seed: u64, index: u32) -> Self {
        Self {
            family,
            version: family.version(),
            seed,
            index,
        }
    }

    /// The seed the run's schedule is made from.
    fn mixed(&self) -> u64 {
        let family = hash(self.family.name());
        mix(&[
            family,
            u64::from(self.version),
            self.seed,
            u64::from(self.index),
        ])
    }

    /// The name as a file name: `crash-v1-7-12`.
    pub fn file_stem(&self) -> String {
        format!(
            "{}-v{}-{}-{}",
            self.family, self.version, self.seed, self.index
        )
    }
}

impl fmt::Display for RunName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/v{}/{}/{}",
            self.family, self.version, self.seed, self.index
        )
    }
}

/// What a person posts to a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum What {
    /// A prompt; with `approval`, the driver asks for an approval in the turn it starts.
    Prompt {
        /// Whether the turn asks for an approval.
        approval: bool,
    },
    /// An answer to the chat's latest approval, as the person's app has it when posting.
    Answer,
    /// Stop the running turn.
    Interrupt {
        /// Whether it names the latest item the chat shows as running, as the person's app has it
        /// when posting. One that names none is for whatever runs.
        #[serde(default)]
        item: bool,
    },
    /// End the chat's session and start another.
    NewSession,
    /// Change a setting of the chat's session.
    Set,
}

/// A message a person posts: to which chat, and what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posted {
    /// The chat, from 0.
    pub chat: u8,
    /// What it is.
    pub what: What,
}

impl Posted {
    /// Whether it is an answer or a control (kind 1202), not a chat message.
    pub fn is_request(&self) -> bool {
        !matches!(self.what, What::Prompt { .. })
    }
}

/// What a send meets in the simulated MDK.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// MDK is busy and does not take it.
    Busy,
    /// The outcome is not known, and it did not go out.
    Ambiguous,
    /// The outcome is not known, and it went out.
    AmbiguousLanded,
    /// MDK refuses it, and will again.
    Refused,
    /// It goes out, and the core crashes before it learns so.
    CrashAfter,
    /// MDK takes it and drops it before it goes out: nothing of it went, and MDK refuses its
    /// token from then on.
    Rejected,
    /// The outcome is not known, and it goes out `ms` later, while the core tries it again
    /// ([`Family::Late`]).
    Late {
        /// How much later.
        ms: u64,
    },
    /// MDK takes it, and the chat shows it at once, but for `ms` MDK says that it still has it
    /// queued: until then the core does not learn that it went out.
    Pending {
        /// For how long.
        ms: u64,
    },
}

/// Which read of what arrived fails, as a passing failure of MDK.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadStep {
    /// Where a message's group is, as when its state cannot be read for a moment.
    Place,
    /// What was stored after the read mark, in a catch-up.
    Stored,
    /// Which groups the agent is in, as a catch-up begins.
    Groups,
}

/// One step of a run. The names are the shared vocabulary's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum Action {
    /// The chat's owner invites the agent to it.
    Invite {
        /// The chat.
        chat: u8,
    },
    /// MDK stores a message (`Store(msg)`).
    Store {
        /// The message, by its place in [`Schedule::messages`].
        msg: usize,
    },
    /// A chat message arrives live (`Hear(msg)`).
    Hear {
        /// The message.
        msg: usize,
    },
    /// An answer or a control arrives live (`Ask(req)`).
    Ask {
        /// The message.
        msg: usize,
    },
    /// MDK announces a message it stored again, as its recovery may (`Reannounce(msg)`, MDK
    /// #3606); nothing when it is not stored.
    Reannounce {
        /// The message.
        msg: usize,
    },
    /// The live stream lags: what was not yet delivered is lost, and the core is told.
    Lag,
    /// The driver emits the next event of one of its turns or effects (`Emit(item, settles)`).
    Emit {
        /// Which, and in which variant.
        pick: u32,
        /// Whether an approval no one answered is given up on.
        force: bool,
    },
    /// The next request the driver gets is refused (`Refuse(req)`).
    Refuse,
    /// The next request the driver gets is taken after `ms` (`Take(req)`, late).
    Slow {
        /// How long it takes.
        ms: u64,
    },
    /// The harness is not ready for the chat of the next message or control the driver is asked about,
    /// and gets ready within `ms` (`Unready`): what it was asked about waits meanwhile (D-244).
    Unready {
        /// How long it takes.
        ms: u64,
    },
    /// The next request the driver gets is never answered.
    Hang,
    /// The next request the driver gets is taken and its effect never shown.
    Ignore,
    /// The driver ends (`DriverStops`).
    DriverStops,
    /// The next send meets `outcome` (`Send(send)`).
    Send {
        /// What it meets.
        outcome: Outcome,
    },
    /// The next read of this kind fails, for a moment (`ReadFails`).
    ReadFails {
        /// Which read.
        at: ReadStep,
    },
    /// The next save fails (`SaveFails`); the core stops.
    SaveFails,
    /// The process dies (`Crash`): at once when `after` is 0, else just before the `after`-th
    /// effect from here (a save, a send, a request to the driver, an invitation accepted).
    Crash {
        /// Which effect it comes before.
        after: u32,
    },
    /// The clock advances (`Tick`).
    Tick {
        /// By how much.
        ms: u64,
    },
    /// The core starts again from its saved state, with a new driver (`Restart`).
    Restart,
    /// The program starts and ends before its core runs, as when its harness does not come up
    /// (`StartFails`).
    StartFails,
    /// A clean stop (`Stop`).
    Stop,
}

impl Action {
    /// The message the step names, by its place in [`Schedule::messages`], if it names one.
    pub fn message(&self) -> Option<usize> {
        { *self }.message_mut().copied()
    }

    /// The message the step names, to number it again.
    pub(crate) fn message_mut(&mut self) -> Option<&mut usize> {
        match self {
            Action::Store { msg }
            | Action::Hear { msg }
            | Action::Ask { msg }
            | Action::Reannounce { msg } => Some(msg),
            _ => None,
        }
    }
}

/// Bugs to put back, for the tests that show the simulator finds each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BugSet {
    /// A send is saved only after it went.
    #[serde(default)]
    pub save_after_send: bool,
    /// A send whose outcome is not known is tried again under a new token.
    #[serde(default)]
    pub retry_ambiguous_with_new_token: bool,
    /// What the agent's words settle is ignored.
    #[serde(default)]
    pub settles_only_from_items: bool,
    /// A live message moves the read mark to its place, as before MDK #3606.
    #[serde(default)]
    pub mark_from_live: bool,
    /// When the program started is saved only once its core runs, as before D-231.
    #[serde(default)]
    pub start_saved_late: bool,
    /// The core knows an item only once it learned that its send went out, as before #533.
    #[serde(default)]
    pub known_once_sent: bool,
}

impl BugSet {
    /// Whether any is put back.
    pub fn any(&self) -> bool {
        self.save_after_send
            || self.retry_ambiguous_with_new_token
            || self.settles_only_from_items
            || self.mark_from_live
            || self.start_saved_late
            || self.known_once_sent
    }
}

/// Faults beyond what a run assumes, made by hand and never generated: they show that the
/// runner's own checks fail a run, as the bug switches show the properties do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Faults {
    /// The core's task panics as it ends after a clean stop, once everything is closed and sent.
    #[serde(default)]
    pub panic_when_stopped: bool,
    /// The harness emits nothing more once the fair part begins, so its work never ends.
    #[serde(default)]
    pub harness_stalls: bool,
}

impl Faults {
    /// Whether none is made.
    pub fn none(&self) -> bool {
        *self == Faults::default()
    }
}

/// A whole run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// What made it.
    pub name: RunName,
    /// How many chats the agent is in: 1 or 2.
    pub chats: u8,
    /// Bugs put back.
    #[serde(default)]
    pub bugs: BugSet,
    /// Faults made by hand.
    #[serde(default, skip_serializing_if = "Faults::none")]
    pub faults: Faults,
    /// The messages people post, by number.
    pub messages: Vec<Posted>,
    /// The steps, in order.
    pub steps: Vec<Action>,
}

impl Schedule {
    /// Whether every chat and message the schedule names is one it has: the world skips a step
    /// that names what is missing. A run of a schedule that fails this fails at once, naming the
    /// step, so one written by hand with a wrong number cannot pass without doing what it was
    /// written to check. A step that makes no sense where it falls is still valid, and so is one
    /// that hears a prompt by `Ask` or an answer by `Hear`: both hear the message they name, whose
    /// own kind says what it is.
    pub fn check(&self) -> Result<(), BadReference> {
        let chats = usize::from(self.chats);
        for (msg, posted) in self.messages.iter().enumerate() {
            if usize::from(posted.chat) >= chats {
                return Err(BadReference {
                    step: None,
                    detail: format!(
                        "m{msg} is posted to c{}, and the schedule has {chats} chats",
                        posted.chat
                    ),
                });
            }
        }
        for (step, action) in self.steps.iter().enumerate() {
            let bad = |detail: String| {
                Err(BadReference {
                    step: Some(step),
                    detail: format!("step {step}, {action:?}: {detail}"),
                })
            };
            if let Action::Invite { chat } = *action
                && usize::from(chat) >= chats
            {
                return bad(format!("the schedule has {chats} chats, so no c{chat}"));
            }
            if let Some(msg) = action.message()
                && msg >= self.messages.len()
            {
                return bad(format!(
                    "the schedule has {} messages, so no m{msg}",
                    self.messages.len()
                ));
            }
        }
        Ok(())
    }
}

/// A chat or message a schedule names and does not have ([`Schedule::check`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadReference {
    /// The step that names it; `None` for a message posted to a chat the schedule lacks.
    pub step: Option<usize>,
    /// What is wrong, naming the step, the chat or the message.
    pub detail: String,
}

impl fmt::Display for BadReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

/// How often each kind of fault step is generated, against the weights of ordinary steps.
#[derive(Clone, Copy, Default)]
struct Mix {
    crash: u32,
    save: u32,
    stop: u32,
    crash_after_send: u32,
    busy: u32,
    ambiguous: u32,
    refused: u32,
    rejected: u32,
    pending: u32,
    read: u32,
    lag: u32,
    late_hear: u32,
    reannounce: u32,
    refuse: u32,
    slow: u32,
    unready: u32,
    hang: u32,
    ignore: u32,
    driver_stops: u32,
    disorder: u32,
    late: u32,
    /// How many of ten restarts come only after a start that ends before its core runs.
    start_fails: u32,
}

/// A message arrives live.
fn hear(msg: usize, messages: &[Posted]) -> Action {
    if messages[msg].is_request() {
        Action::Ask { msg }
    } else {
        Action::Hear { msg }
    }
}

/// What a person posts next, to one of `chats` chats.
fn posting(rng: &mut Rng, chats: u8) -> Posted {
    let chat = rng.below(u64::from(chats)) as u8;
    let what = match rng.weighted(&[55, 20, 8, 5, 12]) {
        0 => What::Prompt {
            approval: rng.one_in(3),
        },
        1 => What::Answer,
        2 => What::Interrupt {
            item: rng.one_in(2),
        },
        3 => What::NewSession,
        _ => What::Set,
    };
    Posted { chat, what }
}

/// A prompt, and a person who at once answers or stops what the chat shows of its turn, before the
/// core learns that it went out, as `outcome` has it. The turn can have got to any part by then. The
/// core is up, and what earlier sends held up has a moment to go first. From then on no time passes,
/// since the core asks MDK again after 10 or 100 ms.
fn answered_at_once(
    rng: &mut Rng,
    chats: u8,
    outcome: Outcome,
    messages: &mut Vec<Posted>,
    steps: &mut Vec<Action>,
) {
    let chat = rng.below(u64::from(chats)) as u8;
    let (prompt, request) = (messages.len(), messages.len() + 1);
    let posted = if rng.one_in(2) {
        [What::Prompt { approval: true }, What::Answer]
    } else {
        [
            What::Prompt { approval: false },
            What::Interrupt { item: true },
        ]
    };
    messages.extend(posted.map(|what| Posted { chat, what }));
    let emit = Action::Emit {
        pick: rng.next_u64() as u32,
        force: false,
    };
    steps.extend([
        Action::Restart,
        Action::Tick { ms: 5_000 },
        Action::Store { msg: prompt },
        Action::Hear { msg: prompt },
    ]);
    steps.extend(vec![emit; rng.below(3) as usize]);
    steps.extend([
        Action::Send { outcome },
        emit,
        Action::Store { msg: request },
        Action::Ask { msg: request },
    ]);
}

/// A prompt, and a person who stops its turn twice. The harness ignores the first Stop, and the second
/// comes once the core has told the chat so, for which it takes 25 seconds at most (D-247).
fn stopped_twice(rng: &mut Rng, chats: u8, messages: &mut Vec<Posted>, steps: &mut Vec<Action>) {
    let chat = rng.below(u64::from(chats)) as u8;
    let prompt = messages.len();
    let stop = What::Interrupt { item: false };
    let approval = rng.one_in(2);
    messages.extend([What::Prompt { approval }, stop, stop].map(|what| Posted { chat, what }));
    let emit = Action::Emit {
        pick: rng.next_u64() as u32,
        force: false,
    };
    steps.extend([
        Action::Store { msg: prompt },
        Action::Hear { msg: prompt },
        emit,
        emit,
        Action::Ignore,
    ]);
    for msg in [prompt + 1, prompt + 2] {
        steps.extend([
            Action::Store { msg },
            Action::Ask { msg },
            Action::Tick { ms: 26_000 },
        ]);
    }
}

/// How the run of an agent moved over begins: what people wrote in its chats before, then up to
/// three starts that come to nothing, each with more written after it. Such a start ends before
/// its core runs, or its core ends while MDK cannot list its groups, and the save of when it
/// started can fail. What is stored and not announced goes in `unheard`.
fn moved_over(
    rng: &mut Rng,
    chats: u8,
    messages: &mut Vec<Posted>,
    unheard: &mut [Vec<usize>],
) -> Vec<Action> {
    let mut steps = Vec::new();
    // Something is written, and time passes: less than the second MDK tells apart, or more.
    let mut write = |rng: &mut Rng, steps: &mut Vec<Action>| {
        for _ in 0..1 + rng.below(2) {
            let msg = messages.len();
            messages.push(posting(rng, chats));
            steps.push(Action::Store { msg });
            if rng.one_in(2) {
                unheard[usize::from(messages[msg].chat)].push(msg);
            } else {
                steps.push(hear(msg, messages));
            }
        }
        steps.push(Action::Tick {
            ms: rng.pick(&[100, 1_000, 5_000]),
        });
    };
    write(rng, &mut steps);
    for _ in 0..rng.below(4) {
        match rng.below(6) {
            0 => steps.push(Action::SaveFails),
            1 => steps.push(Action::Crash { after: 1 }),
            _ => {}
        }
        let runs = rng.one_in(3);
        if runs {
            let unlisted = Action::ReadFails {
                at: ReadStep::Groups,
            };
            steps.extend([unlisted; 12]);
            steps.push(Action::Restart);
        } else {
            steps.push(Action::StartFails);
        }
        steps.push(Action::Tick { ms: 1_000 });
        write(rng, &mut steps);
        if runs {
            steps.push(if rng.one_in(2) {
                Action::Stop
            } else {
                Action::Crash { after: 0 }
            });
        }
    }
    steps
}

/// Makes the schedule a run's name stands for.
pub fn generate(name: &RunName) -> Schedule {
    let mut rng = Rng::new(name.mixed());
    let mix = name.family.mix();
    let chats: u8 = if rng.one_in(3) { 2 } else { 1 };
    let mut messages: Vec<Posted> = Vec::new();
    let mut steps: Vec<Action> = (0..chats).map(|chat| Action::Invite { chat }).collect();
    // For each chat, the messages stored and not yet heard, oldest first.
    let mut unheard: Vec<Vec<usize>> = vec![Vec::new(); usize::from(chats)];
    // Steps until a restart, after a fault that may stop the core.
    let mut restart_in: Option<u32> = None;
    let length = 30 + rng.below(90) as usize;
    if name.family.moved() {
        steps = moved_over(&mut rng, chats, &mut messages, &mut unheard);
        restart_in = Some(rng.below(4) as u32);
    }
    while steps.len() < length {
        if let Some(n) = restart_in {
            if n == 0 {
                if mix.start_fails > 0 && rng.below(10) < u64::from(mix.start_fails) {
                    steps.push(Action::StartFails);
                    restart_in = Some(rng.below(4) as u32);
                    continue;
                }
                steps.push(Action::Restart);
                restart_in = None;
                continue;
            }
            restart_in = Some(n - 1);
        }
        let weights = [
            30, // post
            if unheard.iter().any(|u| !u.is_empty()) {
                10
            } else {
                0
            },
            30, // emit
            10, // tick
            mix.crash,
            mix.save,
            mix.stop,
            mix.crash_after_send,
            mix.busy,
            mix.ambiguous,
            mix.refused,
            mix.rejected,
            mix.lag,
            mix.refuse,
            mix.slow,
            mix.hang,
            mix.ignore,
            mix.driver_stops,
            mix.late,
            mix.read,
            if messages.is_empty() {
                0
            } else {
                mix.reannounce
            },
            mix.pending,
            mix.unready,
            2, // a restart, which does nothing while the core runs
        ];
        let mut down = |rng: &mut Rng| restart_in = Some(rng.below(4) as u32);
        match rng.weighted(&weights) {
            0 => {
                let posted = posting(&mut rng, chats);
                let chat = posted.chat;
                let msg = messages.len();
                messages.push(posted);
                if mix.disorder > 0 && rng.below(10) < u64::from(mix.disorder) {
                    // Heard before it is stored, which MDK does not do.
                    steps.push(hear(msg, &messages));
                    unheard[usize::from(chat)].push(msg);
                    continue;
                }
                steps.push(Action::Store { msg });
                if mix.late_hear > 0 && rng.below(10) < u64::from(mix.late_hear) {
                    unheard[usize::from(chat)].push(msg);
                } else {
                    steps.push(hear(msg, &messages));
                }
            }
            1 => {
                let chats_waiting: Vec<usize> = (0..unheard.len())
                    .filter(|c| !unheard[*c].is_empty())
                    .collect();
                let chat = rng.pick(&chats_waiting);
                let msg = if mix.disorder > 0 {
                    if rng.one_in(2) {
                        unheard[chat].pop().expect("not empty")
                    } else {
                        unheard[chat].remove(0)
                    }
                } else {
                    // Any of them: MDK need not announce them in storage order.
                    let at = rng.below(unheard[chat].len() as u64) as usize;
                    unheard[chat].remove(at)
                };
                if mix.disorder > 0 && !steps.contains(&Action::Store { msg }) {
                    steps.push(Action::Store { msg });
                } else {
                    steps.push(hear(msg, &messages));
                }
            }
            2 => steps.push(Action::Emit {
                pick: rng.next_u64() as u32,
                force: rng.one_in(5),
            }),
            3 => steps.push(Action::Tick {
                ms: rng.pick(&[100, 1_000, 5_000, 15_000, 30_000, 130_000]),
            }),
            4 => {
                steps.push(Action::Crash {
                    after: rng.below(9) as u32,
                });
                down(&mut rng);
            }
            5 => {
                steps.push(Action::SaveFails);
                down(&mut rng);
            }
            6 => {
                steps.push(Action::Stop);
                down(&mut rng);
            }
            7 => {
                steps.push(Action::Send {
                    outcome: Outcome::CrashAfter,
                });
                down(&mut rng);
            }
            8 => steps.push(Action::Send {
                outcome: Outcome::Busy,
            }),
            9 => {
                let landed = Outcome::AmbiguousLanded;
                match rng.weighted(&[2, 1, 1]) {
                    0 => steps.push(Action::Send {
                        outcome: Outcome::Ambiguous,
                    }),
                    1 => steps.push(Action::Send { outcome: landed }),
                    _ => answered_at_once(&mut rng, chats, landed, &mut messages, &mut steps),
                }
            }
            10 => steps.push(Action::Send {
                outcome: Outcome::Refused,
            }),
            11 => steps.push(Action::Send {
                outcome: Outcome::Rejected,
            }),
            12 => steps.push(Action::Lag),
            13 => steps.push(Action::Refuse),
            14 => steps.push(Action::Slow {
                ms: rng.pick(&[200, 2_000, 8_000]),
            }),
            15 => {
                // A harness that hangs holds the core until it is killed: a prompt reaches it
                // (the `Hang` goes ahead of any move still queued).
                steps.push(Action::Hang);
                let chat = rng.below(u64::from(chats)) as u8;
                let msg = messages.len();
                messages.push(Posted {
                    chat,
                    what: What::Prompt { approval: false },
                });
                steps.push(Action::Store { msg });
                steps.push(Action::Hear { msg });
                for _ in 0..rng.below(3) {
                    steps.push(Action::Emit {
                        pick: rng.next_u64() as u32,
                        force: false,
                    });
                }
                steps.push(Action::Crash { after: 0 });
                restart_in = Some(0);
            }
            16 if rng.one_in(3) => {
                stopped_twice(&mut rng, chats, &mut messages, &mut steps);
                down(&mut rng);
            }
            16 => steps.push(Action::Ignore),
            17 => {
                steps.push(Action::DriverStops);
                down(&mut rng);
            }
            18 => steps.push(Action::Send {
                outcome: Outcome::Late {
                    ms: rng.pick(&[20_000, 40_000, 90_000]),
                },
            }),
            19 => steps.push(Action::ReadFails {
                at: match rng.weighted(&[2, 1, 1]) {
                    0 => ReadStep::Place,
                    1 => ReadStep::Stored,
                    _ => ReadStep::Groups,
                },
            }),
            20 => steps.push(Action::Reannounce {
                msg: rng.below(messages.len() as u64) as usize,
            }),
            21 => {
                let outcome = Outcome::Pending {
                    ms: rng.pick(&[200, 2_000, 20_000]),
                };
                answered_at_once(&mut rng, chats, outcome, &mut messages, &mut steps);
            }
            22 => steps.push(Action::Unready {
                ms: rng.pick(&[200, 5_000, 40_000]),
            }),
            _ => steps.push(Action::Restart),
        }
    }
    // What is left unheard is heard at the end, in the fair part of the run.
    Schedule {
        name: name.clone(),
        chats,
        bugs: BugSet::default(),
        faults: Faults::default(),
        messages,
        steps,
    }
}
