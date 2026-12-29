//! The core running: MDK on one side, a driver on the other, and the conversation between them.
//!
//! One task does everything, so the conversation is never touched from two places. It waits for
//! whichever comes first, a group message or a driver event, hands it to the conversation, and
//! carries out the acts that come back one at a time, telling the conversation how each went. A
//! driver request is always awaited to the end (D-066); only the wait for the driver's next event
//! is dropped when a group message comes first, which the trait allows (D-058). A stop drops the
//! task at whatever else it waits for, and gives a request a moment to end before it gives up the
//! request and the driver together, so the core ends before its service manager kills it (D-220).
//! The one piece of work done on the side is a file the agent sends (D-090): uploading it can take
//! long, so it runs as a task of its own, a few at once, and how it went comes back to this one,
//! which tells the driver. The core owns those tasks, and none outlives it (D-145). So does the
//! download of a message's files (D-197).
//!
//! A message holds up its own chat alone when it has to wait, for its files or because the driver
//! opens a session for the chat first or waits there for a turn to end (D-244). The core asks the
//! driver whether it is ready before it hands it anything that may take the harness a while. Until
//! then the message waits in its chat's own state ([`Held`]), its group's mark stays before it, and
//! nothing more is read in the group, so what comes after it keeps its place.
//!
//! What the core keeps across a restart is in its [`Store`]: the conversation's state, what
//! it means to send, and for each group how far it has read, in the order messages arrived
//! on this machine. What changed of it is written before anything leaves the core: a
//! message is marked read before it reaches the driver, so a crash never hands the driver
//! the same prompt twice (D-037); a request is pending on disk before the driver gets it,
//! so a crash leaves it to be settled (D-070); and a version of an item is queued on disk,
//! with what it settles and the token MDK keeps it under, right before it is sent, so a
//! crash leaves it to be sent again as it was, and MDK, which knows the token, sends
//! nothing twice (S1, S3). When it cannot be written the core stops where it is, as a crash
//! would, and the next start takes up what is on disk. A group is only ever read from
//! its mark, page by page, in the order MDK stored its messages, a few in each turn of the loop,
//! and its mark moves as each is handled. MDK's live notice of a message only wakes its group's reader: MDK may announce a
//! message again, or one before another stored earlier, or store one without a notice, so a
//! notice never moves a mark (MDK #3603). MDK does not replay what arrived while a program was
//! down, so on start, whenever the core falls behind, and on the core's tick, every group is read
//! from its mark. A message MDK cannot read for a moment is not taken as read: its group waits,
//! and is read again from its mark, a little later each time, while the other groups go on (S10,
//! L3).

use crate::carrier;
use crate::chat_folder::FolderRule;
use crate::chats::{Held, Marks, Progress};
use crate::config::Config;
use crate::conversation::{
    Act, AgentInfo, Conversation, HEARTBEAT_SECS, HeldReaction, IncomingFile, Saved, Sending,
};
use crate::files::{Folders, Inbox, MAX_INBOUND_FILE, MAX_INBOUND_MESSAGE, StageError};
use crate::keys::{EventKey, GroupKey, PubKey};
use crate::marmot::{
    FileFailed, Incoming, Live, Marmot, MediaDownloadFailed, Message, NotNow, Outcome, SendFailed,
    Side, Subscribed,
};
use crate::socket::{SocketDriver, accepted};
use crate::stop::{self, Stop, Stopping};
use crate::updates::{self, Failed, GitHub, Releases};
use crate::welcome::Welcome;
use marmot_agent_driver::{
    Action, Answer, Control, Driver, Exit, Next, Note, Output, Prompt, Reason, Refusal, STOP_HEARD,
    SendFile, Unstarted,
};
use marmot_agent_events::body::LivenessStatus;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

mod stopped;
pub use crate::store::{StateKey, Store, Writes};
pub use stopped::say_stopped;

/// The longest a group's sends wait before the next try, after failing again and again.
const SEND_WAIT_MAX: Duration = Duration::from_secs(10);

/// How long every chat waits, at most, for the invitations that are declined at a time, all
/// together: MDK declines none while it catches up, and anybody can invite the agent, as often as
/// they like.
const DECLINE_WITHIN: Duration = Duration::from_secs(1);

/// The longest a group waits before it asks again after a send MDK has queued.
const QUEUED_WAIT_MAX: Duration = Duration::from_millis(500);

/// How far apart the first events of two session items of a group go out at least. Apps go by the
/// chat's newest session item (D-175). MDK orders a chat by the whole second of each event, then by
/// its `seq`, which begins at 1 with each session, and then by its id, which is random: which of two
/// in the same second is the newest would be left to chance.
pub(crate) const SESSIONS_APART: Duration = Duration::from_secs(1);

/// How many files the agent sends are read and uploaded at once (D-145).
const FILES_AT_ONCE: usize = 2;

/// How many files the agent sends the core holds at once, those uploading included: one more is
/// refused as busy (D-145).
const FILES_HELD: usize = 16;

/// How many chats download inbound attachments concurrently.
const DOWNLOADS_AT_ONCE: usize = 4;

/// How long one inbound attachment download may take before timing out.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a core whose driver ended waits, in all, for MDK to take into its engine the sends it
/// has queued. One that is asked to stop has less time ([`stop::CORE`]).
const ENDED_WAIT: Duration = Duration::from_secs(60);

/// How long a newly started core stays up before sending its first `Running` liveness update
/// (D-197): a harness that fails immediately on every start never announces `Running`, so its
/// status goes stale and a crash loop never floods the owner's chat.
const START_GRACE: Duration = Duration::from_secs(60);

/// How many tries of one send MDK may take and drop before it went out, before the core gives
/// it up as refused. Each such try sent nothing, so the next is made under a new token.
pub const REJECTED_TRIES: u32 = 10;

/// How many stored rows the core reads from MDK at a time.
const PAGE: usize = 100;

/// How many stored messages one group hands on in one turn of the core's loop, so a long
/// catch-up, or a harness slow to take prompts, does not hold up a stop or the other chats.
const READS: usize = 8;

/// How many sends one group makes in one turn of the core's loop, so one chat's backlog, or a slow
/// MDK, does not hold up the others.
const DRAIN: usize = 8;

/// When to read again what MDK could not read for a moment, and how long that waited.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Again {
    /// When it is read again; `None` while it is being read.
    pub(crate) at: Option<Instant>,
    /// How long it waited last.
    pub(crate) wait: Duration,
}

impl Again {
    /// The wait after `last`: 100 ms the first time, twice as long each time after, up to
    /// [`SEND_WAIT_MAX`]. `None` while `last` still waits, whose time stands.
    fn after(last: Option<&Again>) -> Option<Again> {
        let wait = match last {
            Some(Again { at: Some(_), .. }) => return None,
            Some(last) => (last.wait * 2).min(SEND_WAIT_MAX),
            None => Duration::from_millis(100),
        };
        let at = Some(Instant::now() + wait);
        Some(Again { at, wait })
    }
}

/// The state file could not be written: the core stops where it is, as a crash would.
#[derive(Debug)]
struct Unsaved;

/// What the core says when it stops because it could not save.
const UNSAVED: &str = "the state file could not be written, so the core stopped";

/// Says so in the log, and gives it as why the core ended.
fn not_saved(_: Unsaved) -> String {
    eprintln!("marmot-agent: {UNSAVED}");
    UNSAVED.to_string()
}

/// The same, when the core had said already why it stopped.
const UNSAVED_AT_THE_END: &str = "the state file could not be written as the core stopped";

/// What the core's loop ended at, though no stop was asked for and every save went well.
enum End {
    /// The driver ended.
    Driver,
    /// MDK did: nothing more arrives.
    Mdk,
}

/// How long the core waits to try publishing the agent's name again after a try that failed, at
/// first and at most: twice as long after each.
const NAME_WAIT: Duration = Duration::from_secs(10);
const NAME_WAIT_MAX: Duration = Duration::from_secs(600);

/// How many times a file is offered to MDK while MDK says it is busy, about half a minute in all.
const FILE_BUSY_TRIES: u32 = 10;

/// How a file the agent asked to send went, for the driver.
struct Uploaded {
    id: String,
    chat: marmot_agent_driver::ChatId,
    result: Result<(), Refusal>,
}

/// A file the agent asked to send, waiting for its turn to upload. Where it goes, the chat's
/// group and running turn, and the folders it may come from, were taken when it was asked for
/// (D-090).
struct Waiting {
    id: String,
    chat: marmot_agent_driver::ChatId,
    path: PathBuf,
    group: GroupKey,
    turn: Option<marmot_agent_events::TurnId>,
    folders: Folders,
}

/// The files the agent asked to send that the core holds: at most [`FILES_AT_ONCE`] uploading,
/// each a task the core owns, and the rest waiting, [`FILES_HELD`] in all (D-145). A waiting file
/// is only its path until its turn comes, so the bytes held are those of the files uploading.
struct Files {
    uploading: tokio::task::JoinSet<Result<(), Refusal>>,
    /// Which file each upload is.
    running: HashMap<tokio::task::Id, (String, marmot_agent_driver::ChatId)>,
    waiting: VecDeque<Waiting>,
    /// How each file went that the driver has not heard of yet, by its id.
    untold: VecDeque<(String, Result<(), Refusal>)>,
    /// One for each file that may be read at once. A read holds one until it has returned, even
    /// after its upload was stopped, since a read on its own thread cannot be stopped.
    reads: Arc<tokio::sync::Semaphore>,
    /// Whether the core takes them all back before it ends, so no read outlives it: it does
    /// unless it shares them with the cores before and after it, as [`serve`]'s do, and then
    /// whoever made them does.
    owns_reads: bool,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            uploading: tokio::task::JoinSet::new(),
            running: HashMap::new(),
            waiting: VecDeque::new(),
            untold: VecDeque::new(),
            reads: Arc::new(tokio::sync::Semaphore::new(FILES_AT_ONCE)),
            owns_reads: true,
        }
    }
}

impl Files {
    fn rebind(&mut self, old: &GroupKey, new: &GroupKey) {
        let Self {
            uploading: _,
            running: _,
            waiting,
            untold: _,
            reads: _,
            owns_reads: _,
        } = self;
        for item in waiting {
            if item.group == *old {
                item.group = new.clone();
            }
        }
    }

    /// How many files are held, uploading or waiting.
    fn held(&self) -> usize {
        self.running.len() + self.waiting.len()
    }

    /// How an upload went, once its task has ended: a task that did not finish, as when it
    /// panicked or was stopped, failed with `detail`.
    fn ended(&mut self, ended: Ended, detail: &str) -> Option<Uploaded> {
        let (task, result) = match ended {
            Ok((task, result)) => (task, result),
            Err(error) => {
                let failed = Refusal {
                    reason: Reason::Failed,
                    detail: Some(detail.into()),
                    unanswered: false,
                    ended: false,
                };
                (error.id(), Err(failed))
            }
        };
        let (id, chat) = self.running.remove(&task)?;
        Some(Uploaded { id, chat, result })
    }

    /// Stops every upload, and waits for each to end. It saves nothing, so it ends the files
    /// whether or not a save can be made. Gives how each upload went, and whether it was stopped,
    /// for the driver and the chat.
    async fn stop<S>(&mut self, stop: &mut Stopping<S>) -> Vec<(Uploaded, bool)>
    where
        S: Future<Output = Instant> + Unpin,
    {
        const STOPPED: &str = "The agent stopped while the file was being sent.";
        self.uploading.abort_all();
        let mut ended = Vec::new();
        while let Some(Some(done)) = {
            let next = self.uploading.join_next_with_id();
            stop.within(stop::CORE, "while uploads ended", next).await
        } {
            let stopped = matches!(&done, Err(error) if error.is_cancelled());
            let detail = if stopped {
                STOPPED
            } else {
                "It could not be uploaded or sent."
            };
            if let Some(done) = self.ended(done, detail) {
                ended.push((done, stopped));
            }
        }
        // One that has not ended when the stop's time is over ends with the program.
        for (_, (id, chat)) in self.running.drain() {
            let result = Err(Refusal {
                detail: Some(STOPPED.into()),
                ..Refusal::new(Reason::Failed)
            });
            ended.push((Uploaded { id, chat, result }, true));
        }
        ended
    }
}

/// Ends once every read of a file has returned. The read of a file whose upload was stopped goes
/// on on its own thread until it returns, and its file reaches no MDK, since the task that would
/// have sent it is gone (D-145).
async fn reads_returned(reads: &tokio::sync::Semaphore) {
    drop(reads.acquire_many(FILES_AT_ONCE as u32).await);
}

/// How an upload's task ended.
type Ended = Result<(tokio::task::Id, Result<(), Refusal>), tokio::task::JoinError>;

/// A message's files, each with its contents, or why it has none.
type Downloaded = Vec<(IncomingFile, Result<Vec<u8>, MediaDownloadFailed>)>;

/// How an inbound download task ended.
type DownloadEnded = Result<(tokio::task::Id, Downloaded), tokio::task::JoinError>;

/// The files of a message whose prompt waits for them ([`Held`]), and which wait for a download
/// concurrency slot themselves.
struct WaitingDownload {
    group: GroupKey,
    event: EventKey,
    files: Vec<IncomingFile>,
}

/// Bounded background inbound attachment downloads owned by the core (D-145, D-197).
#[derive(Default)]
struct Downloads {
    running: tokio::task::JoinSet<Downloaded>,
    /// The group and the message each running one is for.
    active: HashMap<tokio::task::Id, (GroupKey, EventKey)>,
    waiting: VecDeque<WaitingDownload>,
}

impl Downloads {
    fn rebind(&mut self, old: &GroupKey, new: &GroupKey) {
        let Self {
            running: _,
            active,
            waiting,
        } = self;
        for (group, _) in active.values_mut() {
            if group == old {
                *group = new.clone();
            }
        }
        for item in waiting {
            if item.group == *old {
                item.group = new.clone();
            }
        }
    }

    async fn stop(&mut self) {
        self.running.abort_all();
        while self.running.join_next().await.is_some() {}
        self.active.clear();
        self.waiting.clear();
    }
}

/// What woke the core's loop: one of the things it waits for. One lives at a time, briefly, so
/// its size does not matter.
#[allow(clippy::large_enum_variant)]
enum Woke {
    /// The clock's tick, for the requests that have waited too long.
    Tick,
    /// A group's sends may be tried again.
    Retry,
    /// The driver's next event, or its end.
    Driver(Option<Output>),
    /// A file's upload ended.
    Uploaded(Ended),
    /// An inbound attachment download batch ended.
    Downloaded(DownloadEnded),
    /// A live event from the Marmot side.
    Marmot(Live),
    /// The update check ended (D-210).
    Checked(Checked),
}

/// What a stop's time may be over at, for the log line (D-220).
const REQUEST: &str = "while the harness took a request";
const READING: &str = "while a file was read";

/// How many things the core's loop waits for: the variants of [`Woke`].
const WAITS: usize = 7;

/// How an update check ended: the newest stable release by tag prefix, or why there is none, or
/// the task's end when it was stopped.
type Checked = Result<Result<BTreeMap<String, String>, Failed>, tokio::task::JoinError>;

/// The core's driver, and the request it has not answered yet.
///
/// A request is never dropped with the driver kept (D-066). A stop drops whatever else the core
/// waits for, so it looks here first. It gives a request under way a moment, and then gives up the
/// request and the driver together (D-220).
struct Driven<D> {
    /// `None` once the core gave it up.
    driver: Option<D>,
    under_way: UnderWay,
}

/// A request to the driver.
enum Request {
    /// A prompt, whose sender is told if the core gives it up.
    Prompt(Box<Prompt>),
    /// An answer or a control, which is pending in the state file, or how a file went.
    Other,
}

/// The request the driver has not answered yet, if any. The core's loop notes it, and its stop
/// reads it.
#[derive(Clone, Default)]
struct UnderWay(Arc<Mutex<Option<Request>>>);

impl UnderWay {
    fn lock(&self) -> MutexGuard<'_, Option<Request>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the driver's `answer` to `request`, which is under way until it comes.
    async fn until<T>(&self, request: Request, answer: impl Future<Output = T>) -> T {
        *self.lock() = Some(request);
        let answer = answer.await;
        *self.lock() = None;
        answer
    }

    /// Runs the core's loop on until the driver has answered the request under way, and from
    /// there to the next thing it waits for. What the loop gave, if it ended meanwhile.
    async fn over<T>(&self, mut looping: Pin<&mut impl Future<Output = T>>) -> Option<T> {
        std::future::poll_fn(|cx| {
            if self.lock().is_none() {
                return Poll::Ready(None);
            }
            match looping.as_mut().poll(cx) {
                Poll::Ready(ended) => Poll::Ready(Some(ended)),
                Poll::Pending if self.lock().is_some() => Poll::Pending,
                Poll::Pending => Poll::Ready(None),
            }
        })
        .await
    }
}

impl<D: Driver> Driven<D> {
    fn new(driver: D) -> Self {
        Self {
            driver: Some(driver),
            under_way: UnderWay::default(),
        }
    }

    /// What a request to a driver the core gave up comes back with: it was never given.
    fn gone() -> Refusal {
        Refusal {
            ended: true,
            ..Refusal::new(Reason::Failed)
        }
    }

    /// Whether the driver is ready for `next` (D-244). One the core gave up is: it refuses it.
    fn ready(&mut self, next: Next<'_>) -> bool {
        (self.driver.as_mut()).is_none_or(|driver| driver.ready(next))
    }

    async fn prompt(&mut self, prompt: Prompt) -> Result<(), Refusal> {
        let driver = self.driver.as_mut().ok_or_else(Self::gone)?;
        let request = Request::Prompt(Box::new(prompt.clone()));
        self.under_way.until(request, driver.prompt(prompt)).await
    }

    async fn answer(&mut self, answer: Answer) -> Result<(), Refusal> {
        let driver = self.driver.as_mut().ok_or_else(Self::gone)?;
        (self.under_way)
            .until(Request::Other, driver.answer(answer))
            .await
    }

    async fn control(&mut self, control: Control) -> Result<(), Refusal> {
        let driver = self.driver.as_mut().ok_or_else(Self::gone)?;
        (self.under_way)
            .until(Request::Other, driver.control(control))
            .await
    }

    async fn file_sent(&mut self, id: String, result: Result<(), Refusal>) {
        if let Some(driver) = &mut self.driver {
            (self.under_way)
                .until(Request::Other, driver.file_sent(id, result))
                .await;
        }
    }

    async fn next_event(&mut self) -> Option<Output> {
        self.driver.as_mut()?.next_event().await
    }

    async fn exit(&mut self) -> Option<Exit> {
        self.driver.as_mut()?.exit().await
    }

    fn notes(&mut self) -> Vec<Note> {
        (self.driver.as_mut())
            .map(Driver::notes)
            .unwrap_or_default()
    }

    fn arrived(&self) -> Option<std::time::Instant> {
        self.driver.as_ref()?.arrived()
    }

    /// Has the driver give its harness up (D-247): what it closes then is still taken from it.
    fn restart(&mut self) {
        if let Some(driver) = &mut self.driver {
            driver.give_up();
        }
    }

    /// Gives up the driver with the request it has not answered, if there is one: that request.
    fn give_up(&mut self) -> Option<Request> {
        let request = self.under_way.lock().take()?;
        self.driver = None;
        Some(request)
    }
}

/// The core: MDK, a driver, and the conversation. It reaches MDK through [`Side`], which
/// [`Marmot`] is, so a simulator can stand in for MDK.
pub struct Core<D: Driver, M: Side = Marmot> {
    marmot: M,
    driver: Driven<D>,
    /// The conversation, and with it all that the core knows of each chat: what the loop notes of
    /// one belongs there too ([`Progress`]), so that it goes along when the chat moves to another
    /// group ([`Core::rebind_group`]).
    conversation: Conversation,
    store: Store,
    config: Config,
    /// The folders the agent may send files from (D-090).
    folders: Folders,
    /// Bounded temporary storage for decrypted inbound attachments, outside the account home.
    inbox: Inbox,
    /// In-flight and per-chat queued inbound attachment downloads.
    downloads: Downloads,
    /// The files the agent asked to send that are uploading or waiting to (D-145).
    files: Files,
    /// The core's clock, which never jumps, for how long a control has waited (D-087). Tokio's,
    /// which is the system's except in a simulation, whose clock is virtual.
    started: Instant,
    /// Whether the core is ending: everything it closes is queued and saved before any of it is
    /// sent, and before the driver hears how its files went.
    closing: bool,
    /// When this core subscribed to MDK's live events ([`Subscribed`]), or the earlier start that
    /// the state file still kept, by the machine's clock, in whole seconds as MDK gives the time
    /// a message arrived; zero until it runs.
    since: u64,
    /// When to list the groups again, for a catch-up that MDK could not list them for.
    listing: Option<Again>,
    /// How many tries of a send MDK may drop before it is given up: [`REJECTED_TRIES`].
    rejected_tries: u32,
    /// Whether [`DRAIN`] holds: not when the core stops, which sends all it can.
    bounded: bool,
    /// Which of the things the loop waits for is looked at first in its next turn: each in its
    /// turn, so when several are ready at once none waits behind the others for long, and the
    /// same inputs always give the same order, which a simulation replays.
    first: usize,
    /// What the driver gave while a catch-up, or the `no_effect` net, looked whether it had
    /// anything ready ([`Core::driver_ready`]): one output at most, with when it reached the
    /// driver on the core's clock, which the loop takes in the driver's turn.
    early: Option<(Output, u64)>,
    /// Whether the driver has ended: the loop ends, and nothing more is read for it.
    ended: bool,
    /// Whether the chats' members are to be read again on the next tick, as MDK could not list
    /// them last time, or as the owner changed what each of their chats shows
    /// ([`Core::show_rights`]).
    members_again: bool,
    /// The welcome the owner is to be sent in their two-person chat, until it is queued (D-192).
    welcome: Option<Welcome>,
    /// Whether the driver refused a prompt as one that has ended, or had to give its harness up
    /// (D-247): nothing more is read for it, and what it still has is taken until it ends (D-139,
    /// D-180).
    gone: bool,
    /// Where the update check lists the releases: GitHub, unless a test stands in (D-210).
    releases: Arc<dyn Releases>,
    /// The update check under way, as a task of its own, so a slow network holds up nothing.
    checking: tokio::task::JoinSet<Result<BTreeMap<String, String>, Failed>>,
    /// When the next update check is due, while the check is on and has a chat to report in.
    next_check: Option<Instant>,
    /// Faults put back for the simulator, to show its checks find them: none in use.
    #[cfg(feature = "sim-bugs")]
    bugs: Bugs,
}

/// Bugs fixed before, put back on purpose so the simulator can show it finds each
/// (`docs/design/verification.md`, "A check must be shown to catch its bug"). Only in a build
/// with the `sim-bugs` feature, which no release has. The core's hooks for them are named `bug_…`
/// (and `with_bugs`): the nightly mutation run leaves them out by that name, since only the
/// simulator exercises them.
#[cfg(feature = "sim-bugs")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bugs {
    /// A send is saved only after it went, not before: a crash in between forgets it (S2, S3).
    pub save_after_send: bool,
    /// A send whose outcome is not known is tried again under a new token, as if MDK had dropped
    /// it: MDK cannot tell it is the send it already has (S1, S3).
    pub retry_ambiguous_with_new_token: bool,
    /// What the agent's words settle is ignored: settles are read only from items (S1).
    pub settles_only_from_items: bool,
    /// A live message in a group with a mark is handled itself, and moves the mark to its place,
    /// as before MDK #3606: one announced before a message stored earlier passes it (S10, L3).
    pub mark_from_live: bool,
    /// An item is known only once the core learned that its send went out, as before #533: who
    /// answers it before that is told that the agent does not know it (S16).
    pub known_once_sent: bool,
}

/// Validated startup configuration and saved state for a [`Core`].
pub struct Prepared {
    folders: Folders,
    saved: Saved,
    store: Store,
}

impl Prepared {
    /// Checks the settings and loads the saved state, failing on anything that would keep a
    /// [`Core`] from starting.
    pub fn load(config: &Config, store: Store) -> Result<Self, String> {
        // A listed folder is checked against the home, since an import or a hand may have put
        // one in the wrong place; whatever the folders, no file inside the home is sent unless
        // the owner allows it (D-099).
        let folders = Folders::from_config(config)?;
        let saved = store.load()?;
        Ok(Self {
            folders,
            saved,
            store,
        })
    }
}

impl<D: Driver, M: Side> Core<D, M> {
    /// A core for the agent on `marmot`, driving `driver`, with the settings in `config`, keeping
    /// its state in `store`.
    pub fn new(marmot: M, driver: D, config: &Config, store: Store) -> Result<Self, String> {
        let prepared = Prepared::load(config, store)?;
        Ok(Self::from_prepared(marmot, driver, config, prepared))
    }

    fn from_prepared(marmot: M, driver: D, config: &Config, prepared: Prepared) -> Self {
        let Prepared {
            folders,
            saved,
            store,
        } = prepared;
        let mut conversation = Conversation::new(
            marmot.agent().clone(),
            driver.harness().name,
            config.rights(),
            driver.capabilities(),
            saved,
        )
        .with_activity(config.full_activity.clone())
        .with_chat_rights(config.allow_chat_rights)
        .with_answers(config.answers)
        .with_restarts(driver.restart_ends_turns())
        .with_update_check(
            config.update_check,
            updates::running(driver.connector().as_ref()),
        )
        .with_info(AgentInfo {
            version: driver.harness().version,
            label: config.label.clone(),
            show_owner: config.show_owner,
        });
        // A driver that works in a folder of its own lets each chat move it (D-101).
        let folder = driver.folder();
        if let Some(folder) = &folder {
            let rule = FolderRule::new(folder, config.folders.as_deref(), &config.home);
            conversation = conversation.with_folders(rule);
        }
        // Files come from the folders listed, or else the harness's working folder, which a
        // connector states in its hello (D-090).
        let folders = if config.files_from.is_none() && config.file_folders().is_empty() {
            folders.others(folder.as_slice())
        } else {
            folders
        };
        Self {
            marmot,
            driver: Driven::new(driver),
            conversation,
            store,
            folders,
            inbox: Inbox::for_home(Some(&config.home)),
            downloads: Downloads::default(),
            files: Files::default(),
            config: config.clone(),
            started: Instant::now(),
            closing: false,
            since: 0,
            listing: None,
            rejected_tries: REJECTED_TRIES,
            bounded: true,
            first: 0,
            early: None,
            ended: false,
            members_again: false,
            welcome: config.welcome.clone().filter(|w| !w.sent()),
            gone: false,
            releases: Arc::new(GitHub),
            checking: tokio::task::JoinSet::new(),
            next_check: None,
            #[cfg(feature = "sim-bugs")]
            bugs: Bugs::default(),
        }
    }

    /// Puts back the bugs in `bugs`, for the simulator.
    #[cfg(feature = "sim-bugs")]
    pub fn with_bugs(mut self, bugs: Bugs) -> Self {
        self.bugs = bugs;
        self.conversation
            .settles_only_from_items(bugs.settles_only_from_items);
        self.conversation.bug_known_once_sent = bugs.known_once_sent;
        self
    }

    /// Shares `reads`, the permits for the files read at once, with the cores before and after
    /// it (D-145).
    /// The core does not wait for a read left going as it ends, so a read stalled on a slow
    /// folder holds up no next connector; it still holds its permit until it returns.
    fn sharing_reads(mut self, reads: Arc<tokio::sync::Semaphore>) -> Self {
        self.files.reads = reads;
        self.files.owns_reads = false;
        self
    }

    /// Lists the releases for the update check from `releases`, in place of GitHub: for the tests.
    pub fn checking_releases(mut self, releases: Arc<dyn Releases>) -> Self {
        self.releases = releases;
        self
    }

    /// A send is given up after MDK dropped `tries` of its tries: for the tests.
    pub fn rejected_sends(mut self, tries: u32) -> Self {
        self.rejected_tries = tries;
        self
    }

    /// Runs until the driver ends or `stop` resolves. MDK's runtime must already have been
    /// subscribed to (`live`, as [`crate::marmot::subscribe`] does) and started, so nothing that
    /// arrives during start-up is missed; and subscribed to before the harness started, since
    /// what a group with no read mark received by then is its history. `stop` gives when the stop
    /// was asked for: the core then ends within its part of the time from there, whatever it waits
    /// for (D-220). An error, which the log has said already, when the state file could not be
    /// written, where the core stopped as it was, and when the harness or MDK went by itself
    /// (D-228).
    pub async fn run(
        mut self,
        live: Subscribed<M::Events>,
        stop: impl Future<Output = Instant>,
    ) -> Result<(), String> {
        let kept = self.conversation.saved().first_start();
        self.since = kept.unwrap_or(live.since);
        let stop = pin!(stop);
        let mut stop = Stopping::new(stop);
        match self.run_until(live.events, &mut stop).await {
            Ok(None) => Ok(()),
            Ok(Some(why)) => Err(why),
            Err(unsaved) => Err(not_saved(unsaved)),
        }
    }

    /// [`Core::run`]. Gives why the core ended, if neither a stop nor a failed save ended it.
    async fn run_until<S>(
        &mut self,
        events: M::Events,
        stop: &mut Stopping<S>,
    ) -> Result<Option<String>, Unsaved>
    where
        S: Future<Output = Instant> + Unpin,
    {
        self.note_history()?;
        // The agent's name goes out beside everything else, as a task the core ends when it stops.
        let _naming = (self.config.name.clone()).map(|name| {
            let (marmot, relays) = (self.marmot.clone(), self.config.relays.clone());
            Ending(tokio::spawn(publish_name(marmot, name, relays)))
        });
        // A stop drops the loop at whatever it waits for, at start too. The loop waits only where
        // a crash loses nothing: a message is not marked read before the wait for what it is, and
        // a send goes on in MDK, under the token on disk (D-109). Only a request to the driver is
        // not dropped at once: the driver has a moment to answer it (D-066).
        let under_way = self.driver.under_way.clone();
        let ended = {
            let mut looping = pin!(self.run_loop(events));
            match stop.unless_asked(looping.as_mut()).await {
                Some(ended) => Some(ended),
                None => {
                    let answered = under_way.over(looping);
                    (stop.within(stop::DRIVER, REQUEST, answered).await).flatten()
                }
            }
        };
        // What the driver has to say from before a stop. What the stop does to the harness, it says
        // only `STOP_HEARD` later (D-228).
        if stop.since().is_none_or(|time| time < STOP_HEARD) {
            self.log_notes();
        }
        let why = match &ended {
            Some(Ok(end)) => self.why_it_ended(end, stop).await,
            _ => None,
        };
        self.closing = true;
        let mut closed = match ended {
            Some(Err(Unsaved)) => Err(Unsaved),
            Some(Ok(_)) | None => self.close(stop).await,
        };
        if closed.is_err() {
            // The core stops where it was and saves nothing more, but no upload it started goes on
            // after it (D-145).
            self.stop_files(stop).await;
        }
        let told = stop.within(stop::DRIVER, REQUEST, self.tell_files()).await;
        if told.is_none() {
            self.driver.give_up();
        }
        if closed.is_ok() {
            let sending = self.send_what_is_left();
            if let Some(sent) = stop.within(stop::CORE, "while sending", sending).await {
                closed = sent;
            }
        }
        // No read goes on after the core, unless the cores after it share them, or the stop's time
        // is over: then it ends with the program.
        if self.files.owns_reads {
            let returned = reads_returned(&self.files.reads);
            stop.within(stop::CORE, READING, returned).await;
        }
        if let Some(doing) = stop.out_of_time() {
            stop::out_of_time(doing, Some(self.conversation.sends_queued()));
        }
        if closed.is_err() && why.is_some() {
            eprintln!("marmot-agent: {UNSAVED_AT_THE_END}");
            return Ok(why);
        }
        closed.map(|()| why)
    }

    /// Why the core ended though nobody asked it to: the harness went by itself, or MDK did. The
    /// log says it before the core closes what is open, which can take a while. A stop of the
    /// agent's service ends the harness too, which the core can see before it hears of the stop: so
    /// it waits a moment, and then has nothing to say (D-228).
    async fn why_it_ended<S>(&mut self, end: &End, stop: &mut Stopping<S>) -> Option<String>
    where
        S: Future<Output = Instant> + Unpin,
    {
        let went = async {
            let went = match end {
                End::Driver => self.driver.exit().await?.to_string(),
                End::Mdk => "MDK ended".into(),
            };
            tokio::time::sleep(STOP_HEARD).await;
            Some(went)
        };
        let why = format!("{}, so the core stopped", stop.unless_asked(went).await??);
        eprintln!("marmot-agent: {why}");
        Some(why)
    }

    /// Logs what the driver has to say of its harness since the last time (D-228).
    fn log_notes(&mut self) {
        for note in self.driver.notes() {
            eprintln!("marmot-agent: {note}");
        }
    }

    /// Closes what the core has open, and queues and saves all of it before any of it is sent: a
    /// crash after that sends what is left when the core starts again, and closes nothing twice.
    /// A stop never cuts it short, and it waits for nothing but the uploads it ends (D-220).
    async fn close<S>(&mut self, stop: &mut Stopping<S>) -> Result<(), Unsaved>
    where
        S: Future<Output = Instant> + Unpin,
    {
        let mut acts = Vec::new();
        // The harness may have the prompt the core gave up on, so it is never handed over again,
        // and its sender is told that it may not have arrived (D-037, D-129). An answer or a
        // control is pending, and is settled with what is open.
        if let Some(Request::Prompt(prompt)) = self.driver.give_up() {
            let unanswered = Refusal {
                unanswered: true,
                ..Refusal::new(Reason::Failed)
            };
            acts.extend(self.conversation.prompted(&prompt, Err(unanswered)));
        }
        // What the core took from the driver to look at is read before the stop, so a file it asks
        // to send is answered with the others (D-145).
        if let Some((output, _)) = self.early.take() {
            self.take(output).await?;
        }
        for done in self.stop_files(stop).await {
            acts.extend(self.file_refused(&done));
        }
        acts.extend(self.conversation.ended());
        self.carry_out(acts).await?;
        // Only a core that is asked to stop says so, not one whose driver ended (D-199).
        if stop.is_asked().await {
            self.say_stopped().await?;
        }
        Ok(())
    }

    /// Queues "Stopped" for each chat that still shows the agent as running (D-199), also one the
    /// core has not looked at yet, to see who is in it.
    async fn say_stopped(&mut self) -> Result<(), Unsaved> {
        let running = self.conversation.saved().shown_running();
        let groups: Vec<GroupKey> = running.map(|(group, _)| group.clone()).collect();
        for group in groups {
            self.send_liveness(&group, LivenessStatus::Stopped, false)
                .await?;
        }
        Ok(())
    }

    /// Sends what is queued. What MDK has queued is asked after until its engine takes it, for a
    /// while, and what comes after it is sent then. What MDK is busy for waits for the next start.
    async fn send_what_is_left(&mut self) -> Result<(), Unsaved> {
        // A stop whose time is over by now is looked at first: then nothing more is sent.
        tokio::task::yield_now().await;
        for (_, chat) in self.conversation.each_progress_mut() {
            chat.retry = None;
        }
        self.bounded = false;
        self.flush_all().await?;
        let began = Instant::now();
        loop {
            let queued = self.conversation.groups_where(|chat| chat.queued);
            if queued.is_empty() || began.elapsed() >= ENDED_WAIT {
                return Ok(());
            }
            let next = (self.conversation.each_progress())
                .filter(|(_, chat)| chat.queued)
                .filter_map(|(_, chat)| chat.retry.map(|(at, _)| at))
                .min();
            tokio::time::sleep_until(next.unwrap_or_else(Instant::now)).await;
            for group in queued {
                self.flush(&group).await?;
            }
            self.save()?;
        }
    }

    /// Notes, for each group with no read mark, what is its history: what arrived by the time this
    /// core subscribed, or by the earlier start the state file still kept, unless an earlier core
    /// noted a time of its own. It is saved before the core waits for anything, as a stop or a
    /// crash can come at any wait: the next core subscribes later, and would take what arrived in
    /// between as history too (D-111, D-220). From then on the state file keeps no start. A group
    /// it will join gets one as well: it need not be new to the agent
    /// ([`Core::reconcile_invitations`]).
    fn note_history(&mut self) -> Result<(), Unsaved> {
        // First any group MDK replaced via ReInit while the core was stopped gets the marks of the
        // one it replaced, before anything is sent there. While MDK cannot say which those are, a
        // group with no mark may be one of them, and nothing is noted: the start stays kept, for
        // the next catch-up to try again, or the next core (D-231). The same goes for while it
        // cannot list the invitations.
        let Some(groups) = self.reconcile_reinit()? else {
            return Ok(());
        };
        let Ok(invitations) = self.marmot.invitations() else {
            return Ok(());
        };
        for group in &groups {
            self.note_history_of(group);
        }
        for (group, by) in &invitations {
            if self.may_invite(by.as_ref()) {
                self.note_history_before_joining(group);
            }
        }
        self.conversation.saved_mut().set_first_start(None);
        self.save()
    }

    /// Notes for `group`, if it has no read mark, that what arrived by the start is its history.
    fn note_history_of(&mut self, group: &GroupKey) {
        let marks = self.conversation.marks_mut(group);
        if marks.read.is_none() {
            marks.history.get_or_insert(self.since);
        }
    }

    /// The same for a group the agent has not joined yet. A mark of 0 is none there: a core saves it
    /// before it joins a group it takes for new, and earlier ones took each for new.
    fn note_history_before_joining(&mut self, group: &GroupKey) {
        let marks = self.conversation.marks_mut(group);
        marks.read = marks.read.filter(|read| *read != 0);
        self.note_history_of(group);
    }

    /// Whether the agent joins a group that `by` invites it to.
    fn may_invite(&self, by: Option<&PubKey>) -> bool {
        by.is_some_and(|by| self.config.may_invite(by))
    }

    /// The second by which what arrived in `group`, which has no read mark, is its history.
    fn history_until(&self, group: &GroupKey) -> u64 {
        let noted = self.conversation.marks(group).history;
        noted.unwrap_or(self.since)
    }

    /// The read mark of `group`, once it has one.
    fn mark(&self, group: &GroupKey) -> Option<i64> {
        self.conversation.marks(group).read
    }

    /// Runs until the driver or MDK ends, or a save fails. A stop drops it at what it waits for.
    #[expect(clippy::too_many_lines, reason = "#506: split it before you change it")]
    async fn run_loop(&mut self, mut events: M::Events) -> Result<End, Unsaved> {
        // What a stopped core left queued goes first, then what it left open is closed.
        self.flush_all().await?;
        let recovered = self.conversation.recover();
        self.carry_out(recovered).await?;
        self.reconcile_invitations().await?;
        self.show_rights().await?;
        self.catch_up().await?;
        let mut clock = tokio::time::interval(std::time::Duration::from_secs(10));
        loop {
            // A turn waits for nothing while everything has more ready: a stop is looked at here.
            tokio::task::yield_now().await;
            self.log_notes();
            // Each group may send a few more events in this turn.
            for (_, chat) in self.conversation.each_progress_mut() {
                chat.drained = 0;
            }
            let chats = || self.conversation.each_progress().map(|(_, chat)| chat);
            let sends = chats().filter_map(|chat| chat.retry.map(|(at, _)| at));
            let reads = (chats().flat_map(|chat| [chat.unread, chat.invite]))
                .chain([self.listing])
                .filter_map(|again| again?.at);
            // A group with more to read is read on in this turn, after other work.
            let behind = chats().any(|chat| chat.behind).then(Instant::now);
            let retry = sends.chain(reads).chain(behind).min();
            let retry = async move {
                match retry {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            // Whichever comes first. The waits not taken are dropped, which each allows: the
            // driver's by its trait (D-058), the others lose nothing.
            let first = self.first;
            self.first = (first + 1) % WAITS;
            // The files waiting go once the driver waits for more.
            self.start_uploads().await;
            self.start_downloads();
            // A driver a catch-up, or the files, found ended is handed nothing more, once what it
            // gave before its end is read.
            if self.ended && self.early.is_none() {
                return Ok(End::Driver);
            }
            let woke = {
                let mut tick = pin!(clock.tick());
                let mut retry = pin!(retry);
                // What the driver gave while a catch-up looked comes first in the driver's turn.
                let (early, driver) = (&mut self.early, &mut self.driver);
                let mut driver = pin!(async move {
                    match early.take() {
                        Some((output, _)) => Some(output),
                        None => driver.next_event().await,
                    }
                });
                let uploads = &mut self.files.uploading;
                let downloads = &mut self.downloads.running;
                let checking = &mut self.checking;
                let mut live = pin!(self.marmot.next(&mut events));
                // A wait that used up tokio's budget for the task leaves the waits after it none
                // to look with, until the task is polled again: then the next one looks first, so
                // a driver that always has more to read, and gives nothing, holds up no other.
                let mut first = first;
                std::future::poll_fn(|cx| {
                    for wait in (0..WAITS).map(|i| (first + i) % WAITS) {
                        let woke = match wait {
                            0 => tick.as_mut().poll(cx).map(|_| Woke::Tick),
                            1 => retry.as_mut().poll(cx).map(|()| Woke::Retry),
                            2 => driver.as_mut().poll(cx).map(Woke::Driver),
                            // With no upload under way, nothing to wait for here.
                            3 => match uploads.poll_join_next_with_id(cx) {
                                Poll::Ready(Some(done)) => Poll::Ready(Woke::Uploaded(done)),
                                _ => Poll::Pending,
                            },
                            4 => match downloads.poll_join_next_with_id(cx) {
                                Poll::Ready(Some(done)) => Poll::Ready(Woke::Downloaded(done)),
                                _ => Poll::Pending,
                            },
                            5 => live.as_mut().poll(cx).map(Woke::Marmot),
                            _ => match checking.poll_join_next(cx) {
                                Poll::Ready(Some(done)) => Poll::Ready(Woke::Checked(done)),
                                _ => Poll::Pending,
                            },
                        };
                        if woke.is_ready() {
                            return woke;
                        }
                    }
                    if !tokio::task::coop::has_budget_remaining() {
                        first = (first + 1) % WAITS;
                    }
                    Poll::Pending
                })
                .await
            };
            match woke {
                Woke::Tick => {
                    self.settle_overdue().await?;
                    self.heartbeat().await?;
                    self.check_updates().await?;
                    let joined = self.reconcile_invitations().await?;
                    if joined || self.members_again {
                        self.show_rights().await?;
                    }
                    // MDK can store a message with no notice, as one imported: every group is
                    // read from its mark now and then, unless a catch-up waits to list them.
                    if self.listing.is_none() {
                        self.catch_up().await?;
                    }
                }
                Woke::Retry => {
                    self.flush_all().await?;
                    self.read_again().await?;
                    self.retry_invitations().await?;
                }
                Woke::Driver(Some(output)) => {
                    self.take(output).await?;
                    self.settle_overdue().await?;
                }
                Woke::Driver(None) => return Ok(End::Driver),
                Woke::Uploaded(ended) => {
                    let failed = "It could not be uploaded or sent.";
                    if let Some(done) = self.files.ended(ended, failed) {
                        self.file_done(done).await?;
                    }
                }
                Woke::Downloaded(ended) => self.download_done(ended).await?,
                Woke::Marmot(Live::Message(message)) => self.live(message).await?,
                Woke::Marmot(Live::Groups) => {
                    let _ = self.reconcile_reinit()?;
                    self.consider_invitations().await?;
                }
                Woke::Marmot(Live::Other) => {}
                Woke::Marmot(Live::Lagged) => {
                    self.reconcile_invitations().await?;
                    self.show_rights().await?;
                    self.catch_up().await?;
                }
                Woke::Marmot(Live::Closed) => return Ok(End::Mdk),
                Woke::Checked(checked) => self.checked(checked).await?,
            }
        }
    }

    /// Takes a file the agent asked to send. Where it goes, the chat's group and running turn,
    /// is taken now (D-090). It uploads as a task of its own, so the chats go on meanwhile, once
    /// fewer than [`FILES_AT_ONCE`] are uploading; with [`FILES_HELD`] already held, it is refused
    /// as busy (D-145).
    async fn send_file(&mut self, file: SendFile) -> Result<(), Unsaved> {
        let SendFile { id, chat, path } = file;
        if self.files.held() >= FILES_HELD {
            let result = Err(Refusal {
                reason: Reason::Busy,
                detail: Some(
                    "The agent is already sending as many files as it can. Try again once they \
                     are sent."
                        .into(),
                ),
                unanswered: false,
                ended: false,
            });
            return self.file_done(Uploaded { id, chat, result }).await;
        }
        let Some((group, turn)) = self.conversation.file_place(&chat) else {
            let result = Err(Refusal {
                reason: Reason::Invalid,
                detail: Some("The agent named a chat it is not in.".into()),
                unanswered: false,
                ended: false,
            });
            return self.file_done(Uploaded { id, chat, result }).await;
        };
        let folders = self.folders_for(&chat);
        self.files.waiting.push_back(Waiting {
            id,
            chat,
            path,
            group,
            turn,
            folders,
        });
        Ok(())
    }

    /// Starts the uploads of the files waiting, oldest first, while fewer than [`FILES_AT_ONCE`]
    /// are under way, unless the driver has ended or has something for the loop: a driver that
    /// ended, as a connector the core gave up, may still hand over what it read before, a file to
    /// send among it, and how a file went may be what ends it. So an upload starts only once the
    /// driver is waiting for more, and a file the driver asks for after its end is never offered
    /// to MDK (D-145).
    async fn start_uploads(&mut self) {
        if self.files.waiting.is_empty() || self.files.running.len() >= FILES_AT_ONCE {
            return;
        }
        if self.driver_ready().await {
            return;
        }
        while self.files.running.len() < FILES_AT_ONCE {
            let Some(file) = self.files.waiting.pop_front() else {
                return;
            };
            let (marmot, reads) = (self.marmot.clone(), self.files.reads.clone());
            let Waiting {
                id,
                chat,
                path,
                group,
                turn,
                folders,
            } = file;
            let task = (self.files.uploading)
                .spawn(async move { upload(marmot, reads, folders, path, &group, turn).await });
            self.files.running.insert(task.id(), (id, chat));
        }
    }

    /// Ends the downloads and the files the core holds as it stops, or as its driver ends, so none
    /// outlives it (D-145), and gives those the chat is to be told of. A file uploading is stopped,
    /// and the driver hears it failed; MDK may have taken it already, so the chat is told nothing
    /// it may not be true of. One that ended meanwhile is told as it went. One waiting was never
    /// offered to MDK: the chat is told it was not sent. The driver hears of every file, once the
    /// core has closed, also after a save that failed ([`Core::tell_files`]).
    async fn stop_files<S>(&mut self, stop: &mut Stopping<S>) -> Vec<Uploaded>
    where
        S: Future<Output = Instant> + Unpin,
    {
        (stop.within(stop::CORE, "while downloads ended", self.downloads.stop())).await;
        let mut tell = Vec::new();
        for (done, stopped) in self.files.stop(stop).await {
            (self.files.untold).push_back((done.id.clone(), done.result.clone()));
            if !stopped {
                tell.push(done);
            }
        }
        for Waiting { id, chat, .. } in std::mem::take(&mut self.files.waiting) {
            let result = Err(Refusal {
                detail: Some("The agent stopped before it was sent.".into()),
                ..Refusal::new(Reason::Failed)
            });
            (self.files.untold).push_back((id.clone(), result.clone()));
            tell.push(Uploaded { id, chat, result });
        }
        tell
    }

    /// The folders a file from `chat` may come from (D-090): those the settings list, or else the
    /// chat's folder, the one it chose or the harness's own (D-101). A file inside the account
    /// home is refused from a chat's folder as from any other, unless the owner allows it (D-099).
    fn folders_for(&self, chat: &marmot_agent_driver::ChatId) -> Folders {
        if self.config.files_from.is_some() {
            return self.folders.clone();
        }
        match self.conversation.chosen_folder(chat) {
            Some(chosen) => self.folders.others(std::slice::from_ref(&chosen)),
            None => self.folders.clone(),
        }
    }

    /// Tells the chat of a refusal, and then the driver how the file went, also when the notice
    /// cannot be saved. While the core closes, the driver hears of it once everything is closed.
    async fn file_done(&mut self, done: Uploaded) -> Result<(), Unsaved> {
        // Kept first: a stop that comes as the notice goes out leaves it for the driver to hear of.
        (self.files.untold).push_back((done.id.clone(), done.result.clone()));
        let acts = self.file_refused(&done);
        let saved = if acts.is_empty() {
            Ok(())
        } else {
            self.carry_out(acts).await
        };
        if !self.closing {
            self.tell_files().await;
        }
        saved
    }

    /// Queues the notice of a file that was not sent, naming no path (D-090).
    fn file_refused(&mut self, done: &Uploaded) -> Vec<Act> {
        let Err(refusal) = &done.result else {
            return Vec::new();
        };
        // Its kind only: a path or a file name is never logged (D-071).
        eprintln!("marmot-agent: a file was not sent ({:?})", refusal.reason);
        self.conversation.file_refused(&done.chat, refusal)
    }

    /// Tells the driver how each file went that it has not heard of.
    async fn tell_files(&mut self) {
        while let Some((id, result)) = self.files.untold.pop_front() {
            self.driver.file_sent(id, result).await;
        }
    }

    /// Seconds on the core's clock.
    fn clock(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Reconciles pending invitations, updates rights for every group, and catches up when any
    /// invitation was accepted.
    async fn consider_invitations(&mut self) -> Result<(), Unsaved> {
        let joined = self.reconcile_invitations().await?;
        // A group joined, or one whose members changed, is shown its rights before anything
        // stored in it is read (D-175, D-176).
        self.show_rights().await?;
        if joined {
            self.catch_up().await?;
        }
        Ok(())
    }

    /// Tries again each pending invitation whose backoff has elapsed.
    async fn retry_invitations(&mut self) -> Result<(), Unsaved> {
        let now = Instant::now();
        let due = |again: Again| again.at.is_some_and(|at| at <= now);
        if !(self.conversation.each_progress()).any(|(_, chat)| chat.invite.is_some_and(due)) {
            return Ok(());
        }
        if self.reconcile_invitations().await? {
            self.show_rights().await?;
            self.catch_up().await?;
        }
        Ok(())
    }

    /// Accepts an invitation from someone who may add the agent, and declines the rest, skipping
    /// any still waiting to retry after a failed decision. Returns whether any group was joined.
    /// A group the agent has just joined is read from its start: the agent cannot read anything
    /// sent before it joined, so everything stored is for it. The mark that says so is saved
    /// before the agent accepts, so a crash in between never leaves a group accepted with no mark,
    /// which would take what arrived meanwhile as history. A group in which the agent has sent
    /// something already is not new to it: the old connector of an agent that was moved over
    /// answers there before MDK has its yes. What arrived there by the start is history, as in any
    /// group with no mark (D-111). While MDK cannot say whether it has, the invitation waits: once
    /// the agent is in the group, it sends there itself.
    async fn reconcile_invitations(&mut self) -> Result<bool, Unsaved> {
        let now = Instant::now();
        for (_, chat) in self.conversation.each_progress_mut() {
            if let Some(again) = &mut chat.invite
                && again.at.is_some_and(|at| at <= now)
            {
                again.at = None;
            }
        }
        // While MDK cannot list them, all stays as it is, for the next tick.
        let Ok(pending) = self.marmot.invitations() else {
            return Ok(false);
        };
        let listed: HashSet<&GroupKey> = pending.iter().map(|(group, _)| group).collect();
        for (group, chat) in self.conversation.each_progress_mut() {
            chat.invite = chat.invite.filter(|_| listed.contains(group));
        }
        let invitations: Vec<(GroupKey, bool)> = pending
            .into_iter()
            .filter(|(group, _)| {
                let chat = self.conversation.progress(group);
                (chat.and_then(|chat| chat.invite)).is_none_or(|a| a.at.is_none())
            })
            .map(|(group, welcomer)| {
                let allowed = self.may_invite(welcomer.as_ref());
                (group, allowed)
            })
            .collect();
        let accepting: Vec<&GroupKey> = (invitations.iter())
            .filter(|(_, allowed)| *allowed)
            .map(|(group, _)| group)
            .collect();
        let mut unsure = HashSet::new();
        if !accepting.is_empty() {
            for group in accepting {
                match self.marmot.has_sent(group) {
                    Ok(true) => self.note_history_before_joining(group),
                    Ok(false) => {
                        *self.conversation.marks_mut(group) = Marks {
                            read: Some(0),
                            history: None,
                        };
                    }
                    Err(NotNow) => {
                        unsure.insert(group.clone());
                    }
                }
            }
            self.save()?;
        }
        // Counted from here: with very many invitations, what comes before takes long as well.
        let declined_by = Instant::now() + DECLINE_WITHIN;
        let mut joined = false;
        for (group, allowed) in invitations {
            let decided = if allowed {
                // Waited for to its end: MDK would go through with it all the same, and the core
                // would not know.
                !unsure.contains(&group) && self.marmot.decide(&group, true).await
            } else {
                // Given up when the time is over: MDK then lets it be, or goes through with it if
                // it had begun. One that comes too late is not even asked for, as MDK's queue is
                // short.
                let declined = self.marmot.decide(&group, false);
                Instant::now() < declined_by && timeout_at(declined_by, declined).await == Ok(true)
            };
            // A mark left for an invitation not accepted is never read: only accepted groups are.
            if decided {
                self.conversation.progress_mut(&group).invite = None;
                joined |= allowed;
            } else {
                let invite = &mut self.conversation.progress_mut(&group).invite;
                if invite.is_none() {
                    // Neither the group nor MDK's words are printed (D-071).
                    eprintln!(
                        "marmot-agent: an invitation could not be decided; it will be tried again"
                    );
                }
                if let Some(again) = Again::after(invite.as_ref()) {
                    *invite = Some(again);
                }
            }
        }
        // Anybody can invite the agent, as often as they like: a group it declined, or is no longer
        // offered, leaves no entry behind.
        self.conversation.drop_empty_chats();
        Ok(joined)
    }

    /// Hands the conversation who is in each group now, so each chat's session item shows who
    /// may prompt and approve there: sent now to a chat that has none, as one just joined, and
    /// edited where that changed (D-175, D-176). On a start, on a group's change, and on the
    /// tick after MDK could not say, or after the owner changed what each of their chats shows.
    async fn show_rights(&mut self) -> Result<(), Unsaved> {
        let Some(groups) = self.reconcile_reinit()? else {
            self.members_again = true;
            return Ok(());
        };
        self.members_again = false;
        for group in groups {
            match self.marmot.members(&group).await {
                Ok(Some(members)) => {
                    // Whether it is a direct chat decides what its session item offers (D-204):
                    // when MDK cannot say, it is read again on a tick.
                    match self.marmot.two_people(&group) {
                        Ok(two) => self.conversation.members_now(&group, two.as_deref()),
                        Err(NotNow) => self.members_again = true,
                    }
                    let acts = self.conversation.chat_members(&group, members);
                    self.carry_out(acts).await?;
                    self.welcome(&group).await?;
                    self.liveness_start(&group).await?;
                }
                Ok(None) => {}
                Err(NotNow) => self.members_again = true,
            }
        }
        Ok(())
    }

    /// Queues the welcome in `group` if it is the owner's two-person chat with the agent, after
    /// the chat's session item, once (D-192). Each try to send it reads who is in the chat again,
    /// and drops it if the chat is no longer theirs ([`Conversation::members_now`]). The file
    /// that says it was queued is made first: a crash in between loses it rather than sending it
    /// twice, and one that cannot be made sends nothing.
    async fn welcome(&mut self, group: &GroupKey) -> Result<(), Unsaved> {
        if self.welcome.is_none() {
            return Ok(());
        }
        let two = match self.marmot.two_people(group) {
            Ok(two) => two,
            Err(NotNow) => {
                self.members_again = true;
                return Ok(());
            }
        };
        // As before each send: what the chat is sent follows who is in it now (D-136).
        self.conversation.members_now(group, two.as_deref());
        let agent = self.marmot.agent();
        if !crate::activity::owners_chat(agent, &self.config.owner, two.as_deref()) {
            return Ok(());
        }
        let Some(welcome) = self.welcome.take() else {
            return Ok(());
        };
        // Made only where nothing is: another core started on this folder since this one read it
        // may have made it, and that core sends the welcome.
        match welcome.mark() {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(_) => {
                eprintln!("marmot-agent: the welcome is not sent: it could not be noted as sent");
                return Ok(());
            }
        }
        let acts = self.conversation.welcome(group, welcome.text());
        self.carry_out(acts).await
    }

    /// Schedules the first `Running` liveness update for `group` after [`START_GRACE`] if it is
    /// the owner's two-person chat and this core is not already tracking it (D-197). Waiting for
    /// the grace period ensures a harness that fails on every start never announces `Running` and
    /// never floods the owner's chat during a restart loop.
    async fn liveness_start(&mut self, group: &GroupKey) -> Result<(), Unsaved> {
        let known = self.conversation.progress(group);
        if known.is_some_and(|chat| chat.next_heartbeat.is_some()) {
            return Ok(());
        }
        let two = match self.marmot.two_people(group) {
            Ok(two) => two,
            Err(NotNow) => {
                self.members_again = true;
                return Ok(());
            }
        };
        self.conversation.members_now(group, two.as_deref());
        if !crate::activity::owners_chat(self.marmot.agent(), &self.config.owner, two.as_deref()) {
            return Ok(());
        }
        self.conversation.progress_mut(group).next_heartbeat = Some(Instant::now() + START_GRACE);
        Ok(())
    }

    /// Refreshes the liveness status item in each owner two-person chat whose heartbeat interval
    /// has elapsed (D-197).
    async fn heartbeat(&mut self) -> Result<(), Unsaved> {
        let now = Instant::now();
        let due = |at| at <= now;
        for group in (self.conversation).groups_where(|chat| chat.next_heartbeat.is_some_and(due)) {
            self.send_liveness(&group, LivenessStatus::Running, true)
                .await?;
        }
        Ok(())
    }

    /// Verifies `group` is still the owner's two-person chat and queues a liveness status update
    /// there (D-197). Never sends to any other chat, even when `full_activity = "all"`. Only
    /// advances the next heartbeat timer when a fresh `Running` update is actually queued, so a
    /// skipped coalesced heartbeat retries promptly once the pending send drains.
    async fn send_liveness(
        &mut self,
        group: &GroupKey,
        status: LivenessStatus,
        coalesce: bool,
    ) -> Result<(), Unsaved> {
        let two = match self.marmot.two_people(group) {
            Ok(two) => two,
            Err(NotNow) => {
                self.members_again = true;
                return Ok(());
            }
        };
        self.conversation.members_now(group, two.as_deref());
        if !crate::activity::owners_chat(self.marmot.agent(), &self.config.owner, two.as_deref()) {
            self.conversation.progress_mut(group).next_heartbeat = None;
            return Ok(());
        }
        let acts = self
            .conversation
            .liveness(group, status, unix_now(), coalesce);
        let chat = self.conversation.progress_mut(group);
        if status == LivenessStatus::Running {
            if !acts.is_empty() {
                chat.next_heartbeat = Some(Instant::now() + Duration::from_secs(HEARTBEAT_SECS));
            }
        } else {
            chat.next_heartbeat = None;
        }
        self.carry_out(acts).await
    }

    /// Starts the update check when it is due, on the core's tick (D-210). Off, it makes no
    /// request, stops one under way, and takes what an earlier check found off the status notice.
    /// On, it asks only while there is an owner's two-person chat to report in: shortly after
    /// start, past the status notice's start grace, then once a day, and never sooner after the
    /// last time than [`updates::GAP`], across restarts.
    async fn check_updates(&mut self) -> Result<(), Unsaved> {
        if !self.conversation.checks_updates() {
            self.checking.abort_all();
            self.next_check = None;
            self.conversation.forget_releases();
            return self.show_updates().await;
        }
        let tracks_one =
            (self.conversation.each_progress()).any(|(_, chat)| chat.next_heartbeat.is_some());
        if !tracks_one || !self.checking.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let since = unix_now().saturating_sub(self.conversation.checked_at());
        let gap = updates::GAP.saturating_sub(Duration::from_secs(since));
        let due = *(self.next_check).get_or_insert((self.started + updates::FIRST).max(now + gap));
        if due > now {
            return Ok(());
        }
        self.next_check = Some(now + updates::EVERY);
        self.conversation.checking(unix_now());
        self.save()?;
        let (releases, tracks) = (self.releases.clone(), self.conversation.update_tracks());
        self.checking
            .spawn(async move { updates::newest(releases.as_ref(), &tracks).await });
        Ok(())
    }

    /// Takes what an update check found, and edits the status notice where it now shows other
    /// updates (D-210). A check that failed changes nothing, and the next is made a day later.
    async fn checked(&mut self, checked: Checked) -> Result<(), Unsaved> {
        match checked {
            // One that ended as the owner turned the check off, before the tick stopped it.
            Ok(_) if !self.conversation.checks_updates() => Ok(()),
            Ok(Ok(newest)) => {
                self.conversation.found_releases(newest);
                self.save()?;
                self.show_updates().await
            }
            Ok(Err(failed)) => {
                // Its kind only (D-071).
                eprintln!(
                    "marmot-agent: the update check failed ({failed:?}); it is made again in a day"
                );
                Ok(())
            }
            // Stopped, as the check was turned off.
            Err(_) => Ok(()),
        }
    }

    /// Edits the status notice in each owner's two-person chat whose updates are out of date, once
    /// its first version of this run is due: before, a core that fails on every start would edit
    /// it (D-199), and that version shows them anyway.
    async fn show_updates(&mut self) -> Result<(), Unsaved> {
        if self.started.elapsed() < START_GRACE {
            return Ok(());
        }
        for group in (self.conversation).groups_where(|chat| chat.next_heartbeat.is_some()) {
            if self.conversation.status_out_of_date(&group) {
                self.send_liveness(&group, LivenessStatus::Running, false)
                    .await?;
            }
        }
        Ok(())
    }

    /// Checks every known group no longer listed as accepted against MDK's `ReInit` lineage head
    /// and migrates any predecessor group id to its successor. Returns the groups it went by when
    /// every candidate could be checked, or `None` if listing groups or any lookup returned
    /// [`NotNow`]. A caller that does something for each group goes by the same ones: a group
    /// listed only since may be the successor of one that was still accepted here.
    fn reconcile_reinit(&mut self) -> Result<Option<Vec<GroupKey>>, Unsaved> {
        let Ok(groups) = self.marmot.groups() else {
            return Ok(None);
        };
        let accepted: HashSet<&GroupKey> = groups.iter().collect();

        let mut complete = true;
        let mut migrated = false;
        for old in self.conversation.known_groups() {
            if accepted.contains(&old) {
                continue;
            }
            match self.marmot.lineage_head(&old) {
                Ok(Some(new)) if new != old => {
                    self.rebind_group(&old, &new);
                    migrated = true;
                }
                Ok(_) => {}
                Err(NotNow) => complete = false,
            }
        }
        if migrated {
            self.save()?;
        }
        Ok(complete.then_some(groups))
    }

    /// Moves all core and conversation state from `old` to `new` after a `ReInit` ciphersuite
    /// upgrade. The caller saves it.
    fn rebind_group(&mut self, old: &GroupKey, new: &GroupKey) {
        if old == new {
            return;
        }
        // MDK may have taken the chat's next send in the old group with the core not told yet. It is
        // noted first, so the item is not taken for one that is still to come in the new group.
        if let Some((token, what)) = self.conversation.next_send(old)
            && let Ok(Outcome::Went(event)) = self.marmot.outcome(new, &token)
        {
            self.went(old, &what, event);
        }
        self.files.rebind(old, new);
        self.downloads.rebind(old, new);
        self.conversation.move_chat(old, new);
        // What is queued now goes in the loop's next turn, whatever either group waited for.
        let queued = self.conversation.next_send(new).is_some();
        self.conversation.progress_mut(new).retry =
            queued.then(|| (Instant::now(), Duration::ZERO));
    }

    /// Reads what was stored for each group after its mark: what arrived while the core was down,
    /// while it fell behind, or with no notice. A group with no mark starts where
    /// [`Core::start_of`] says. A group waiting to be read again is left to its time. When MDK
    /// cannot list the groups, the whole catch-up is tried again later: a failed list is not an
    /// account with no groups.
    async fn catch_up(&mut self) -> Result<(), Unsaved> {
        if self.conversation.saved().first_start().is_some() {
            // MDK could not say yet which groups there are, or which it replaced.
            self.note_history()?;
        } else {
            let _ = self.reconcile_reinit()?;
        }
        let groups = match self.marmot.groups() {
            Ok(groups) => groups,
            Err(NotNow) => {
                if self.listing.is_none() {
                    eprintln!("marmot-agent: the groups could not be listed; they will be again");
                }
                if let Some(again) = Again::after(self.listing.as_ref()) {
                    self.listing = Some(again);
                }
                return Ok(());
            }
        };
        self.listing = None;
        for group in groups {
            if !self.waits(&group) {
                self.catch_up_group(group).await?;
            }
        }
        Ok(())
    }

    /// Whether a group waits to be read again.
    fn waits(&self, group: &GroupKey) -> bool {
        let known = self.conversation.progress(group);
        (known.and_then(|chat| chat.unread)).is_some_and(|again| again.at.is_some())
    }

    /// Reads again what is due: the catch-up MDK could not list the groups for, or else each
    /// group with more to read, then each group MDK could not read, from its mark, in order. Each
    /// group is read once in a turn.
    async fn read_again(&mut self) -> Result<(), Unsaved> {
        let now = Instant::now();
        let due = |again: &Again| again.at.is_some_and(|at| at <= now);
        let unread = |chat: &Progress| chat.unread.as_ref().is_some_and(due);
        let groups = self.conversation.groups_where(unread);
        if let Some(listing) = self.listing.as_mut().filter(|a| due(a)) {
            listing.at = None;
            // It reads each group with more to read too, which reads on in the next turn (#106).
            self.catch_up().await?;
        } else {
            // A group that waits is read at its time, as one of `groups` if that is now.
            let behind = self.conversation.groups_where(|chat| chat.behind);
            for (_, chat) in self.conversation.each_progress_mut() {
                chat.behind = false;
            }
            for group in behind {
                if !self.waits(&group) {
                    self.catch_up_group(group).await?;
                }
            }
        }
        for group in groups {
            if let Some(again) = &mut self.conversation.progress_mut(&group).unread {
                again.at = None;
            }
            self.catch_up_group(group).await?;
        }
        Ok(())
    }

    /// Reads on in one group from its mark, in storage order: one page of what was stored after
    /// it, of which at most [`READS`] messages are handed on, each once, the mark moving past
    /// each, and past what the core does not read, such as the agent's own messages. When more
    /// is left, the group is read on from its mark in the next turn of the core's loop
    /// ([`Progress::behind`]). When MDK cannot be read, or a message in it cannot, the group waits
    /// to be read again from its mark; when it was read, it waits no more. A group with no mark
    /// starts where [`Core::start_of`] says. When the driver has given something meanwhile, the
    /// group is read on from its mark after the loop has taken it in its turn, but each read
    /// reads one message at least, so neither waits behind the other for long; once the driver
    /// has ended, nothing more is read, and the next driver reads on from the mark (D-139). A
    /// driver that ended after the look refuses that message's prompt as one that has ended: it
    /// was never given, and the mark stays before it (D-180). What waits to be handed over in the
    /// group goes first, and while it waits nothing more is read there ([`Core::hand_on`]).
    async fn catch_up_group(&mut self, mut group: GroupKey) -> Result<(), Unsaved> {
        self.conversation.progress_mut(&group).behind = false;
        // Resolve the requested group to its ReInit lineage head before reading so a queued
        // predecessor notification or retry never reads successor rows under the old group id and
        // advances the mark past undelivered messages.
        match self.marmot.lineage_head(&group) {
            Ok(Some(head)) if head != group => {
                self.rebind_group(&group, &head);
                self.save()?;
                group = head;
                self.conversation.progress_mut(&group).behind = false;
            }
            Ok(_) => {}
            Err(NotNow) => {
                self.read_later(&group);
                return Ok(());
            }
        }
        let Some(waited) = self.hand_on(&group).await? else {
            return Ok(());
        };
        // The next driver reads on from the mark (D-139).
        if self.gone {
            return Ok(());
        }
        let mark = match self.mark(&group) {
            Some(mark) => mark,
            None => {
                // Before treating a group with no read mark as brand new, check whether MDK
                // replaced one of our known groups with it via ReInit (e.g. a classical-to-PQ
                // upgrade): MDK stitches predecessor messages into the successor's timeline, so
                // starting fresh would replay prompts and drop the chat's session.
                let complete = self.reconcile_reinit()?.is_some();
                if let Some(mark) = self.mark(&group) {
                    mark
                } else if !complete {
                    self.read_later(&group);
                    return Ok(());
                } else {
                    match self.start_of(&group).await? {
                        Some(start) => start,
                        None => return Ok(()),
                    }
                }
            }
        };
        let Ok(mut page) = self.marmot.stored(&group, mark, PAGE) else {
            self.read_later(&group);
            return Ok(());
        };
        // MDK stitches predecessor rows into the successor's page while keeping each row's
        // original `group_id_hex`. Rewrite rows whose lineage head is `group` so they are handled
        // under the canonical successor id; if a row belongs to a newer successor (ReInit finished
        // between `lineage_head` and `stored`), defer without advancing `self.read`.
        for message in &mut page.messages {
            if message.group == group {
                continue;
            }
            match self.marmot.lineage_head(&message.group) {
                Ok(Some(head)) if head == group => {
                    message.group = group.clone();
                }
                Ok(Some(head)) => {
                    let _ = self.reconcile_reinit()?;
                    self.conversation.progress_mut(&head).behind = true;
                    return Ok(());
                }
                Ok(None) | Err(NotNow) => {
                    self.read_later(&group);
                    return Ok(());
                }
            }
        }
        let Some(last) = page.last else {
            self.read_through(&group);
            return Ok(());
        };
        for (handed, message) in (waited..).zip(page.messages) {
            // A driver that has ended is handed nothing more, and no mark moves past what it was
            // never given: the core ends, and the next driver is given it, once (D-139). What it
            // gave meanwhile is taken in its turn of the loop, and this group's turn comes after,
            // once one message is read: a driver that always has more does not hold it up (#167).
            if handed >= READS || (self.driver_ready().await && (handed > 0 || self.ended)) {
                // The rest of the page is read again from the mark next turn.
                self.read_through(&group);
                self.conversation.progress_mut(&group).behind = true;
                return Ok(());
            }
            if !self.handle(message).await? || self.gone {
                return Ok(());
            }
        }
        // Past the rows the core does not read too, so the next page starts after them. Not
        // saved now: read again after a crash, they are passed again.
        let read = &mut self.conversation.marks_mut(&group).read;
        *read = (*read).max(Some(last));
        self.read_through(&group);
        if page.more {
            self.conversation.progress_mut(&group).behind = true;
        }
        Ok(())
    }

    /// Whether the driver has something for the loop, an output or its end, looked at without
    /// waiting: its next event is asked for and dropped as soon as it is not ready, which the
    /// trait allows (D-058). One output given meanwhile is kept for the loop, which takes it in
    /// the driver's turn, and no more is asked for until it has. A connector whose connection
    /// went, or that the core gave up, has ended once its socket says so.
    async fn driver_ready(&mut self) -> bool {
        if self.ended || self.early.is_some() {
            return true;
        }
        let polled = {
            let mut next = pin!(self.driver.next_event());
            std::future::poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await
        };
        match polled {
            Poll::Ready(Some(output)) => self.early = Some((output, self.arrival())),
            Poll::Ready(None) => self.ended = true,
            Poll::Pending => return false,
        }
        true
    }

    /// When the output the driver handed over last reached it, in seconds on the core's clock:
    /// when the driver says, or else now ([`Driver::arrived`]).
    fn arrival(&self) -> u64 {
        match self.driver.arrived() {
            Some(at) => Instant::from_std(at)
                .saturating_duration_since(self.started)
                .as_secs(),
            None => self.clock(),
        }
    }

    /// An output the driver handed over: an event, a file to send, or a chat it has got ready.
    async fn take(&mut self, output: Output) -> Result<(), Unsaved> {
        match output {
            Output::Event(emitted) => {
                let acts = self.conversation.emitted(emitted);
                self.carry_out(acts).await
            }
            Output::SendFile(file) => self.send_file(file).await,
            // As the core ends, what waits is left to the next one.
            Output::AskAgain(chat) => match self.conversation.group_of(&chat.0) {
                Some(group) if !self.closing => self.catch_up_group(group).await,
                _ => Ok(()),
            },
        }
    }

    /// The `no_effect` net (D-087): settles each control the driver took whose effect has not
    /// shown by its deadline, once the core has read every output that reached the driver by
    /// then. The core may have been busy past a deadline, as when it waited on the driver to take
    /// a slow request, while the effect was handed over in time: settled first, that would be
    /// untrue (S1). The driver hands its outputs over in the order they reached it, so the next
    /// one, which the core takes to look at if it is ready, is the oldest not read: a control
    /// whose deadline came before it reached the driver is settled now, and the rest wait while
    /// the core reads on, one output at a time in the driver's turn, looking again after each.
    /// What reaches the driver after a deadline does not hold it up, so a driver that is never
    /// idle holds up no deadline (L1). Tokio's budget for a task can make a channel or a socket
    /// with something ready look empty once the core has done a lot in one go: a look cut short
    /// by it cannot tell, and settles nothing, until the next tick or output looks again.
    async fn settle_overdue(&mut self) -> Result<(), Unsaved> {
        let now = self.clock();
        if !self.conversation.is_overdue(now) {
            return Ok(());
        }
        if !self.driver_ready().await && !tokio::task::coop::has_budget_remaining() {
            return Ok(());
        }
        let by = match &self.early {
            Some((_, arrived)) => now.min(arrived.saturating_sub(1)),
            None => now,
        };
        loop {
            let acts = self.conversation.overdue(by);
            if acts.is_empty() {
                return Ok(());
            }
            self.carry_out(acts).await?;
        }
    }

    /// Where a group with no mark starts, saved with the mark: what arrived by the time the core
    /// subscribed ([`Core::note_history`]) is its history, marked read, and the group starts just
    /// before the first message that arrived after, so neither is its history read as prompts nor
    /// is anything new skipped (L3). Any peer whose valid session item sits in that history is
    /// recorded as an agent with the mark (D-175). MDK gives that time in whole seconds, so a
    /// message that arrived in the second the core subscribed is history too. Which messages are
    /// history is never told by where MDK says the group ends, nor by which message is heard
    /// first: MDK stores a message some time after it arrived, and announces a sync's messages
    /// only once it has stored them all. `None` when MDK could not be read: the group waits to be
    /// read again.
    async fn start_of(&mut self, group: &GroupKey) -> Result<Option<i64>, Unsaved> {
        let since = self.history_until(group);
        let (mut after, mut start, mut agents) = (i64::MIN, None, Vec::new());
        loop {
            // A long history is read a page at a time: a stop is looked at between two.
            tokio::task::yield_now().await;
            let Ok(page) = self.marmot.stored(group, after, PAGE) else {
                self.read_later(group);
                return Ok(None);
            };
            let split = page.messages.iter().position(|m| m.received_at > since);
            let history = match split {
                Some(pos) => &page.messages[..pos],
                None => &page.messages,
            };
            for message in history {
                if carrier::is_session_item(message.kind, &message.tags) {
                    agents.push(message.sender.clone());
                }
            }
            if let Some(pos) = split {
                start = page.messages[pos].order.map(|order| order - 1);
                break;
            }
            let Some(last) = page.last else { break };
            (after, start) = (last, Some(last));
            if !page.more {
                break;
            }
        }
        let start = start.unwrap_or(0);
        // Where it starts is kept, and what is its history, so its first new message is read
        // there after a crash, and its history is never read as prompts.
        for member in agents {
            self.conversation.agent_seen(group, &member);
        }
        *self.conversation.marks_mut(group) = Marks {
            read: Some(start),
            history: Some(since),
        };
        self.save()?;
        Ok(Some(start))
    }

    /// A group was read through: unless it waits again, it no longer waits at all.
    fn read_through(&mut self, group: &GroupKey) {
        if !self.waits(group) {
            self.conversation.progress_mut(group).unread = None;
        }
    }

    /// A message heard live wakes its group's reader, which reads the group from its mark: the
    /// notice moves no mark, so a message announced again, or before one stored earlier, is
    /// read in its place and once. A group with no mark is read from storage too, where its
    /// history is told apart from what is new whatever order MDK announces messages in
    /// ([`Core::start_of`]): a message that arrived by the time the core subscribed starts no
    /// read. A group that waits to be read again is read at its time.
    async fn live(&mut self, message: Message) -> Result<(), Unsaved> {
        #[cfg(feature = "sim-bugs")]
        if self.bug_marks_from_live(&message.group) {
            return self.bug_mark_from_live(message).await;
        }
        let group = message.group;
        if self.waits(&group) {
            return Ok(());
        }
        if self.mark(&group).is_none() && message.received_at <= self.history_until(&group) {
            return Ok(());
        }
        self.catch_up_group(group).await
    }

    /// Hands one stored message of a group with a mark to the conversation, once. What the
    /// conversation makes of it, such as a request pending for the driver or a refusal queued, is
    /// saved in one write with the mark that says it was read, before anything reaches the
    /// driver: a crash before that write leaves the message to be read again, and one after it
    /// leaves the request to be settled (D-037, D-070). A mark that cannot be saved stops the
    /// core before the message reaches the driver. A message MDK cannot read for a moment is not
    /// marked read, and neither is anything after it in its group: the group is read again from
    /// its mark later (S10, L3). In a group the core had no mark for, a message that arrived by
    /// the time the core subscribed is history, even one stored after a message that arrived
    /// later: it is marked read and never handed on (L3), except that a valid session item still
    /// records its sender as an agent (D-175). A message that becomes a prompt waits first, for
    /// its files or for the driver ([`Held`]). A control stays unread until the driver is ready for
    /// it, and a Stop until there is a turn to stop, when one is about to start (D-244). Whether the
    /// group can be read on.
    async fn handle(&mut self, message: Message) -> Result<bool, Unsaved> {
        // Before anything is made of the message, a stop is looked at: what is not read by then
        // waits for the next start.
        tokio::task::yield_now().await;
        let group = message.group.clone();
        let (Some(read), Some(order)) = (self.mark(&group), message.order) else {
            return Ok(true);
        };
        if order <= read {
            return Ok(true);
        }
        let history = self.conversation.marks(&group).history;
        if history.is_some_and(|since| message.received_at <= since) {
            if carrier::is_session_item(message.kind, &message.tags) {
                self.conversation.agent_seen(&group, &message.sender);
            }
            self.conversation.marks_mut(&group).read = Some(order);
            self.save()?;
            return Ok(true);
        }
        let event = message.event.clone();
        let mut acts = match self.marmot.incoming(message).await {
            Ok(Some(Incoming::Heard(heard))) => self.conversation.heard(heard),
            Ok(Some(Incoming::Asked(asked))) => {
                let control = self.conversation.control_for(&asked);
                if self.conversation.stop_is_early(&asked)
                    || control.is_some_and(|chat| !self.driver.ready(Next::Control(&chat)))
                {
                    return Ok(false);
                }
                let chosen = self.conversation.update_check_chosen();
                // When MDK's answer to a send was lost, the chat can show an item that the core does
                // not know. Before a request that may name it is refused, MDK is asked what became
                // of that send (S16).
                if let Some(token) = self.conversation.may_name(&asked)
                    && let Ok(Outcome::Went(event) | Outcome::Queued(event)) =
                        self.marmot.outcome(&group, &token)
                {
                    self.conversation.took(&token.send, event);
                }
                let acts = self.conversation.asked(asked);
                // Each of the owner's two-person chats shows it, not this one alone (D-210).
                if self.conversation.update_check_chosen() != chosen {
                    self.members_again = true;
                }
                // A check the owner just turned off stops now, before the `set` is settled, so no
                // page of it is asked for after (D-210).
                if !self.conversation.checks_updates() {
                    self.checking.abort_all();
                    self.next_check = None;
                }
                acts
            }
            Ok(Some(Incoming::SessionItem(member))) => {
                self.conversation.agent_seen(&group, &member);
                Vec::new()
            }
            Ok(Some(Incoming::Reacted(author, reaction))) => {
                self.conversation.reacted(&group, &author, reaction);
                Vec::new()
            }
            Ok(None) => Vec::new(),
            Err(NotNow) => {
                self.read_later(&group);
                return Ok(false);
            }
        };
        let (prompt, files) = match acts.pop() {
            Some(Act::Prompt(prompt)) => (prompt, Vec::new()),
            Some(Act::PromptWithFiles { prompt, files, .. }) => (prompt, files),
            last => {
                acts.extend(last);
                self.conversation.marks_mut(&group).read = Some(order);
                // Saved before the first act, or at the end when there is none.
                self.carry_out(acts).await?;
                // The owner's second Stop is not to wait for its effect (D-247).
                self.settle_overdue().await?;
                return Ok(true);
            }
        };
        self.conversation.progress_mut(&group).held.push(Held {
            order,
            event: event.clone(),
            prompt,
            fetching: !files.is_empty(),
            failure: None,
        });
        if !files.is_empty() {
            (self.downloads.waiting).push_back(WaitingDownload {
                group: group.clone(),
                event,
                files,
            });
            self.start_downloads();
        }
        Ok(self.hand_on(&group).await?.is_some())
    }

    /// Hands over the prompts that wait in a group, oldest first, each once its files are there and
    /// the driver is ready for it (D-197, D-244). How many it handed over; `None` when one still
    /// waits, or goes to the next driver: nothing after it may be read.
    ///
    /// The mark moves past the message, and is saved, before the driver gets the prompt, so a
    /// crash or a save that fails never delivers one twice (D-037, S4). It goes back only when the
    /// driver had ended and was never given it (D-139, D-180).
    async fn hand_on(&mut self, group: &GroupKey) -> Result<Option<usize>, Unsaved> {
        let mut handed = 0;
        loop {
            let waits = (self.conversation.progress(group)).and_then(|chat| chat.held.first());
            let Some(held) = waits.cloned() else {
                return Ok(Some(handed));
            };
            let mut prompt = self.conversation.prompt_now(group, &held.prompt);
            prompt.owners_chat = self.is_owners(group, &prompt);
            // Nothing of the message could be passed on: only its sender is told.
            let empty = prompt.attachments.is_empty() && prompt.text.trim().is_empty();
            let nothing = held.failure.is_some() && empty;
            if held.fetching || !(nothing || self.driver.ready(Next::Prompt(&prompt))) {
                return Ok(None);
            }
            let reactions = if nothing {
                Vec::new()
            } else {
                self.bring_reactions(group, &mut prompt)
            };
            let marks = self.conversation.marks_mut(group);
            let before = marks.read;
            marks.read = before.max(Some(held.order));
            self.save()?;
            let mut result = None;
            if !nothing {
                result = Some(self.driver.prompt(prompt.clone()).await);
            }
            if matches!(&result, Some(Err(refusal)) if refusal.ended) {
                self.gone = true;
                if before < Some(held.order) {
                    self.conversation.marks_mut(group).read = before;
                    self.conversation.hold_reactions(group, reactions);
                    self.save()?;
                    return Ok(None);
                }
                // The mark was past it already, as its chat moved to a group that was read further:
                // no other driver is given it, so its sender is told.
                result = Some(Err(Refusal::new(Reason::Failed)));
            }
            let mut acts = Vec::new();
            if let Some(detail) = held.failure {
                let (chat, about) = (&prompt.chat, Some(held.event));
                acts.push((self.conversation).attachment_notice(group, chat, about, detail));
            }
            if let Some(result) = result {
                acts.extend(self.conversation.prompted(&prompt, result));
            }
            self.conversation.progress_mut(group).held.remove(0);
            handed += 1;
            self.carry_out(acts).await?;
        }
    }

    /// Puts into `prompt`, which goes to the driver now, what was reacted to the agent's words in
    /// `group` since the last one, as the chat shows it now. What was held of it comes back: it is
    /// held no longer, and shares the prompt's fate (D-237). A slash command goes as typed (D-031),
    /// and a prompt goes without when MDK cannot be read for a moment: then all of it waits for the
    /// next.
    fn bring_reactions(&mut self, group: &GroupKey, prompt: &mut Prompt) -> Vec<HeldReaction> {
        let held = self.conversation.reactions(group);
        if held.is_empty() || prompt.text.starts_with('/') {
            return Vec::new();
        }
        match self.marmot.reactions(group, held) {
            Ok(shown) => (self.conversation).pass_on_reactions(group, shown, prompt),
            Err(NotNow) => Vec::new(),
        }
    }

    /// Whether the owner wrote `prompt` in their own two-person chat with the agent: as the chat is
    /// now, since somebody may have joined it, or left it, while the prompt waited, and no while
    /// MDK cannot say who is in it (D-222, D-224).
    fn is_owners(&self, group: &GroupKey, prompt: &Prompt) -> bool {
        let two = self.marmot.two_people(group).ok().flatten();
        self.conversation.is_owner(&prompt.sender.id)
            && crate::activity::owners_chat(self.marmot.agent(), &self.config.owner, two.as_deref())
    }

    /// MDK could not read the group for a moment: it is read again from its mark later, longer
    /// after each time it fails again, up to [`SEND_WAIT_MAX`]. It is never given up, since a
    /// message is never skipped; a group MDK no longer has is not read at all.
    fn read_later(&mut self, group: &GroupKey) {
        let unread = &mut self.conversation.progress_mut(group).unread;
        if unread.is_none() {
            // Neither the group nor MDK's words are printed (D-071).
            eprintln!("marmot-agent: a message could not be read; it will be read again");
        }
        if let Some(again) = Again::after(unread.as_ref()) {
            *unread = Some(again);
        }
    }

    /// Carries out acts one at a time, and those that follow from each. The conversation is
    /// saved before each act, so what led to it is on disk first, as a request that is pending
    /// before the driver gets it (D-070). [`Core::flush`] does it for a send. It is saved again at
    /// the end.
    async fn carry_out(&mut self, acts: Vec<Act>) -> Result<(), Unsaved> {
        let mut queue: VecDeque<Act> = acts.into();
        while let Some(act) = queue.pop_front() {
            if !matches!(act, Act::Send { .. }) {
                self.save()?;
            }
            let next = self.carry_out_one(act).await?;
            queue.extend(next);
        }
        self.save()
    }

    async fn carry_out_one(&mut self, act: Act) -> Result<Vec<Act>, Unsaved> {
        Ok(match act {
            // [`Core::handle`] keeps a prompt until it can be handed over.
            Act::Prompt(_) | Act::PromptWithFiles { .. } => Vec::new(),
            Act::Answer(answer) => {
                let request = answer.request.clone();
                let result = self.driver.answer(answer).await;
                self.conversation.requested(&request, result, self.clock())
            }
            Act::Control(control) => {
                let request = control.request.clone();
                let new_session = match &control.action {
                    Action::NewSession { chat, .. } => Some(chat.id.clone()),
                    _ => None,
                };
                let result = self.driver.control(control).await;
                // A chat's files go when it starts a new session (D-197). One the driver refused,
                // as during a turn, starts none: the turn goes on, and may have yet to read them.
                if let Some(chat) = new_session
                    && result.is_ok()
                {
                    self.inbox.clear_chat(&chat);
                }
                self.conversation.requested(&request, result, self.clock())
            }
            // The loop takes what the driver still has, and then its end.
            Act::GiveUp => {
                eprintln!(
                    "marmot-agent: a turn did not stop, so the owner had the harness restarted"
                );
                self.driver.restart();
                self.gone = true;
                Vec::new()
            }
            // Sent once everything is closed and saved.
            Act::Send { .. } if self.closing => Vec::new(),
            Act::Send { group } => {
                self.flush(&group).await?;
                Vec::new()
            }
        })
    }

    /// Starts background inbound attachment downloads for waiting groups, up to
    /// [`DOWNLOADS_AT_ONCE`] concurrently. Each task enforces per-file and cumulative message byte
    /// budgets as each download returns so oversized batches are dropped immediately.
    fn start_downloads(&mut self) {
        while self.downloads.running.len() < DOWNLOADS_AT_ONCE {
            let Some(waiting) = self.downloads.waiting.pop_front() else {
                break;
            };
            let WaitingDownload {
                group,
                event,
                files,
            } = waiting;
            let marmot = self.marmot.clone();
            let allow_loopback = self.config.allow_loopback_relays;
            let message = (group.clone(), event);
            let handle = self.downloads.running.spawn(async move {
                let mut downloaded = Vec::with_capacity(files.len());
                let mut retained: usize = 0;
                for file in files {
                    let res = match tokio::time::timeout(
                        DOWNLOAD_TIMEOUT,
                        marmot.download_media(&group, &file, allow_loopback),
                    )
                    .await
                    {
                        Ok(Ok(bytes)) => {
                            if bytes.len() > MAX_INBOUND_FILE
                                || retained.saturating_add(bytes.len()) > MAX_INBOUND_MESSAGE
                            {
                                drop(bytes);
                                Err(MediaDownloadFailed::TooLarge)
                            } else {
                                retained = retained.saturating_add(bytes.len());
                                Ok(bytes)
                            }
                        }
                        Ok(Err(err)) => Err(err),
                        Err(_) => Err(MediaDownloadFailed::Failed),
                    };
                    downloaded.push((file, res));
                }
                downloaded
            });
            self.downloads.active.insert(handle.id(), message);
        }
    }

    /// Stages the attachments downloaded for one message, so its prompt waits only for the driver
    /// now, and reads on in its group, which hands the prompt over first ([`Core::hand_on`]).
    async fn download_done(&mut self, ended: DownloadEnded) -> Result<(), Unsaved> {
        let (task, files) = match ended {
            Ok((task, files)) => (task, Ok(files)),
            Err(failed) => (failed.id(), Err(failed)),
        };
        let message = self.downloads.active.remove(&task);
        self.start_downloads();
        let Some((group, event)) = message else {
            return Ok(());
        };
        let held = &mut self.conversation.progress_mut(&group).held;
        let Some(held) = held.iter_mut().find(|held| held.event == event) else {
            return Ok(());
        };
        held.fetching = false;
        let not_downloaded =
            "An attachment could not be downloaded and was not passed to the agent.";
        let too_large = "An attachment was too large to pass to the agent (64 MiB limit).";
        if files.is_err() {
            held.failure = Some(not_downloaded);
        }
        for (file, result) in files.into_iter().flatten() {
            let why = match result {
                Ok(bytes) => {
                    let staged = (self.inbox).stage(
                        &held.prompt.chat.id,
                        &file.name,
                        &file.media_type,
                        &bytes,
                    );
                    match staged {
                        Ok(attachment) => {
                            held.prompt.attachments.push(attachment);
                            continue;
                        }
                        Err(StageError::TooLarge) => too_large,
                        Err(StageError::InHome | StageError::Io) => {
                            "An attachment could not be staged for the agent."
                        }
                    }
                }
                Err(MediaDownloadFailed::TooLarge) => too_large,
                Err(MediaDownloadFailed::Invalid) => {
                    "An attachment could not be read and was not passed to the agent."
                }
                Err(MediaDownloadFailed::Failed) => not_downloaded,
            };
            held.failure.get_or_insert(why);
        }
        self.catch_up_group(group).await
    }

    /// Sends what is queued for every group whose turn to try has come. A group with nothing queued
    /// waits for no try any more: what it waited with can have been dropped since, as when someone
    /// joined the chat, and the loop would wake for that try without end.
    async fn flush_all(&mut self) -> Result<(), Unsaved> {
        let groups = self.conversation.queued_groups();
        for (group, chat) in self.conversation.each_progress_mut() {
            if !groups.contains(group) {
                (chat.retry, chat.queued) = (None, false);
            }
        }
        for group in groups {
            self.flush(&group).await?;
        }
        self.save()
    }

    /// Sends what is queued for a group, oldest first, a few in each turn of the loop so other work
    /// and other groups go on between. Each send is handed to MDK under its token, which MDK keeps:
    /// a send tried again under it, after an answer that was lost or a restart, gives back the event
    /// it made, so nothing goes out twice (S3). So one save is enough, directly before MDK gets it:
    /// the send is on disk then, marked as handed over, with its version, its token and what it
    /// settles. What came of it is saved with the next one, or else by the caller, before it waits
    /// for anything. A send MDK is busy for, or whose outcome is not known, stays queued, and the
    /// group waits, longer each time, before it is tried again under the same token; the other
    /// groups go on meanwhile. A send MDK took and dropped before it went out sent nothing, and
    /// is tried again under a new token, up to [`REJECTED_TRIES`] times. A send MDK refuses, or
    /// one given up after those tries, is handed to the conversation, which drops it with a
    /// notice, closing an item whose closing version it was and settling in its place what a
    /// notice settled, or sends an edit whose message is gone as a new message. A send is
    /// otherwise never given up while the core runs, so a later version never goes out as if it
    /// were new, and one still queued when the core stops goes out when it starts again (S1, S3).
    /// The first event of a session item waits until [`SESSIONS_APART`] after the last one's, and
    /// what is queued behind it waits with it (S17).
    async fn flush(&mut self, group: &GroupKey) -> Result<(), Unsaved> {
        let retry = (self.conversation.progress(group)).and_then(|chat| chat.retry);
        if retry.is_some_and(|(at, _)| at > Instant::now()) {
            return Ok(());
        }
        loop {
            // Who is in the group is read before each send, each try again included: what the
            // group is sent follows who is in it now, not when the send was queued (D-136).
            match self.marmot.two_people(group) {
                Ok(two) => self.conversation.members_now(group, two.as_deref()),
                Err(NotNow) => {
                    self.wait_longer(group);
                    return Ok(());
                }
            }
            let Some((token, what)) = self.conversation.next_send(group) else {
                break;
            };
            // A send MDK was handed otherwise than the chat is sent now: the agent's full
            // activity, or an item with its native message or without (D-136). It is never
            // handed to MDK again: MDK takes a token it has let go of as a new send, and would
            // post it to the chat as it is now (#194). MDK is asked what became of it, and it
            // goes on as MDK has it. One MDK no longer knows may have gone out, and the chat is
            // told so (D-109, #182). One MDK never took is held back now if it is the full
            // activity, and else goes as the chat is sent now. Held back as if it had never gone,
            // it would settle its requests twice; tried again as the chat is sent now, MDK would
            // refuse its token as bound to another send (ActivityHoldBack.tla).
            if self.conversation.handed_otherwise(&token.send) {
                match self.marmot.outcome(group, &token) {
                    Ok(Outcome::Went(event)) => {
                        self.went(group, &what, event);
                        continue;
                    }
                    // MDK names the event while it keeps the send: kept, should MDK later let go
                    // of the token, the send is known to have been taken (#203).
                    Ok(Outcome::Queued(event)) => {
                        self.conversation.took(&token.send, event);
                        self.wait_queued(group);
                        return Ok(());
                    }
                    Ok(Outcome::Dropped) => {
                        if self.dropped_try(group, &token.send) {
                            continue;
                        }
                        return Ok(());
                    }
                    // A send whose event the core saved was taken by MDK: MDK having no record of
                    // its token means it let go of it since, as under a disappearing time made
                    // longer after, and it may have gone out (D-109).
                    Ok(Outcome::NotTaken) if self.conversation.event_of(&token.send).is_some() => {
                        self.forgotten(&token.send);
                        continue;
                    }
                    Ok(Outcome::NotTaken) => {
                        self.conversation.not_kept(&token.send);
                        continue;
                    }
                    Ok(Outcome::Forgotten) => {
                        self.forgotten(&token.send);
                        continue;
                    }
                    Err(NotNow) => {
                        self.wait_longer(group);
                        return Ok(());
                    }
                }
            }
            let chat = self.conversation.progress_mut(group);
            if what.begins_session()
                && let Some(at) = chat.session_at.map(|at| at + SESSIONS_APART)
                && at > Instant::now()
            {
                // Nothing failed, so the wait after the next failure is as short as any first one.
                chat.retry = Some((at, Duration::ZERO));
                return Ok(());
            }
            if self.bounded && chat.drained >= DRAIN {
                // More is queued: come back to it in the loop's next turn, after other work.
                let wait = chat.retry.map_or(Duration::ZERO, |(_, w)| w);
                chat.retry = Some((Instant::now(), wait));
                return Ok(());
            }
            chat.drained += 1;
            // Saved before MDK has it, so the token MDK keeps it under is on disk first.
            self.conversation.attempting(&token.send, unix_now());
            if !self.bug_save_after_send() {
                self.save()?;
            }
            match self.marmot.send(group, &what, &token).await {
                Ok(event) => self.went(group, &what, event),
                Err(failed) => match self.bug_new_token(&token.send, failed) {
                    SendFailed::Refused { gone } => self.give_up(&token.send, gone),
                    // Tried again as a new first event or message.
                    SendFailed::FirstGone => self.conversation.first_gone(&token.send),
                    // Tried again in the main chat.
                    SendFailed::ThreadGone => self.conversation.thread_gone(&token.send),
                    SendFailed::Forgotten => self.forgotten(&token.send),
                    SendFailed::Rejected => {
                        if self.dropped_try(group, &token.send) {
                            continue;
                        }
                        return Ok(());
                    }
                    // MDK has it queued: asked after again soon, under the same token, and the
                    // core goes on meanwhile. The event MDK named is kept, should the send be
                    // asked after without being handed to MDK again.
                    SendFailed::Pending(event) => {
                        self.conversation.took(&token.send, event);
                        self.wait_queued(group);
                        return Ok(());
                    }
                    failed @ (SendFailed::Busy | SendFailed::Unknown) => {
                        if failed == SendFailed::Unknown {
                            eprintln!("marmot-agent: a send failed; it will be tried again");
                        }
                        self.wait_longer(group);
                        return Ok(());
                    }
                },
            }
        }
        self.sends_go_on(group);
        Ok(())
    }

    /// Nothing holds up the group's sends any more.
    fn sends_go_on(&mut self, group: &GroupKey) {
        let chat = self.conversation.progress_mut(group);
        (chat.retry, chat.queued) = (None, false);
    }

    /// The send named `token` will not go out: the conversation drops it with a notice and what
    /// stands in for it (`Conversation::refused`), or sends an edit whose message is `gone` as a
    /// new message.
    fn give_up(&mut self, token: &str, gone: bool) {
        // MDK's own words can name a group, so they are not printed (D-071).
        eprintln!("marmot-agent: a send was refused; the chat is told");
        self.conversation.refused(token, gone);
    }

    /// The oldest send queued for `group`, `what`, went out as `event`.
    fn went(&mut self, group: &GroupKey, what: &Sending, event: EventKey) {
        self.sends_go_on(group);
        if what.begins_session() {
            self.conversation.progress_mut(group).session_at = Some(Instant::now());
        }
        self.conversation.sent(what.key(), event);
    }

    /// MDK took the send named `token` and dropped it before it went out: nothing went, and the
    /// next try is under a new token, after a wait. The last try is given up at once, so it is never
    /// saved without what stands in for it (D-097). Whether the group's sends go on now, as the send
    /// was given up.
    fn dropped_try(&mut self, group: &GroupKey, token: &str) -> bool {
        let tries = self.conversation.rejected(token);
        if tries >= self.rejected_tries {
            self.give_up(token, false);
            return true;
        }
        eprintln!("marmot-agent: a send was dropped by MDK; it will be tried again");
        self.wait_longer(group);
        false
    }

    /// The send named `token` is given up without knowing whether it went out, as MDK no longer
    /// knows it, or may let go of it before it could be handed to it again: the chat is told it
    /// may not have been delivered (D-109).
    fn forgotten(&mut self, token: &str) {
        // MDK's own words can name a group, so they are not printed (D-071).
        eprintln!("marmot-agent: a send's outcome can no longer be known; the chat is told");
        self.conversation.lost(token);
    }

    /// The group's sends wait before they are tried again, longer each time.
    fn wait_longer(&mut self, group: &GroupKey) {
        let chat = self.conversation.progress_mut(group);
        chat.queued = false;
        let wait = (chat.retry).map_or(Duration::from_millis(100), |(_, w)| {
            (w * 2).clamp(Duration::from_millis(100), SEND_WAIT_MAX)
        });
        chat.retry = Some((Instant::now() + wait, wait));
    }

    /// MDK has the group's next send queued: it is asked after again soon, a little later each
    /// time, up to [`QUEUED_WAIT_MAX`], and the group's sends after it wait for it.
    fn wait_queued(&mut self, group: &GroupKey) {
        let chat = self.conversation.progress_mut(group);
        chat.queued = true;
        let wait = (chat.retry).map_or(Duration::from_millis(10), |(_, w)| {
            (w * 2).clamp(Duration::from_millis(10), QUEUED_WAIT_MAX)
        });
        chat.retry = Some((Instant::now() + wait, wait));
    }

    /// Whether the bug "a live message moves the mark to its place" is put back and applies to a
    /// message in `group`: one with a mark.
    #[cfg(feature = "sim-bugs")]
    fn bug_marks_from_live(&self, group: &GroupKey) -> bool {
        self.bugs.mark_from_live && self.mark(group).is_some()
    }

    /// The bug "a live message moves the mark to its place": the message is found in storage, by
    /// reading its group from its start, and handled itself.
    #[cfg(feature = "sim-bugs")]
    async fn bug_mark_from_live(&mut self, message: Message) -> Result<(), Unsaved> {
        let mut after = i64::MIN;
        loop {
            let Ok(page) = self.marmot.stored(&message.group, after, PAGE) else {
                return Ok(());
            };
            let Some(last) = page.last else {
                return Ok(());
            };
            if let Some(found) = (page.messages.into_iter()).find(|m| m.event == message.event) {
                self.handle(found).await?;
                return Ok(());
            }
            after = last;
        }
    }

    /// Whether the bug "a send is saved only after it went" is put back.
    #[cfg(feature = "sim-bugs")]
    fn bug_save_after_send(&self) -> bool {
        self.bugs.save_after_send
    }

    #[cfg(not(feature = "sim-bugs"))]
    fn bug_save_after_send(&self) -> bool {
        false
    }

    /// With the bug "a send whose outcome is not known is tried again under a new token" put
    /// back: such a send's next try is made under a new token, as if MDK had dropped this one.
    fn bug_new_token(&mut self, token: &str, failed: SendFailed) -> SendFailed {
        #[cfg(feature = "sim-bugs")]
        if self.bugs.retry_ambiguous_with_new_token && failed == SendFailed::Unknown {
            self.conversation.rejected(token);
        }
        let _ = token;
        failed
    }

    fn save(&mut self) -> Result<(), Unsaved> {
        (self.store)
            .save(self.conversation.saved_mut())
            .map_err(|_| Unsaved)
    }
}

/// Seconds since 1970, as a state file keeps when a send was first tried: unlike the core's clock,
/// the same across restarts.
fn unix_now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

/// Publishes the agent's name in its profile, so people see it, keeping the rest of the profile as
/// it is; nothing when the name is already right. A try that fails, as when the profile could not
/// be read, is made again 10 s later, and twice as long after each one that fails, up to 10
/// minutes: never over a profile the core could not read (#139). It runs as a task of its own, as
/// a read of the relays can take long, and ends when it is done or the core stops.
async fn publish_name<M: Side>(marmot: M, name: String, relays: Vec<String>) {
    let mut wait = NAME_WAIT;
    while marmot.publish_name(&name, &relays).await.is_err() {
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(NAME_WAIT_MAX);
    }
}

/// A task that ends when this is dropped.
struct Ending(tokio::task::JoinHandle<()>);

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reads a file from the allowed folders and sends it to `group`. It is offered to MDK again only
/// while MDK says it is busy, which MDK says only before it has taken the file. Any other failure
/// may have come after MDK took it, such as a wait for MDK that ran out while the send went on, so
/// it is not tried again: that could post the file twice, and a post cannot be taken back.
///
/// The read takes one of `reads` for as long as it runs, on its own thread, so the core can wait
/// for it to return even once this upload was stopped (D-145).
async fn upload(
    marmot: impl Side,
    reads: Arc<tokio::sync::Semaphore>,
    folders: Folders,
    path: PathBuf,
    group: &GroupKey,
    turn: Option<marmot_agent_events::TurnId>,
) -> Result<(), Refusal> {
    let reading = reads.acquire_owned().await;
    let side = marmot.clone();
    let read = tokio::task::spawn_blocking(move || {
        let _reading = reading;
        side.read_file(&folders, &path)
    })
    .await;
    let outgoing = read.map_err(|_| Refusal::new(Reason::Failed))??;
    let mut wait = Duration::from_millis(100);
    for tried in 1..=FILE_BUSY_TRIES {
        match marmot.send_file(group, &outgoing, turn.as_ref()).await {
            Ok(_) => return Ok(()),
            Err(FileFailed::Busy) => {}
            Err(FileFailed::Failed) => {
                // MDK's own words can name a group, so they are not printed (D-071).
                eprintln!("marmot-agent: a file's send failed");
                return Err(Refusal {
                    reason: Reason::Failed,
                    detail: Some("It could not be uploaded or sent.".into()),
                    unanswered: false,
                    ended: false,
                });
            }
        }
        if tried < FILE_BUSY_TRIES {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    }
    Err(Refusal {
        reason: Reason::Busy,
        detail: Some("The agent's account stayed busy. Try again later.".into()),
        unanswered: false,
        ended: false,
    })
}

/// The driver that `starting` gives, or none when the agent is asked to stop first: a harness stopped
/// while it starts is killed, as each driver's child is when dropped. A `harness` that did not start
/// is an error only a moment later: a stop of the service can end it before the core has heard of
/// the stop (D-228).
pub async fn start_harness<D>(
    stop: &Stop,
    harness: &str,
    starting: impl Future<Output = Result<D, Unstarted>>,
) -> Result<Option<D>, String> {
    let started = async {
        let started = starting.await;
        if started.is_err() {
            tokio::time::sleep(STOP_HEARD).await;
        }
        started
    };
    (stop.unless_asked(started).await.transpose())
        .map_err(|why| format!("{harness} could not be started: {why}"))
}

/// Serves connectors on the socket, one at a time, until `stop` resolves, which gives when the stop
/// was asked for. Each connector that gives a good hello drives the agent until it goes; then the
/// core closes what it left open, as for any driver that ends (D-058), and waits for the next. What
/// arrives in between is stored by MDK, and read when the next connector has come. Each core opens
/// the state anew, from what `store` gives. `since` is when the program subscribed to MDK
/// ([`Subscribed`]), before any connector came: what arrives while one starts is not history.
///
/// The files being read are bounded across connectors: a read a connector's core left going, as
/// one stalled on a slow folder, holds up no next connector, and keeps its permit until it
/// returns. Its file reaches no MDK. Every read has returned before this does (D-145), unless the
/// stop's time is over first (D-220). An error has been said in the log, as [`Core::run`]'s has.
pub async fn serve(
    marmot: Marmot,
    config: &Config,
    store: impl Fn() -> Store,
    listener: tokio::net::UnixListener,
    token: String,
    since: u64,
    stop: impl Future<Output = Instant>,
) -> Result<(), String> {
    let stop = pin!(stop);
    let mut stop = Stopping::new(stop);
    let reads = Arc::new(tokio::sync::Semaphore::new(FILES_AT_ONCE));
    let served = serve_on(
        marmot, config, store, listener, token, since, &reads, &mut stop,
    )
    .await;
    (stop.within(stop::CORE, READING, reads_returned(&reads))).await;
    if let Some(doing) = stop.out_of_time() {
        stop::out_of_time(doing, None);
    }
    served
}

/// [`serve`], with the cores sharing `reads`.
#[allow(clippy::too_many_arguments)]
async fn serve_on(
    marmot: Marmot,
    config: &Config,
    store: impl Fn() -> Store,
    listener: tokio::net::UnixListener,
    token: String,
    since: u64,
    reads: &Arc<tokio::sync::Semaphore>,
    stop: &mut Stopping<impl Future<Output = Instant> + Unpin>,
) -> Result<(), String> {
    let load = || {
        let loaded = Prepared::load(config, store());
        loaded.inspect_err(|why| eprintln!("marmot-agent: {why}"))
    };
    // Reject bad config or saved state before accepting any connector.
    load()?;
    // Each core is told of the stop, and when it was asked for.
    let (tell, asked) = tokio::sync::watch::channel(None);
    let agent = config.name.clone().unwrap_or_else(|| "agent".into());
    let say = |why| {
        eprintln!(
            "marmot-agent: a connector's connection could not be accepted ({why}); trying again"
        );
    };
    while let Some((stream, _)) = stop.unless_asked(accepted(|| listener.accept(), say)).await {
        // Load and validate state before acknowledging the connector's hello, so a connector
        // never receives welcome (or signals readiness) when the core cannot start (#284).
        // Deliberately ordered before `greet`: if state became unreadable between connectors,
        // the core cannot serve any connector and should fail fast on the next accept.
        let prepared = load()?;
        // A session goes on across connectors, and so do its numbers.
        let last = prepared.saved.last_numbers();
        let greeted = tokio::select! {
            greeted = SocketDriver::greet(stream, &token, &agent) => greeted,
            _ = stop.asked() => return Ok(()),
        };
        let driver = match greeted {
            Ok(driver) => driver.numbered_after(last),
            Err(why) => {
                eprintln!("marmot-agent: {why}");
                continue;
            }
        };
        // Each core reads what it did not hear live from storage, from the program's start.
        let live = Subscribed {
            events: marmot.runtime.subscribe(),
            since,
        };
        let core = Core::from_prepared(marmot.clone(), driver, config, prepared)
            .sharing_reads(reads.clone());
        let running = core.run(live, Stop(asked.clone()).asked());
        tokio::pin!(running);
        tokio::select! {
            ran = &mut running => ran?,
            at = stop.asked() => {
                let _ = tell.send(Some(at));
                return running.await;
            }
        }
    }
    Ok(())
}

/// The stand-ins for MDK and for a harness that the tests in `tests` share.
#[cfg(test)]
#[path = "../tests/common"]
#[allow(dead_code)]
mod common {
    pub mod driver;
    pub mod mdk;
    pub mod spins;
    pub mod state_file;
    pub mod taken;
}

#[cfg(test)]
mod tests {
    use super::common::driver::{Handed, Script, Scripted, Takes, plain, scripted};
    use super::common::mdk::{Call, Goes, Mdk, Sent, config, group, owner, someone, written};
    use super::common::spins::unless_it_spins;
    use super::common::state_file::store_in;
    use super::*;
    use crate::carrier::Asked;
    use crate::conversation::LATE_SECS;
    use crate::keys::{EventKey, PubKey};
    use marmot_agent_events::State;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use tokio::sync::{mpsc, watch};

    /// The agent in a group, where the owner said `stored` things in second 1, none of them to it.
    /// Notes the place of each that the core reads, and counts the pages of them that it asks for.
    fn backlog(stored: usize) -> (Mdk, Arc<Mutex<Vec<i64>>>, Arc<AtomicU32>) {
        let (side, group) = (Mdk::new(), GroupKey::from("g"));
        side.joins(&group, &[owner(), someone()]);
        for _ in 0..stored {
            side.owner_writes(&group, "to somebody else", 1);
        }
        let (read, pages) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicU32::new(0)),
        );
        let (reads, asks) = (read.clone(), pages.clone());
        side.goes(move |call| {
            match call {
                Call::Incoming(message) => reads.lock().unwrap().extend(message.order),
                Call::Stored => drop(asks.fetch_add(1, SeqCst)),
                _ => {}
            }
            Goes::Well
        });
        (side, read, pages)
    }

    /// A core with `stored` messages waiting in its one group, and a harness with `ready` files to
    /// send waiting, each for a chat the core does not know, which it refuses. It runs until `stop`,
    /// which is handed what MDK was asked to read, by place, and the harness. Gives what was read,
    /// and how many of the files the core took.
    async fn catch_up_with_a_burst(
        stored: usize,
        ready: usize,
        stop: impl FnOnce(Arc<Mutex<Vec<i64>>>, Script) -> Pin<Box<dyn Future<Output = ()>>>,
    ) -> (Vec<i64>, usize) {
        let (side, read, _) = backlog(stored);
        let (driver, harness) = scripted("burst", plain());
        for n in 0..ready {
            harness.emit(Output::SendFile(SendFile {
                id: format!("f{n}"),
                chat: marmot_agent_driver::ChatId::from("nowhere"),
                path: PathBuf::from("/nowhere"),
            }));
        }
        let stop = stop(read.clone(), harness.clone());
        run_behind(side, driver, 0, stop).await;
        let read = read.lock().unwrap().clone();
        (read, harness.files().len())
    }

    /// Runs a core on `side`, a [`backlog`] it subscribed to in second `since`, until `stop`. Nothing
    /// there is for the agent: the core sends nothing, and its harness hears only how its files went,
    /// none of which the core even reads.
    async fn run_behind(side: Mdk, driver: Scripted, since: u64, stop: impl Future<Output = ()>) {
        let driver = driver.takes(|handed| match handed {
            Handed::File(..) => Takes::Now,
            _ => panic!("nothing is for the agent"),
        });
        let dir = tempfile::tempdir().unwrap();
        let live = side.subscribe(since);
        let core = Core::new(side.clone(), driver, &config(""), store_in(dir.path())).unwrap();
        let stop = async {
            stop.await;
            Instant::now()
        };
        unless_it_spins(core.run(live, stop)).await.unwrap();
        assert_eq!(side.posted_in("g"), [""; 0]);
        assert_eq!(side.reads().all, 0);
    }

    /// A stop that comes the moment `begun` holds, though the core may wait for nothing then.
    fn once(begun: impl Fn() -> bool) -> impl Future<Output = ()> {
        std::future::poll_fn(move |cx| {
            if begun() {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        })
    }

    // A burst the driver has ready holds up no stop: the core takes it one at a time, in the
    // loop's turns, and looks at the stop between two, though it waits for nothing meanwhile. A
    // stop that comes with the first of the burst finds at most one more taken (#472).
    #[tokio::test(start_paused = true)]
    async fn a_stop_that_comes_in_a_burst_waits_for_no_more_of_it() {
        let (_, told) = catch_up_with_a_burst(1, 50, |_, harness| {
            Box::pin(once(move || !harness.files().is_empty()))
        })
        .await;
        assert!((1..=2).contains(&told), "{told} of the burst were taken");
    }

    // Nor does a long catch-up: the core looks at the stop before each message it reads (#472).
    #[tokio::test(start_paused = true)]
    async fn a_stop_that_comes_in_a_catch_up_waits_for_no_more_of_it() {
        let (read, _) = catch_up_with_a_burst(1000, 0, |read, _| {
            Box::pin(once(move || !read.lock().unwrap().is_empty()))
        })
        .await;
        assert!((1..=2).contains(&read.len()), "{} were read", read.len());
    }

    // Nor does the long history of a chat the core sees for the first time, as after an import:
    // the core looks at the stop before each page of it (#472).
    #[tokio::test(start_paused = true)]
    async fn a_stop_that_comes_in_a_long_history_waits_for_no_more_of_it() {
        let (side, _, pages) = backlog(1000);
        let (driver, _) = scripted("idle", plain());
        let begun = pages.clone();
        let stop = once(move || begun.load(SeqCst) > 0);
        run_behind(side, driver, 1, stop).await;
        let pages = pages.load(SeqCst);
        assert!((1..=2).contains(&pages), "{pages} pages were read");
    }

    // The catch-up that stopped for the driver's output reads on from its mark once the loop has
    // taken it: every stored message is read, once and in order, and all of the burst is taken.
    #[tokio::test(start_paused = true)]
    async fn a_catch_up_stopped_for_the_driver_reads_on_from_its_mark() {
        let (read, told) = catch_up_with_a_burst(20, 50, |read, _| {
            Box::pin(async move {
                for _ in 0..10_000 {
                    if read.lock().unwrap().len() >= 20 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
        })
        .await;
        assert_eq!(read, (1..=20).collect::<Vec<i64>>());
        assert_eq!(told, 50, "the whole burst");
    }

    // A driver that keeps output ready does not hold up what was stored: each turn the catch-up
    // has reads at least one stored message, so all of them are read while most of a long burst
    // still waits, each within a round of the loop's waits (#167).
    #[tokio::test(start_paused = true)]
    async fn a_driver_that_keeps_output_ready_does_not_hold_up_the_catch_up() {
        let (read, told) = catch_up_with_a_burst(20, 1000, |read, _| {
            let mut polls = 0u32;
            Box::pin(std::future::poll_fn(move |cx| {
                polls += 1;
                if read.lock().unwrap().len() == 20 || polls >= 100_000 {
                    return Poll::Ready(());
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            }))
        })
        .await;
        assert_eq!(read, (1..=20).collect::<Vec<i64>>());
        assert!(
            told <= 20 * WAITS,
            "{told} of the burst went before the 20 stored messages"
        );
    }

    // A listing tried again reads every group, so a group it reads is not read again from
    // `behind` in the same turn: each group hands on at most [`READS`] messages in a turn of the
    // loop, and the rest of it in the next (#106).
    #[tokio::test(start_paused = true)]
    async fn a_listing_tried_again_and_a_group_behind_share_one_turns_reads() {
        let (side, read, _) = backlog(40);
        let (_dir, mut core) = idle(side);
        let group = GroupKey::from("g");
        core.conversation.marks_mut(&group).read = Some(0);
        core.conversation.progress_mut(&group).behind = true;
        core.listing = Again::after(None);
        tokio::time::advance(Duration::from_secs(1)).await;
        core.read_again().await.unwrap();
        assert_eq!(read.lock().unwrap().len(), READS, "one turn's reads");
        let chat = core.conversation.progress(&group).unwrap();
        assert!(chat.behind, "the rest in the next turn");
    }

    /// A core on `side` that is not running, and the folder of its state, which lasts as long as it
    /// is held.
    fn idle(side: Mdk) -> (tempfile::TempDir, Core<Scripted, Mdk>) {
        let dir = tempfile::tempdir().unwrap();
        let (driver, _) = scripted("idle", plain());
        let core = Core::new(side, driver, &config(""), store_in(dir.path())).unwrap();
        (dir, core)
    }

    // Anybody can invite the agent, as often as they like. Catches an entry that stays for each
    // group it declined, which every turn of the loop and every save would go over.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_kept_of_a_group_the_agent_declined() {
        let side = Mdk::new();
        let (_dir, mut core) = idle(side.clone());
        let [at_once, later, gone] = ["at once", "later", "gone"].map(GroupKey::from);

        // MDK cannot say who sent the first.
        for (group, by) in [
            (&at_once, None),
            (&later, Some(someone())),
            (&gone, Some(someone())),
        ] {
            side.invite(group, by.as_ref());
        }
        let mut can = 1;
        side.goes(move |call| match call {
            Call::Decide(_) if can == 0 => Goes::NotNow,
            Call::Decide(_) => {
                can -= 1;
                Goes::Well
            }
            _ => Goes::Well,
        });
        core.reconcile_invitations().await.unwrap();
        let waiting = core.conversation.each_progress().count();
        assert_eq!(waiting, 2, "those MDK could not decide on yet");

        // MDK can decide on one of them now, and the agent has been let into the other meanwhile.
        side.recovers();
        side.joins(&gone, &[someone()]);
        tokio::time::advance(Duration::from_secs(1)).await;
        core.reconcile_invitations().await.unwrap();
        assert_eq!(side.invitations(), Ok(vec![]));
        assert_eq!(side.decided(false), [at_once, later]);
        assert!(side.decided(true).is_empty());
        assert_eq!(core.conversation.each_progress().count(), 0);
    }

    // The files under way in a chat go along when MDK moves it to a new group (`ReInit`), those of
    // another chat do not. Catches a file sent to the group that is gone, and a download that keeps
    // the chat from being read on once it has ended.
    #[tokio::test]
    async fn files_under_way_go_to_the_chats_new_group() {
        let (_dir, mut core) = idle(Mdk::new());
        let [old, new, other] = ["old", "new", "other"].map(GroupKey::from);
        let chat = marmot_agent_driver::ChatId("chat".into());
        for group in [old.clone(), other.clone()] {
            core.files.waiting.push_back(Waiting {
                id: "file".into(),
                chat: chat.clone(),
                path: PathBuf::new(),
                group: group.clone(),
                turn: None,
                folders: Folders::new(&[], None),
            });
            let event = EventKey::from("event");
            core.downloads.waiting.push_back(WaitingDownload {
                group: group.clone(),
                event: event.clone(),
                files: Vec::new(),
            });
            let under_way = core.downloads.running.spawn(std::future::pending());
            (core.downloads.active).insert(under_way.id(), (group, event));
        }

        core.rebind_group(&old, &new);

        let uploads: Vec<_> = core.files.waiting.iter().map(|f| &f.group).collect();
        assert_eq!(uploads, [&new, &other]);
        let waiting: Vec<_> = core.downloads.waiting.iter().map(|d| &d.group).collect();
        assert_eq!(waiting, [&new, &other]);
        let under_way: HashSet<_> = core.downloads.active.values().map(|(g, _)| g).collect();
        assert_eq!(under_way, [&new, &other].into());
    }

    /// MDK, which answers each file it is offered with the next of `answers`, and is busy for any
    /// after them.
    fn answering(answers: Vec<Goes>) -> Mdk {
        let side = Mdk::new();
        side.joins(&GroupKey::from("g"), &[owner()]);
        let mut answers = answers.into_iter();
        side.goes(move |call| match call {
            Call::SendFile => answers.next().unwrap_or(Goes::NotNow),
            _ => Goes::Well,
        });
        side
    }

    /// Uploads a small file from a folder of its own to `side`, and says how it went and how long
    /// it took on tokio's clock.
    async fn upload_to(side: &Mdk) -> (Result<(), Refusal>, Duration) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "hello").unwrap();
        let folders = Folders::new(&[dir.path().to_path_buf()], None);
        let started = Instant::now();
        let reads = Arc::new(tokio::sync::Semaphore::new(1));
        let group = GroupKey::from("g");
        let result = upload(side.clone(), reads, folders, path, &group, None).await;
        (result, started.elapsed())
    }

    // A file MDK is busy for is offered again, a little later each time, until MDK takes it: it
    // goes out once (D-090).
    #[tokio::test(start_paused = true)]
    async fn a_file_mdk_is_busy_for_is_offered_again_until_taken() {
        let side = answering(vec![Goes::NotNow, Goes::NotNow, Goes::Well]);
        let (result, took) = upload_to(&side).await;
        assert!(result.is_ok());
        assert_eq!(side.uploads().all, 3);
        assert_eq!(took, Duration::from_millis(300), "100 ms, then 200 ms");
    }

    // MDK busy all along: the file is given up as busy, after about half a minute of tries, and
    // not waited for after the last one.
    #[tokio::test(start_paused = true)]
    async fn a_file_mdk_stays_busy_for_is_given_up_as_busy() {
        let side = answering(Vec::new());
        let (result, took) = upload_to(&side).await;
        let refusal = result.expect_err("given up");
        assert_eq!(refusal.reason, Reason::Busy);
        assert_eq!(side.uploads().all, FILE_BUSY_TRIES as usize);
        assert!(
            took < Duration::from_secs(35),
            "no wait after the last try: {took:?}"
        );
    }

    // Any other failure may have come after MDK took the file, so it is not offered again: that
    // could post it twice. The refusal says it failed, and names no path (D-071).
    #[tokio::test(start_paused = true)]
    async fn a_file_whose_send_failed_is_not_offered_again() {
        let side = answering(vec![Goes::Lost, Goes::Well]);
        let (result, _) = upload_to(&side).await;
        let refusal = result.expect_err("failed");
        assert_eq!(refusal.reason, Reason::Failed);
        assert!(!refusal.detail.unwrap_or_default().contains('/'));
        assert_eq!(side.uploads().all, 1);
    }

    /// What the tests below say to the stand-in and read of it. Their chats have short names, and
    /// each is the owner's with the agent, from the first message in it on, unless the test says
    /// otherwise.
    impl Mdk {
        /// The owner says `text` in the chat.
        fn say(&self, text: &str) {
            self.say_in("g", text);
        }

        /// The owner says `text` in the chat `group`.
        fn say_in(&self, group: &str, text: &str) {
            let message = self.said_in(group, text, 1);
            self.announce(Live::Message(message));
        }

        /// What the owner says in the chat `group`, with a file if it is `/file`, arrives in second
        /// `arrived`. No core is told.
        fn said_in(&self, group: &str, text: &str, arrived: u64) -> Message {
            let group = GroupKey::from(group);
            if !self.groups().unwrap().contains(&group) {
                self.joins(&group, &[owner()]);
            }
            let tags = match text {
                "/file" => vec![vec!["imeta".into()]],
                _ => Vec::new(),
            };
            self.arrives(Message {
                tags,
                ..written(&owner(), &group, text, arrived)
            })
        }

        /// The owner asks for `asked` in the chat `group`.
        fn ask_in(&self, group: &str, asked: Asked) {
            let request = self.owner_asks(&GroupKey::from(group), None, &asked, 1);
            self.announce(Live::Message(request));
        }

        /// From now on, it never says what a message is.
        fn unreadable(&self) {
            self.goes(|call| match call {
                Call::Incoming(_) => Goes::Never,
                _ => Goes::Well,
            });
        }

        /// What it does with each send from now on.
        fn sends(&self, how: Sends) {
            self.goes(move |call| match (how, call) {
                (Sends::Queue, Call::Send(..)) => Goes::Queued,
                (Sends::Queue, Call::Queued) => Goes::NotNow,
                (Sends::Silent, Call::Send(..) | Call::Queued) => Goes::Never,
                _ => Goes::Well,
            });
        }

        /// What was posted in `group`, in order, and as often as the core sent it, but for the
        /// session item that it makes itself, the first time.
        fn posted_in(&self, group: &str) -> Vec<String> {
            let of_the_core = |sent: &Sent| match &sent.what {
                Sending::Item { item, .. } => {
                    let session =
                        matches!(item.event.body(), marmot_agent_events::Body::Session(_));
                    session && item.event.header().session.is_none()
                }
                Sending::Words { .. } => false,
            };
            let mut shown = false;
            (self.answered().iter())
                .filter(|sent| sent.group.as_str() == group)
                .filter(|sent| !of_the_core(sent) || std::mem::replace(&mut shown, true))
                .map(said)
                .collect()
        }

        /// The text of each notice that the chats were sent, in order, and as often.
        fn notices(&self) -> Vec<String> {
            (self.answered().iter())
                .filter_map(|sent| match &sent.what {
                    Sending::Item { item, .. } => Some(&item.event),
                    Sending::Words { .. } => None,
                })
                .filter(|event| matches!(event.body(), marmot_agent_events::Body::Notice(_)))
                .map(|event| event.header().text.clone())
                .collect()
        }

        /// How many notices the chat was sent that a file was not sent.
        fn not_sent(&self) -> usize {
            (self.notices().iter())
                .filter(|text| text.starts_with("The agent's file was not sent."))
                .count()
        }

        /// Waits until a file is being read. The read runs on a thread of its own, which the
        /// paused clock does not wait for.
        async fn a_read_begins(&self) {
            for _ in 0..5_000 {
                if self.reads().now == 1 {
                    return;
                }
                tokio::task::yield_now().await;
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("no file is being read");
        }
    }

    /// What a chat shows of `sent`.
    fn said(sent: &Sent) -> String {
        match &sent.what {
            Sending::Item { item, .. } => {
                let header = item.event.header();
                let item = header.item.as_str();
                format!("{item} {:?}: {}", header.state, header.text)
            }
            Sending::Words { text, .. } => format!("words: {text}"),
        }
    }

    /// What MDK does with a send that it does not post.
    #[derive(Clone, Copy, Debug)]
    enum Sends {
        /// It keeps it under its token, and its engine does not take it, as when the account is
        /// not ready.
        Queue,
        /// It does not answer.
        Silent,
    }

    /// What a [`hand`] does with a message, by its words, or with a control, as `/new`.
    #[derive(Default)]
    struct Gate {
        /// It is not ready for these until it says to ask again about their chat.
        shut: Vec<&'static str>,
        /// It refuses these once it is handed them.
        refused: HashMap<&'static str, Refusal>,
        /// The chat of each it was asked about.
        asked: HashMap<String, marmot_agent_driver::ChatId>,
    }

    /// A core on the stand-in, driving a [`hand`], running until `stop` is sent, with what the
    /// test needs to steer and watch it.
    struct Desked {
        side: Mdk,
        open: watch::Sender<bool>,
        reads: watch::Sender<bool>,
        harness: Script,
        prompts: mpsc::UnboundedReceiver<Prompt>,
        gate: Arc<Mutex<Gate>>,
        stop: tokio::sync::oneshot::Sender<Instant>,
        running: tokio::task::JoinHandle<Result<(), String>>,
        folder: tempfile::TempDir,
        state: tempfile::TempDir,
        config: Config,
    }

    /// A core on the stand-in, with a folder it may send `notes.txt` from, driving `driver` until
    /// it ends or the stop is sent.
    struct OnDesk {
        side: Mdk,
        /// Whether files get through, those the agent sends and those it is sent: they wait until
        /// the test says so.
        open: watch::Sender<bool>,
        /// Whether a file that the agent sends can be read. It can, until the test says otherwise.
        reads: watch::Sender<bool>,
        stop: tokio::sync::oneshot::Sender<Instant>,
        running: tokio::task::JoinHandle<Result<(), String>>,
        folder: tempfile::TempDir,
        state: tempfile::TempDir,
        config: Config,
    }

    /// The settings `more`, with a home that is really there, in `dir`: the core keeps the files there
    /// that it is sent, and copies each file it sends into it.
    fn at_home(dir: &Path, more: &str) -> Config {
        let home = dir.join("home");
        Config {
            home,
            ..config(more)
        }
    }

    /// Runs a core on `side` with `config`, keeping its state in `store`, driving `driver`, and
    /// sharing `reads` with the cores before and after it, as [`serve`] does, if given. It runs
    /// until the stop given back is sent.
    fn run_on_desk(
        side: &Mdk,
        config: &Config,
        store: Store,
        driver: impl Driver + 'static,
        reads: Option<Arc<tokio::sync::Semaphore>>,
    ) -> (
        tokio::sync::oneshot::Sender<Instant>,
        tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let core = Core::new(side.clone(), driver, config, store).unwrap();
        let core = match reads {
            Some(reads) => core.sharing_reads(reads),
            None => core,
        };
        run_core(core, 0)
    }

    /// Runs `core`, which subscribed in second `since`, until the stop given back is sent.
    fn run_core(
        core: Core<impl Driver + 'static, Mdk>,
        since: u64,
    ) -> (
        tokio::sync::oneshot::Sender<Instant>,
        tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let live = core.marmot.subscribe(since);
        let running = tokio::spawn(unless_it_spins(core.run(live, async {
            stopped.await.unwrap_or_else(|_| Instant::now())
        })));
        (stop, running)
    }

    // #333. Catches a guard that no longer ends a core that spins, which then hangs its test.
    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "goes round and round")]
    async fn a_core_that_spins_fails_its_test() {
        unless_it_spins(async {
            for _ in 0..20_000 {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    impl OnDesk {
        fn start(driver: impl Driver + 'static) -> Self {
            Self::start_with(driver, store_in, None)
        }

        /// A core as [`OnDesk::start`] starts one, keeping its state in the store `store` makes
        /// for a folder, and sharing `reads`, if given.
        fn start_with(
            driver: impl Driver + 'static,
            store: impl FnOnce(&Path) -> Store,
            reads: Option<Arc<tokio::sync::Semaphore>>,
        ) -> Self {
            let folder = tempfile::tempdir().unwrap();
            std::fs::write(folder.path().join("notes.txt"), "hello").unwrap();
            let state = tempfile::tempdir().unwrap();
            // One person besides the owner may prompt.
            let settings = format!(
                "prompt = {{ people = [\"{}\"] }}\nfiles_from = [\"{}\"]\n",
                someone().as_str(),
                folder.path().display()
            );
            let config = at_home(state.path(), &settings);
            let (open, files) = watch::channel(false);
            let (disk, read) = watch::channel(true);
            let side = Mdk::new();
            side.joins(&GroupKey::from("g"), &[owner()]);
            side.goes(move |call| match call {
                Call::SendFile | Call::Download => Goes::Held(files.clone()),
                Call::ReadFile => Goes::Held(read.clone()),
                _ => Goes::Well,
            });
            let (stop, running) = run_on_desk(&side, &config, store(state.path()), driver, reads);
            Self {
                side,
                open,
                reads: disk,
                stop,
                running,
                folder,
                state,
                config,
            }
        }

        /// The file the agent may send.
        fn notes(&self) -> PathBuf {
            self.folder.path().join("notes.txt")
        }

        /// Waits for the core to end, within a few seconds.
        async fn ended(self) {
            tokio::time::timeout(Duration::from_secs(5), self.running)
                .await
                .expect("the core ends in time")
                .unwrap()
                .unwrap();
        }
    }

    /// A harness that passes on each prompt it is handed. It is ready for everything and refuses
    /// nothing, unless the gate given with it says otherwise.
    fn hand() -> (
        Scripted,
        Script,
        mpsc::UnboundedReceiver<Prompt>,
        Arc<Mutex<Gate>>,
    ) {
        let capabilities = marmot_agent_driver::Capabilities {
            files_in: marmot_agent_driver::FilesIn::Any,
            ..plain()
        };
        let (driver, harness) = scripted("hand", capabilities);
        let (prompts_out, prompts) = mpsc::unbounded_channel();
        let gate = Arc::new(Mutex::new(Gate::default()));
        let (asked, handed_to) = (gate.clone(), gate.clone());
        let driver = driver
            .ready_when(move |next| {
                let words = match next {
                    Next::Prompt(prompt) => prompt.text.as_str(),
                    Next::Control(_) => "/new",
                };
                let mut gate = asked.lock().unwrap();
                gate.asked.insert(words.into(), next.chat().clone());
                !gate.shut.contains(&words)
            })
            .takes(move |handed| {
                let words = match handed {
                    Handed::Prompt(prompt) => {
                        let _ = prompts_out.send(prompt.clone());
                        prompt.text.as_str()
                    }
                    Handed::Control(_) => "/new",
                    Handed::Answer(_) | Handed::File(..) => return Takes::Now,
                };
                let refused = handed_to.lock().unwrap().refused.remove(words);
                refused.map_or(Takes::Now, Takes::Refuses)
            });
        (driver, harness, prompts, gate)
    }

    impl Desked {
        fn start() -> Self {
            Self::start_with(store_in, None)
        }

        /// A core as [`Desked::start`] starts one, keeping its state in the store `store` makes
        /// for a folder, and sharing `reads`, if given.
        fn start_with(
            store: impl FnOnce(&Path) -> Store,
            shared: Option<Arc<tokio::sync::Semaphore>>,
        ) -> Self {
            let (driver, harness, prompts, gate) = hand();
            let OnDesk {
                side,
                open,
                reads,
                stop,
                running,
                folder,
                state,
                config,
            } = OnDesk::start_with(driver, store, shared);
            Self {
                side,
                open,
                reads,
                harness,
                prompts,
                gate,
                stop,
                running,
                folder,
                state,
                config,
            }
        }

        /// The next core on the same stand-in, folder and state, driving a new [`hand`] and sharing
        /// `reads`, as the next connector's is.
        fn again(self, reads: Arc<tokio::sync::Semaphore>) -> Self {
            let (driver, harness, prompts, gate) = hand();
            let store = store_in(self.state.path());
            let (stop, running) = run_on_desk(&self.side, &self.config, store, driver, Some(reads));
            Self {
                harness,
                prompts,
                gate,
                stop,
                running,
                ..self
            }
        }

        /// The next prompt the driver is given, within a few seconds.
        async fn prompted(&mut self) -> Prompt {
            tokio::time::timeout(Duration::from_secs(5), self.prompts.recv())
                .await
                .expect("a prompt in time")
                .unwrap()
        }

        /// Waits until the driver was asked about `words`, and gives the chat they are in.
        async fn asked(&self, words: &str) -> marmot_agent_driver::ChatId {
            until(|| self.gate.lock().unwrap().asked.get(words).cloned()).await
        }

        /// The driver, once it was asked about `words`, is ready for them, and says to ask again.
        async fn readies(&self, words: &str) {
            let chat = self.asked(words).await;
            self.gate.lock().unwrap().shut.retain(|shut| *shut != words);
            self.harness.emit(Output::AskAgain(chat));
        }

        /// The driver shows `output`, whose text is `text`, and the core posts it.
        async fn shows(&self, output: Output, text: &str) {
            self.harness.emit(output);
            let posted = || self.side.posted_in("g").iter().any(|p| p.contains(text));
            until(|| posted().then_some(())).await;
        }

        /// The agent asks to send `count` files to `chat`, numbered from `from`.
        fn send_files(&self, chat: &marmot_agent_driver::ChatId, from: usize, count: usize) {
            for n in from..from + count {
                self.harness.emit(Output::SendFile(SendFile {
                    id: format!("f{n}"),
                    chat: chat.clone(),
                    path: self.folder.path().join("notes.txt"),
                }));
            }
        }

        /// How each file went, as the driver was told, once `count` were.
        async fn told(&self, count: usize) -> Vec<(String, Result<(), Refusal>)> {
            until(|| (self.harness.files().len() >= count).then_some(())).await;
            self.harness.files()
        }
    }

    /// Waits for the next value on `rx` within 30 s, so a broken core fails instead of hanging.
    async fn recv_in_time<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
        tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("driver saw the request in time")
            .expect("driver channel stayed open")
    }

    /// Waits up to five seconds for `found` to give something.
    async fn until<T>(mut found: impl FnMut() -> Option<T>) -> T {
        for _ in 0..500 {
            if let Some(found) = found() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not in time");
    }

    // Only for the owner, in their own two-person chat, may the agent look up its other chats and do
    // what the harness does for its owner alone, so each prompt says whether it is such a one: as
    // MDK says who is in the chat now, whatever it said of the message, and no when MDK cannot say
    // (D-222). Somebody who left meanwhile leaves the owner alone with the agent, and what they
    // wrote is still not the owner's (D-224).
    #[tokio::test]
    async fn a_prompt_says_whether_the_owner_wrote_it_in_their_own_chat() {
        let mut desk = Desked::start();
        let group = GroupKey::from("g");
        for (who, author, now, owners_chat) in [
            ("the owner", owner(), Some(vec![owner()]), true),
            ("a group", owner(), Some(vec![owner(), someone()]), false),
            ("somebody else", someone(), Some(vec![someone()]), false),
            ("nobody knows", owner(), None, false),
            ("somebody who left", someone(), Some(vec![owner()]), false),
        ] {
            // Its author is alone with the agent as it comes in, and `now` are there by the time
            // the core asks who is.
            desk.side.joins(&group, std::slice::from_ref(&author));
            let side = desk.side.clone();
            desk.side.goes(move |call| match (call, &now) {
                (Call::TwoPeople(_), None) => Goes::NotNow,
                (Call::TwoPeople(group), Some(now)) => {
                    side.joins(group, now);
                    Goes::Well
                }
                _ => Goes::Well,
            });
            let message = desk.side.arrives(written(&author, &group, who, 1));
            desk.side.announce(Live::Message(message));
            let prompt = desk.prompted().await;
            assert_eq!(
                (prompt.text.as_str(), prompt.owners_chat),
                (who, owners_chat)
            );
            // The closure holds the stand-in that holds it.
            desk.side.recovers();
        }
    }

    // A prompt can wait minutes for its file. Somebody who joins the chat meanwhile is there when
    // the agent gets it, so the chat is no longer the owner's own (D-222).
    #[tokio::test]
    async fn a_prompt_that_waited_for_its_file_says_whose_chat_it_is_now() {
        let mut desk = Desked::start();
        for joined in [false, true] {
            desk.open.send(false).unwrap();
            desk.side.say("/file");
            until(|| (desk.side.downloads().now == 1).then_some(())).await;
            if joined {
                (desk.side).joins(&GroupKey::from("g"), &[owner(), someone()]);
            }
            desk.open.send(true).unwrap();
            let prompt = desk.prompted().await;
            assert_eq!(prompt.attachments.len(), 1, "it came with its file");
            assert_eq!(prompt.owners_chat, !joined);
        }
    }

    // A chat's files go when it starts a new session (D-197). One the driver refuses, as during a
    // turn, starts nothing, and the turn that goes on may have yet to read them (#529). The prompt
    // after each request says that the core is done with it.
    #[tokio::test]
    async fn a_new_session_removes_the_chats_files_once_the_driver_has_taken_it() {
        let mut desk = Desked::start();
        desk.gate.lock().unwrap().refused = [("/new", Refusal::new(Reason::Busy))].into();
        desk.open.send(true).unwrap();
        desk.side.say("/file");
        let file = desk.prompted().await.attachments.remove(0).path;
        for (answer, kept) in [("refused", true), ("taken", false)] {
            desk.side.ask_in("g", Asked::NewSession);
            desk.side.say(answer);
            assert_eq!(desk.prompted().await.text, answer);
            assert_eq!(file.exists(), kept, "{answer}");
        }
    }

    // #466: while the driver opens a chat's session, or waits for a turn there to end, that chat
    // waits alone. Another chat's message goes meanwhile, and the chat's own go when the driver
    // says so, in their order, each once.
    #[tokio::test]
    async fn a_message_the_driver_is_not_ready_for_holds_up_its_own_chat_alone() {
        let mut desk = Desked::start();
        desk.gate.lock().unwrap().shut = vec!["first"];
        for (group, words) in [("a", "first"), ("a", "second"), ("b", "other")] {
            desk.side.say_in(group, words);
        }
        assert_eq!(desk.prompted().await.text, "other");
        desk.readies("first").await;
        assert_eq!(desk.prompted().await.text, "first");
        assert_eq!(desk.prompted().await.text, "second");
        desk.side.say_in("a", "third");
        assert_eq!(desk.prompted().await.text, "third", "none comes twice");
    }

    // A control other than a Stop waits for the driver as a message does, as while the driver opens
    // the session that the control is for, and what comes after it in its chat waits behind it.
    #[tokio::test]
    async fn a_control_the_driver_is_not_ready_for_waits_in_its_chat() {
        let mut desk = Desked::start();
        desk.gate.lock().unwrap().shut = vec!["/new"];
        desk.side.say_in("a", "before");
        assert_eq!(desk.prompted().await.text, "before");
        desk.side.ask_in("a", Asked::NewSession);
        desk.asked("/new").await;
        desk.side.say_in("a", "after");
        desk.side.say_in("b", "other");
        assert_eq!(desk.prompted().await.text, "other");
        assert_eq!(desk.harness.controls().len(), 0);
        desk.readies("/new").await;
        assert_eq!(desk.prompted().await.text, "after");
        assert_eq!(desk.harness.controls().len(), 1);
    }

    // A request that the core does not pass on waits for nothing, and the driver never hears of it.
    // Catches somebody without the right who can hold up a chat, or have a slow harness given up.
    #[tokio::test]
    async fn a_request_the_core_does_not_pass_on_waits_for_nothing() {
        let mut desk = Desked::start();
        desk.gate.lock().unwrap().shut = vec!["/new"];
        desk.side.say_in("a", "before");
        assert_eq!(desk.prompted().await.text, "before");
        let group = GroupKey::from("a");
        let guest = PubKey::from("12".repeat(32).as_str());
        let arrived = 2 * LATE_SECS;
        for (author, sent) in [(guest, arrived), (owner(), arrived - LATE_SECS - 1)] {
            for asked in [Asked::NewSession, Asked::Interrupt] {
                let request = desk.side.arrives(Message {
                    recorded_at: sent,
                    ..(desk.side).request(&author, &group, None, &asked, arrived)
                });
                desk.side.announce(Live::Message(request));
            }
        }
        desk.side.say_in("a", "after");
        assert_eq!(desk.prompted().await.text, "after");
        assert!(!desk.gate.lock().unwrap().asked.contains_key("/new"));
        let told = until(|| desk.side.notices().first().cloned()).await;
        assert_eq!(told, "Only people the owner chose can direct this agent.");
    }

    // A Stop that names no item, sent while a message waits, is for that message: it is neither
    // answered with nothing to stop, as the driver takes the message some time before its turn
    // shows, nor does it stop the turn before.
    #[tokio::test]
    async fn a_stop_behind_a_message_that_waits_stops_that_messages_turn() {
        let mut desk = Desked::start();
        desk.gate.lock().unwrap().shut = vec!["second"];
        desk.side.say("first");
        let first = desk.prompted().await;
        let running = |prompt: &Prompt, turn, seq| {
            let (chat, message) = (&prompt.chat.id, prompt.message.clone());
            shown(chat, turn, seq, State::Running, vec![message])
        };
        desk.harness.emit(running(&first, "t1", 1));
        desk.side.say("second");
        desk.side.ask_in("g", Asked::Interrupt);
        let ended = shown(&first.chat.id, "t1", 2, State::Done, Vec::new());
        desk.harness.emit(ended);
        desk.readies("second").await;
        let second = desk.prompted().await;
        desk.side.say_in("b", "other");
        assert_eq!(
            desk.prompted().await.text,
            "other",
            "it holds up its own chat alone"
        );
        desk.harness.emit(running(&second, "t2", 3));
        desk.side.say("third");
        assert_eq!(desk.prompted().await.text, "third");
        let controls = desk.harness.controls();
        let stopped: Vec<_> = (controls.iter())
            .map(|control| match &control.action {
                Action::Interrupt { turn, .. } => turn.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(stopped, ["t2"], "that turn, once");
        assert!(desk.side.notices().is_empty());
    }

    // A message can start no turn, such as a command that a gateway answers itself. A Stop behind it
    // waits only so long for one, and with it what comes after it in the chat.
    #[tokio::test(start_paused = true)]
    async fn a_stop_behind_a_message_that_starts_no_turn_is_answered() {
        let mut desk = Desked::start();
        desk.side.say("a command");
        desk.side.ask_in("g", Asked::Interrupt);
        desk.side.say("next");
        assert_eq!(desk.prompted().await.text, "a command");
        let mut next =
            async |secs| tokio::time::timeout(Duration::from_secs(secs), desk.prompts.recv()).await;
        assert!(next(9).await.is_err(), "it waits for the Stop");
        assert_eq!(next(21).await.expect("in time").unwrap().text, "next");
        let told = desk.side.notices();
        assert_eq!(told, ["There is nothing to act on."]);
        assert_eq!(desk.harness.controls().len(), 0);
    }

    // The driver cannot be made ready for a chat, as when its session does not open: it refuses each
    // message that waited once it is handed it, and the chat is told of each, once. That holds when
    // the harness is gone by then, too: the next driver could fail on them the same way, and so on
    // without end (D-180).
    #[tokio::test]
    async fn a_message_the_driver_cannot_be_made_ready_for_is_told_once() {
        for ends in [false, true] {
            let desk = Desked::start();
            *desk.gate.lock().unwrap() = Gate {
                shut: vec!["one", "two"],
                refused: ["one", "two"]
                    .map(|words| (words, Refusal::new(Reason::Failed)))
                    .into(),
                ..Gate::default()
            };
            desk.side.say("one");
            desk.side.say("two");
            desk.readies("one").await;
            desk.readies("two").await;
            if ends {
                desk.harness.end();
                let ran = tokio::time::timeout(Duration::from_secs(5), desk.running).await;
                ran.expect("the core ends").unwrap().unwrap();
            } else {
                until(|| (desk.side.notices().len() == 2).then_some(())).await;
                stopped(desk.stop, desk.running).await;
            }
            // Each event once: a stop can come as one goes, which is then sent again.
            let mut told: Vec<String> = desk.side.sent().iter().map(said).collect();
            told.retain(|said| said.contains("Your message was not passed"));
            assert_eq!(told.len(), 2, "{told:?}");
            let next = handed_next(&desk.side, &desk.config, desk.state.path()).await;
            assert!(next.is_empty(), "{next:?}");
        }
    }

    // A message that waits for the driver was never given to it. So the next driver gets it, once,
    // however the core or the driver ended (D-037, D-139).
    #[tokio::test]
    async fn a_message_that_waits_for_the_driver_goes_to_the_next_one() {
        for end in ["a stop", "a crash", "the driver's end"] {
            let desk = Desked::start();
            desk.gate.lock().unwrap().shut = vec!["first"];
            desk.side.say("first");
            desk.side.say("second");
            desk.asked("first").await;
            match end {
                "a stop" => drop(stopped(desk.stop, desk.running).await),
                "a crash" => {
                    desk.running.abort();
                    assert!(desk.running.await.unwrap_err().is_cancelled());
                }
                _ => {
                    desk.harness.end();
                    desk.running.await.unwrap().unwrap();
                }
            }
            for handed in [vec!["first", "second"], vec![]] {
                let next = handed_next(&desk.side, &desk.config, desk.state.path()).await;
                assert_eq!(next, handed, "after {end}");
            }
        }
    }

    // The driver opens a session for a message that waits. A harness need not keep one that never
    // held a message: Codex does not, and refuses every message that names it (#470). The driver
    // says that it took a message once it has passed it on, so only a turn shows that the harness
    // has the session. From then on the next core names it, and not before, however this one ended,
    // and also when a person asked for the session right before the message.
    // Catches a session saved as the chat's as it shows, as its item changes, as the core closes it
    // or as the driver takes the message, one saved for settling a request, and one never saved.
    #[tokio::test(start_paused = true)]
    async fn a_session_is_the_chats_to_resume_once_a_turn_shows_in_it() {
        for (message, then) in [
            ("waits", ("first", None)),
            ("waits behind a request for a new one", ("first", None)),
            ("is refused", ("second", None)),
            ("is taken", ("second", None)),
            ("gets a turn", ("second", Some("s1"))),
        ] {
            for crashes in [true, false] {
                let mut desk = Desked::start();
                desk.gate.lock().unwrap().shut = vec!["first"];
                if message == "is refused" {
                    let refused = Refusal::new(Reason::Failed);
                    desk.gate.lock().unwrap().refused = [("first", refused)].into();
                }
                if message == "waits behind a request for a new one" {
                    desk.side.ask_in("g", Asked::NewSession);
                }
                desk.side.say("first");
                let chat = desk.asked("first").await;
                let controls = desk.harness.controls();
                let asked_for = controls.into_iter().map(|c| c.request).collect();
                desk.shows(session_shown(&chat, 1, "opened", asked_for), "opened")
                    .await;
                if !message.starts_with("waits") {
                    desk.readies("first").await;
                    let first = desk.prompted().await;
                    assert_eq!(first.text, "first");
                    desk.shows(session_shown(&chat, 2, "changed", Vec::new()), "changed")
                        .await;
                    if message == "gets a turn" {
                        let turn = shown(&chat, "t1", 3, State::Running, vec![first.message]);
                        desk.shows(turn, "at work").await;
                    }
                }
                if crashes {
                    desk.running.abort();
                    assert!(desk.running.await.unwrap_err().is_cancelled());
                } else {
                    stopped(desk.stop, desk.running).await;
                }
                desk.side.said_in("g", "second", 1);
                let store = store_in(desk.state.path());
                let (driver, _, mut prompts, _) = hand();
                let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
                let next = recv_in_time(&mut prompts).await;
                stopped(stop, running).await;
                let names = next.session.as_ref().map(|session| session.as_str());
                assert_eq!((next.text.as_str(), names), then, "it {message}, {crashes}");
            }
        }
    }

    /// A core under which MDK has just moved a chat from the group `old` to `new` (`ReInit`), and what
    /// a test needs to run it on.
    struct Moved {
        core: Core<Scripted, Mdk>,
        side: Mdk,
        config: Config,
        state: tempfile::TempDir,
        harness: Script,
        prompts: mpsc::UnboundedReceiver<Prompt>,
        gate: Arc<Mutex<Gate>>,
    }

    /// Moves a chat under a core that has looked at `said`, two messages, each with the group it is
    /// in. Until the move the driver was not ready for "words", and no file was there.
    async fn moved(said: [(&'static str, &'static str); 2]) -> Moved {
        let state = tempfile::tempdir().unwrap();
        let config = at_home(state.path(), "");
        let (open, files) = watch::channel(false);
        let side = Mdk::new();
        side.goes(move |call| match call {
            Call::Download => Goes::Held(files.clone()),
            _ => Goes::Well,
        });
        for (group, words) in said {
            side.said_in(group, words, 1);
        }
        let (driver, harness, prompts, gate) = hand();
        gate.lock().unwrap().shut = vec!["words"];
        let mut core = Core::new(side.clone(), driver, &config, store_in(state.path())).unwrap();
        let [old, new] = ["old", "new"].map(GroupKey::from);
        core.catch_up_group(old.clone()).await.unwrap();
        core.catch_up_group(new.clone()).await.unwrap();

        side.moves(&old, &new);
        core.rebind_group(&old, &new);
        gate.lock().unwrap().shut.clear();
        if let Some(chat) = gate.lock().unwrap().asked.get("words") {
            harness.emit(Output::AskAgain(chat.clone()));
        }
        open.send(true).unwrap();
        Moved {
            core,
            side,
            config,
            state,
            harness,
            prompts,
            gate,
        }
    }

    // MDK can move a chat to a group in which a message waits already, each for its file or for the
    // driver. Both are the chat's then, and go in the order they were stored, each once, also when
    // the core stops between the two. Catches one lost with the group it came in, one handed over
    // for a chat that has no group, and a mark that passes both with the first.
    #[tokio::test]
    async fn messages_that_wait_as_their_chat_moves_go_in_their_order() {
        for (first, second, stops_between) in [
            (("old", "/file"), ("new", "words"), false),
            (("old", "words"), ("new", "/file"), false),
            (("new", "/file"), ("old", "words"), false),
            (("new", "words"), ("old", "/file"), false),
            (("old", "/file"), ("new", "/file"), false),
            (("old", "/file"), ("new", "words"), true),
        ] {
            let mut moved = moved([first, second]).await;
            if stops_between {
                moved.gate.lock().unwrap().shut = vec![second.1];
            }
            let (stop, running) = run_core(moved.core, 0);
            let one = recv_in_time(&mut moved.prompts).await;
            assert_eq!(one.text, first.1);
            if stops_between {
                stopped(stop, running).await;
                let next = handed_next(&moved.side, &moved.config, moved.state.path()).await;
                assert_eq!(next, [second.1]);
                continue;
            }
            let two = recv_in_time(&mut moved.prompts).await;
            assert_eq!(two.text, second.1);
            assert_eq!(one.chat.id, two.chat.id, "both for the chat there is now");
            stopped(stop, running).await;
            assert!(moved.prompts.recv().await.is_none(), "each once");
        }
    }

    // The chat moved while the older message waited for its file and the other for the driver. A session
    // that shows now, as one that somebody asked for before both, has had no turn: after a crash the
    // next driver is not told to resume it (D-244). Catches one saved as the chat's because the first
    // message that waits is not the one that waits for the driver.
    #[tokio::test]
    async fn a_session_that_shows_as_two_messages_wait_is_not_resumed() {
        let mut moved = moved([("old", "/file"), ("new", "words")]).await;
        let waits = moved.core.conversation.progress(&GroupKey::from("new"));
        let chat = waits.unwrap().held[0].prompt.chat.id.clone();
        let session = session_shown(&chat, 1, "opened", Vec::new());
        moved.core.take(session).await.unwrap();
        drop(moved.core);

        let store = store_in(moved.state.path());
        let (driver, _, mut prompts, _) = hand();
        let (stop, running) = run_on_desk(&moved.side, &moved.config, store, driver, None);
        let next = recv_in_time(&mut prompts).await;
        stopped(stop, running).await;
        assert_eq!((next.text.as_str(), next.session), ("words", None));
    }

    // The group that a chat moves to can have been read past a message that still waits in the old
    // one. No later core reads that message, so when the driver turns out to have ended, the chat is
    // told instead of the next driver being given it (D-139). Catches one that is lost untold.
    #[tokio::test]
    async fn a_message_no_later_driver_would_be_given_is_told() {
        let mut moved = moved([("old", "/file"), ("new", "read before the move")]).await;
        let before = recv_in_time(&mut moved.prompts).await;
        assert_eq!(before.text, "read before the move");
        moved.gate.lock().unwrap().refused = [("/file", Refusal::ended())].into();
        let (_stop, running) = run_core(moved.core, 0);
        assert_eq!(recv_in_time(&mut moved.prompts).await.text, "/file");
        moved.harness.end();
        let ran = tokio::time::timeout(Duration::from_secs(5), running).await;
        ran.expect("the core ends").unwrap().unwrap();
        let told = moved.side.notices();
        assert_eq!(
            told,
            ["Your message was not passed to the agent. The agent tried and it failed."]
        );
        let next = handed_next(&moved.side, &moved.config, moved.state.path()).await;
        assert!(next.is_empty(), "{next:?}");
    }

    // The agent asks for more files than the core works on at once: a few upload, some more wait
    // their turn, and the rest are refused as busy at once, so the files the core holds stay
    // bounded. Meanwhile the chat goes on: a prompt reaches the agent while every upload is stuck.
    // Once they get through, each waiting file goes, and never more at once (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_core_uploads_a_few_files_at_once_and_holds_a_bounded_number() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        let asked = FILES_HELD + 4;
        desk.send_files(&chat, 0, asked);
        let busy = desk.told(asked - FILES_HELD).await;
        assert!(
            (busy.iter()).all(|(_, r)| r.as_ref().is_err_and(|r| r.reason == Reason::Busy)),
            "the files past those held are refused as busy: {busy:?}"
        );
        until(|| (desk.side.uploads().now == FILES_AT_ONCE).then_some(())).await;
        // The chat is not held up by the files.
        desk.side.say("still there?");
        assert_eq!(desk.prompted().await.text, "still there?");
        assert_eq!(desk.side.uploads().all, FILES_AT_ONCE);
        desk.open.send(true).unwrap();
        let told = desk.told(asked).await;
        let sent = told.iter().filter(|(_, r)| r.is_ok()).count();
        assert_eq!(sent, FILES_HELD, "every file held went");
        let uploads = desk.side.uploads();
        assert_eq!((uploads.now, uploads.most), (0, FILES_AT_ONCE));
        let _ = desk.stop.send(Instant::now());
        tokio::time::timeout(Duration::from_secs(5), desk.running)
            .await
            .expect("the core ends in time")
            .unwrap()
            .unwrap();
    }

    // Files the core holds when it stops, or when its driver ends as a lost connector does, end
    // with it: those uploading are stopped, those waiting are never offered to MDK, and nothing
    // the core started goes on uploading after it (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_upload_outlives_the_core() {
        for driver_ends in [false, true] {
            let mut desk = Desked::start();
            desk.side.say("go");
            let chat = desk.prompted().await.chat.id;
            desk.send_files(&chat, 0, FILES_AT_ONCE + 3);
            until(|| (desk.side.uploads().now == FILES_AT_ONCE).then_some(())).await;
            if driver_ends {
                desk.harness.end();
            } else {
                let _ = desk.stop.send(Instant::now());
            }
            tokio::time::timeout(Duration::from_secs(5), desk.running)
                .await
                .expect("the core ends at once")
                .unwrap()
                .unwrap();
            assert_eq!(desk.side.uploads().now, 0, "no upload goes on");
            desk.open.send(true).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(
                desk.side.uploads().all,
                FILES_AT_ONCE,
                "no file waiting was offered after the core ended"
            );
            let told = desk.harness.files();
            assert_eq!(told.len(), FILES_AT_ONCE + 3, "each file was answered");
            assert!(told.iter().all(|(_, r)| r.is_err()), "none was sent");
            // MDK may have taken a file that was uploading, so only the driver hears of those;
            // the chat is told of the files never offered (D-145).
            assert_eq!(
                desk.side.not_sent(),
                3,
                "the chat hears of the waiting files only"
            );
        }
    }

    // A save that fails while the core tells the chat of the files it stopped with still tells
    // the driver of every one of them, and then stops with the save's error (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_save_as_the_core_stops_still_answers_every_file() {
        let failing = Arc::new(AtomicBool::new(false));
        let fail = failing.clone();
        let store = move |dir: &Path| store_in(dir).failing_when(move |_| fail.load(SeqCst)).0;
        let mut desk = Desked::start_with(store, None);
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        let asked = FILES_AT_ONCE + 3;
        desk.send_files(&chat, 0, asked);
        until(|| (desk.side.uploads().now == FILES_AT_ONCE).then_some(())).await;
        failing.store(true, SeqCst);
        let _ = desk.stop.send(Instant::now());
        let ran = tokio::time::timeout(Duration::from_secs(5), desk.running)
            .await
            .expect("the core ends at once")
            .unwrap();
        assert_eq!(
            ran,
            Err(UNSAVED.to_string()),
            "the save's error is the core's"
        );
        let told = desk.harness.files();
        assert_eq!(told.len(), asked, "each file was answered: {told:?}");
        assert!(told.iter().all(|(_, r)| r.is_err()), "none was sent");
    }

    // A file being read when the core stops, or when its driver ends, is waited for: no read the
    // core started goes on after it, however slow the disk, and none of those files reaches MDK
    // (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_read_outlives_the_core() {
        for driver_ends in [false, true] {
            let mut desk = Desked::start();
            desk.side.say("go");
            let chat = desk.prompted().await.chat.id;
            desk.reads.send(false).unwrap();
            desk.send_files(&chat, 0, FILES_AT_ONCE);
            until(|| (desk.side.reads().now == FILES_AT_ONCE).then_some(())).await;
            if driver_ends {
                desk.harness.end();
            } else {
                let _ = desk.stop.send(Instant::now());
            }
            let slow_disk = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                desk.reads.send(true).unwrap();
            });
            let ended = tokio::time::timeout(Duration::from_secs(5), desk.running).await;
            let reading = desk.side.reads().now;
            slow_disk.await.unwrap();
            ended
                .expect("the core ends once the reads have")
                .unwrap()
                .unwrap();
            assert_eq!(reading, 0, "no read goes on after the core");
            assert_eq!(
                desk.side.uploads().all,
                0,
                "no file read was offered to MDK"
            );
            let told = desk.harness.files();
            assert_eq!(told.len(), FILES_AT_ONCE, "each file was answered");
            assert!(told.iter().all(|(_, r)| r.is_err()), "none was sent");
            assert_eq!(desk.side.not_sent(), 0, "the chat is told nothing of them");
        }
    }

    // A save that fails while files are being read stops the core where it was, but not before
    // every upload is stopped and every read has returned: none goes on after the core, and none
    // of those files reaches MDK (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_save_still_ends_every_upload_and_read() {
        let failing = Arc::new(AtomicBool::new(false));
        let fail = failing.clone();
        let store = move |dir: &Path| store_in(dir).failing_when(move |_| fail.load(SeqCst)).0;
        let mut desk = Desked::start_with(store, None);
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.reads.send(false).unwrap();
        desk.send_files(&chat, 0, FILES_AT_ONCE);
        until(|| (desk.side.reads().now == FILES_AT_ONCE).then_some(())).await;
        // The disk fills, and the next message read is a save the core cannot make.
        failing.store(true, SeqCst);
        desk.side.say("and then");
        let slow_disk = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            desk.reads.send(true).unwrap();
        });
        let ended = tokio::time::timeout(Duration::from_secs(5), desk.running).await;
        let reading = desk.side.reads().now;
        slow_disk.await.unwrap();
        let ran = ended.expect("the core ends once the reads have").unwrap();
        assert_eq!(
            ran,
            Err(UNSAVED.to_string()),
            "the save's error is the core's"
        );
        assert_eq!(reading, 0, "no read goes on after the core");
        assert_eq!(
            desk.side.uploads().all,
            0,
            "no file read was offered to MDK"
        );
    }

    // A read left going when a connector goes holds up no next connector: the core it drove
    // ends at once, the next is served while the read goes on, and the read, once it returns,
    // reaches no MDK. It still holds its permit until then, so the reads under way stay bounded
    // across connectors (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_left_going_holds_up_no_next_connector() {
        let reads = Arc::new(tokio::sync::Semaphore::new(FILES_AT_ONCE));
        let mut desk = Desked::start_with(store_in, Some(reads.clone()));
        desk.open.send(true).unwrap();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.reads.send(false).unwrap();
        desk.send_files(&chat, 0, 1);
        until(|| (desk.side.reads().now == 1).then_some(())).await;
        // The connector goes.
        desk.harness.end();
        let ended = tokio::time::timeout(Duration::from_secs(2), &mut desk.running).await;
        ended
            .expect("the core ends with the read still going")
            .unwrap()
            .unwrap();
        assert_eq!(desk.side.reads().now, 1, "the read goes on");
        let earlier = desk.harness.clone();
        let mut desk = desk.again(reads.clone());
        desk.side.say("still there?");
        let prompt = desk.prompted().await;
        assert_eq!(prompt.text, "still there?");
        assert_eq!(
            reads.available_permits(),
            FILES_AT_ONCE - 1,
            "the read holds its permit"
        );
        // The disk comes back: the read returns, and its file goes nowhere.
        desk.reads.send(true).unwrap();
        until(|| (desk.side.reads().now == 0).then_some(())).await;
        until(|| (reads.available_permits() == FILES_AT_ONCE).then_some(())).await;
        assert_eq!(
            desk.side.uploads().all,
            0,
            "the file read was not offered to MDK"
        );
        let told = earlier.files();
        assert!(
            matches!(told.as_slice(), [(_, Err(_))]),
            "the driver it was for heard it failed: {told:?}"
        );
        // The next connector's files go as ever.
        desk.send_files(&prompt.chat.id, 1, 1);
        let told = desk.told(1).await;
        assert!(told[0].1.is_ok(), "its file was sent: {told:?}");
        assert_eq!(desk.side.uploads().all, 1);
        let _ = desk.stop.send(Instant::now());
        tokio::time::timeout(Duration::from_secs(5), desk.running)
            .await
            .expect("the core ends in time")
            .unwrap()
            .unwrap();
    }

    /// A connector on the socket, as the test plays it: it has given its hello.
    struct Connector {
        lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
        write: tokio::net::unix::OwnedWriteHalf,
    }

    impl Connector {
        /// A connector and the core's driver for it, greeted.
        async fn greeted() -> (Self, SocketDriver) {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            const TOKEN: &str = "0123456789abcdef0123456789abcdef";
            let (core, connector) = tokio::net::UnixStream::pair().unwrap();
            let (read, mut write) = connector.into_split();
            let hello = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "hello",
                "params": {"protocol": crate::socket::PROTOCOL, "token": TOKEN,
                "harness": {"name": "script"}, "connector": {"name": "script", "version": "0"},
                "capabilities": {"interrupt": false, "mid_turn": "queue", "sessions": "core",
                    "resume": false, "approvals": false, "files_in": "none",
                    "approval_commands": []}}});
            write
                .write_all(format!("{hello}\n").as_bytes())
                .await
                .unwrap();
            let driver = SocketDriver::greet(core, TOKEN, "agent").await.unwrap();
            let mut lines = tokio::io::BufReader::new(read).lines();
            lines
                .next_line()
                .await
                .unwrap()
                .expect("the core's answer to the hello");
            (Self { lines, write }, driver)
        }

        /// The chat of the next prompt the core sends, and the prompt's id.
        async fn prompted(&mut self) -> (String, serde_json::Value) {
            loop {
                let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
                    .await
                    .expect("a prompt in time")
                    .unwrap()
                    .expect("the connection is open");
                let message: serde_json::Value = serde_json::from_str(&line).unwrap();
                if message["method"] == "prompt" {
                    let chat = message["params"]["chat"]["id"].as_str().unwrap();
                    return (chat.into(), message["id"].clone());
                }
            }
        }

        /// The connector takes the request `id`.
        async fn take(&mut self, id: serde_json::Value) {
            use tokio::io::AsyncWriteExt;
            let taken = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {}});
            self.write
                .write_all(format!("{taken}\n").as_bytes())
                .await
                .unwrap();
        }

        /// The connector asks the core to send `path` to `chat`, under its id `id`.
        async fn send_file(&mut self, id: i64, chat: &str, path: &std::path::Path) {
            use tokio::io::AsyncWriteExt;
            let ask = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "send_file",
                "params": {"chat": chat, "path": path}});
            self.write
                .write_all(format!("{ask}\n").as_bytes())
                .await
                .unwrap();
        }
    }

    // A connector that sends a file to send, and then more than the core holds for it while a
    // prompt waits, is given up; what it sent still reaches the core, but no file reaches MDK
    // once it is given up, not even one it asked for before: the chat is told that file was not
    // sent (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_file_starts_after_a_connector_is_given_up() {
        use tokio::io::AsyncWriteExt;
        let (mut connector, driver) = Connector::greeted().await;
        let desk = OnDesk::start(driver);
        desk.open.send(true).unwrap();
        desk.side.say("go");
        // It never takes the prompt.
        let (chat, _) = connector.prompted().await;
        connector.send_file(2, &chat, &desk.notes()).await;
        let event = |chat: Option<&str>, text: String| {
            let event = serde_json::json!({"jsonrpc": "2.0", "method": "event", "params": {
                "chat": chat, "item": "i", "type": "notice", "state": "done", "title": "t",
                "text": text, "body": {"kind": "warning"}, "native": {"kind": "k", "payload": {}}}});
            format!("{event}\n")
        };
        // One for the chat, which the core sends there, and then the flood.
        let mut write = connector.write;
        let said = event(Some(&chat), "working".into());
        write.write_all(said.as_bytes()).await.unwrap();
        let line = event(None, "x".repeat(1024 * 1024));
        let flooding =
            tokio::spawn(async move { while write.write_all(line.as_bytes()).await.is_ok() {} });
        let side = desk.side.clone();
        desk.ended().await;
        flooding.await.unwrap();
        assert_eq!(side.reads().all, 0, "the file was not read");
        assert_eq!(side.uploads().all, 0, "nor offered to MDK");
        assert_eq!(side.not_sent(), 1, "the chat is told it was not sent");
    }

    // A connector the core gives up while it answers how a file went, since the connector stopped
    // reading, starts no upload of the files still waiting: those were never offered, and the
    // chat is told they were not sent (D-145).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_waiting_does_not_start_once_its_connector_is_given_up() {
        let (mut connector, driver) = Connector::greeted().await;
        let desk = OnDesk::start(driver);
        desk.side.say("go");
        let (chat, prompt) = connector.prompted().await;
        connector.take(prompt).await;
        let files = FILES_AT_ONCE as i64 + 1;
        for id in 2..2 + files {
            connector.send_file(id, &chat, &desk.notes()).await;
        }
        until(|| (desk.side.uploads().now == FILES_AT_ONCE).then_some(())).await;
        // It reads nothing more, so the core cannot tell it how its files went.
        let Connector { lines, write } = connector;
        let read = lines.into_inner().into_inner();
        let stream = read.reunite(write).unwrap().into_std().unwrap();
        stream.shutdown(std::net::Shutdown::Read).unwrap();
        desk.open.send(true).unwrap();
        let side = desk.side.clone();
        desk.ended().await;
        drop(stream);
        assert_eq!(
            side.reads().all,
            FILES_AT_ONCE,
            "only the first files were read"
        );
        assert_eq!(side.uploads().all, FILES_AT_ONCE, "and offered");
        assert_eq!(side.not_sent(), 1, "the chat is told the last was not sent");
    }

    /// Something a [`slowed`] harness was handed: its kind, and the chat of a prompt.
    type Seen = (&'static str, Option<marmot_agent_driver::ChatId>);

    /// A harness that takes everything at once but the prompt `go`, which it takes only after
    /// `slow`, and what it is handed.
    fn slowed(slow: Duration) -> (Scripted, Script, mpsc::UnboundedReceiver<Seen>) {
        let (driver, harness) = scripted("slowed", plain());
        let (seen_out, seen) = mpsc::unbounded_channel();
        let driver = driver.takes(move |handed| {
            let (kind, chat) = match handed {
                Handed::Prompt(prompt) if prompt.text == "go" => ("slow", Some(&prompt.chat.id)),
                Handed::Prompt(prompt) => ("prompt", Some(&prompt.chat.id)),
                Handed::Control(_) => ("control", None),
                Handed::Answer(_) | Handed::File(..) => return Takes::Now,
            };
            let _ = seen_out.send((kind, chat.cloned()));
            match kind {
                "slow" => Takes::After(slow),
                _ => Takes::Now,
            }
        });
        (driver, harness, seen)
    }

    // Review of #198: when a control was overdue, the `no_effect` net took what the driver had
    // ready, to read before it settled, and a stop that came then dropped the files among them:
    // the driver was never told how they went, nor the chat that they were not sent (D-145).
    // Here a control waits past its deadline while a prompt holds the core, the agent asks to
    // send files meanwhile, and the core is asked to stop a few of its waits after the prompt. The
    // prompts before shift where in the loop's turn the core comes out of the slow prompt, so the
    // tick, the driver's files and the stop meet in many orders: the core has none of the files
    // yet, or a few, with or without one it took to look at. Every file the driver handed over is
    // answered.
    #[tokio::test(start_paused = true)]
    async fn a_stop_as_the_net_looks_answers_every_file_handed_over() {
        let asked = FILES_AT_ONCE + 3;
        let slow = Duration::from_secs(150);
        for after in 0..2 * WAITS {
            let before = after % WAITS;
            let (driver, harness, mut seen) = slowed(slow);
            let desk = OnDesk::start(driver);
            for n in 0..before {
                desk.side.say(&format!("hi {n}"));
                assert_eq!(recv_in_time(&mut seen).await.0, "prompt");
            }
            desk.side.ask_in("g", Asked::NewSession);
            assert_eq!(recv_in_time(&mut seen).await.0, "control");
            desk.side.say("go");
            let (kind, chat) = recv_in_time(&mut seen).await;
            assert_eq!(kind, "slow");
            for n in 0..asked {
                harness.emit(Output::SendFile(SendFile {
                    id: format!("f{n}"),
                    chat: chat.clone().unwrap(),
                    path: desk.notes(),
                }));
            }
            tokio::time::sleep(slow).await;
            for _ in 0..after {
                tokio::task::yield_now().await;
            }
            let took = stopped(desk.stop, desk.running).await;
            assert!(
                took <= stop::CORE,
                "{before} before, {after} after: {took:?}"
            );
            let handed = harness.taken.lock().unwrap().count;
            let told = harness.files();
            assert_eq!(
                told.len(),
                handed,
                "{before} before, {after} after: each file handed over is answered: {told:?}"
            );
            assert!(told.iter().all(|(_, r)| r.is_err()), "none was sent");
            assert_eq!(
                desk.side.not_sent(),
                handed - desk.side.uploads().all,
                "{before} before, {after} after: the chat hears of each file never offered"
            );
        }
    }

    /// The agent's words `n` in `chat`, as a driver hands them over.
    fn words(chat: marmot_agent_driver::ChatId, n: u64) -> Output {
        let header = marmot_agent_events::Header {
            harness: "test".into(),
            session: Some("s1".into()),
            turn: None,
            subagent: None,
            item: format!("w{n}").into(),
            seq: n,
            state: marmot_agent_events::State::Done,
            title: "words".into(),
            text: format!("word {n}"),
        };
        let body = marmot_agent_events::Body::Message(Default::default());
        Output::Event(marmot_agent_driver::Emitted {
            event: marmot_agent_events::AgentEvent::new(header, body, None).unwrap(),
            chat: Some(chat),
            prompts: Vec::new(),
            settles: Vec::new(),
        })
    }

    // Review of #198: on a stop, the core reads the output the net held to look at, and a save that
    // failed then returned at once, before the files were ended, so a file being read went on after
    // the core (D-145). Here a file is being read, a control waits past its deadline while a prompt
    // holds the core, the agent says something meanwhile, which reached the driver in time, the
    // disk fills, and the core is asked to stop a few of its waits after the prompt, in many orders
    // as above. However it ends, it waits for the read, the read's file reaches no MDK, and the
    // driver hears that it was not sent. And the chat is not told that nothing came of the control:
    // what reached the driver in time is read first.
    #[tokio::test(start_paused = true)]
    async fn a_failed_save_of_what_the_net_held_as_the_core_stops_still_ends_every_read() {
        let slow = Duration::from_secs(150);
        let mut full = 0;
        for after in 0..2 * WAITS {
            let before = 1 + after % WAITS;
            // The disk fills as the agent's words are kept: only taking them fails.
            let words_kept = |saved: &Saved| {
                let rows = saved.rows().unwrap();
                rows.iter().any(|(.., value)| value.contains("\"w1\""))
            };
            let mut failed = Arc::default();
            let store = |dir: &Path| {
                let (store, has) = store_in(dir).failing_when(words_kept);
                failed = has;
                store
            };
            let (driver, harness, mut seen) = slowed(slow);
            let driver = driver.arrived_at(Instant::now().into_std());
            let desk = OnDesk::start_with(driver, store, None);
            desk.reads.send(false).unwrap();
            desk.side.say("hi 0");
            let (kind, chat) = recv_in_time(&mut seen).await;
            assert_eq!(kind, "prompt");
            let chat = chat.unwrap();
            harness.emit(Output::SendFile(SendFile {
                id: "f0".into(),
                chat: chat.clone(),
                path: desk.notes(),
            }));
            desk.side.a_read_begins().await;
            for n in 1..before {
                desk.side.say(&format!("hi {n}"));
                assert_eq!(recv_in_time(&mut seen).await.0, "prompt");
            }
            desk.side.ask_in("g", Asked::NewSession);
            assert_eq!(recv_in_time(&mut seen).await.0, "control");
            desk.side.say("go");
            assert_eq!(recv_in_time(&mut seen).await.0, "slow");
            // The net takes the second to look at once the core has read the first.
            harness.emit(words(chat.clone(), 2));
            harness.emit(words(chat, 1));
            // A read under way keeps the paused clock from moving on by itself.
            tokio::time::advance(slow).await;
            for _ in 0..after {
                tokio::task::yield_now().await;
            }
            let failed_before = failed.load(SeqCst);
            let _ = desk.stop.send(Instant::now());
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            assert!(
                !desk.running.is_finished(),
                "{before} before, {after} after: a read went on after the core"
            );
            desk.reads.send(true).unwrap();
            let ran = tokio::time::timeout(stop::LIMIT, desk.running)
                .await
                .expect("the core ends in time")
                .unwrap();
            assert!(
                ran.is_ok() || ran == Err(UNSAVED.to_string()),
                "{before} before, {after} after: {ran:?}"
            );
            full += usize::from(ran.is_err() && !failed_before);
            let no_effect = |told: &String| told.starts_with("The agent took this, but nothing");
            assert!(
                !desk.side.notices().iter().any(no_effect),
                "{before} before, {after} after: what came in time is read first"
            );
            assert_eq!(desk.side.reads().now, 0, "the read has returned");
            assert_eq!(desk.side.uploads().all, 0, "its file reaches no MDK");
            let told = harness.files();
            assert!(
                matches!(told.as_slice(), [(_, Err(_))]),
                "{before} before, {after} after: the driver hears that it was not sent: {told:?}"
            );
        }
        assert!(full > 0, "a save failed as the core stopped");
    }

    /// Asks a core to stop, waits for it to end, for no longer than the whole stop may take, and
    /// says how long it took.
    async fn stopped(
        stop: tokio::sync::oneshot::Sender<Instant>,
        running: tokio::task::JoinHandle<Result<(), String>>,
    ) -> Duration {
        let asked = Instant::now();
        let _ = stop.send(Instant::now());
        tokio::time::timeout(stop::LIMIT, running)
            .await
            .expect("the core ends in time")
            .unwrap()
            .unwrap();
        asked.elapsed()
    }

    /// A turn the agent works on in `chat`, as a driver hands it over.
    fn working(chat: &marmot_agent_driver::ChatId) -> Output {
        shown(chat, "t1", 1, State::Running, Vec::new())
    }

    /// The turn `turn` in `chat`, for `prompts`, in one of its states, as a driver hands it over:
    /// event `seq`.
    fn shown(
        chat: &marmot_agent_driver::ChatId,
        turn: &str,
        seq: u64,
        state: State,
        prompts: Vec<marmot_agent_driver::MessageId>,
    ) -> Output {
        let header = marmot_agent_events::Header {
            harness: "test".into(),
            session: Some("s1".into()),
            turn: Some(turn.into()),
            subagent: None,
            item: turn.into(),
            seq,
            state,
            title: "turn".into(),
            text: "at work".into(),
        };
        let body = marmot_agent_events::Body::Turn(marmot_agent_events::body::Turn {
            started_by: marmot_agent_events::body::StartedBy::User,
            duration_ms: None,
            usage: None,
        });
        Output::Event(marmot_agent_driver::Emitted {
            event: marmot_agent_events::AgentEvent::new(header, body, None).unwrap(),
            chat: Some(chat.clone()),
            prompts,
            settles: Vec::new(),
        })
    }

    /// The session `s1` of `chat`, as a driver hands it over: event `seq`, with the words `text`,
    /// the effect of `settles`.
    fn session_shown(
        chat: &marmot_agent_driver::ChatId,
        seq: u64,
        text: &str,
        settles: Vec<marmot_agent_driver::RequestId>,
    ) -> Output {
        let header = marmot_agent_events::Header {
            harness: "test".into(),
            session: Some("s1".into()),
            turn: None,
            subagent: None,
            item: "s1".into(),
            seq,
            state: State::Running,
            title: "session".into(),
            text: text.into(),
        };
        let body = marmot_agent_events::Body::Session(Default::default());
        Output::Event(marmot_agent_driver::Emitted {
            event: marmot_agent_events::AgentEvent::new(header, body, None).unwrap(),
            chat: Some(chat.clone()),
            prompts: Vec::new(),
            settles,
        })
    }

    /// What the next core on `side`, with its state in `dir`, hands its driver within a second. It
    /// subscribes in second 9, after all that was said before. MDK announces that once more, which
    /// has nothing read again.
    async fn handed_next(side: &Mdk, config: &Config, dir: &Path) -> Vec<String> {
        let (driver, _, mut prompts, _) = hand();
        let core = Core::new(side.clone(), driver, config, store_in(dir)).unwrap();
        let (stop, running) = run_core(core, 9);
        for group in side.groups().unwrap() {
            for message in side.stored(&group, 0, PAGE).unwrap().messages {
                side.announce(Live::Message(Message {
                    order: None,
                    ..message
                }));
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        stopped(stop, running).await;
        let mut handed = Vec::new();
        while let Some(prompt) = prompts.recv().await {
            handed.push(prompt.text);
        }
        handed
    }

    /// How many sends the state in `dir` holds for the next start.
    fn left_on_disk(dir: &Path) -> usize {
        let rows = store_in(dir).load().unwrap().rows().unwrap();
        rows.iter().filter(|(kind, ..)| *kind == "send").count()
    }

    // #472. The core ends in its part of the stop's time though MDK takes none of its sends,
    // whether it keeps them queued or never answers, in several chats at once. What the stop
    // closes is saved before the core ends, and the next start sends all that was left, once and
    // in order.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_in_time_with_sends_mdk_never_takes() {
        const CHATS: [&str; 3] = ["a", "b", "c"];
        for how in [Sends::Queue, Sends::Silent] {
            let mut desk = Desked::start();
            let mut chats = Vec::new();
            for group in CHATS {
                desk.side.say_in(group, "go");
                let chat = desk.prompted().await.chat.id;
                desk.harness.emit(working(&chat));
                chats.push(chat);
            }
            let posted = |side: &Mdk, n| CHATS.iter().all(|g| side.posted_in(g).len() == n);
            until(|| posted(&desk.side, 1).then_some(())).await;
            desk.side.sends(Sends::Queue);
            for chat in &chats {
                desk.harness.emit(words(chat.clone(), 2));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            desk.side.sends(how);
            tokio::time::sleep(Duration::from_secs(1)).await;
            let took = stopped(desk.stop, desk.running).await;
            assert!(took <= stop::CORE, "{how:?}: {took:?}");
            assert!(posted(&desk.side, 1), "{how:?}: MDK took nothing more");
            assert_eq!(
                left_on_disk(desk.state.path()),
                2 * CHATS.len(),
                "{how:?}: the words and the close of each chat's turn are saved"
            );

            desk.side.recovers();
            let store = store_in(desk.state.path());
            let (driver, ..) = hand();
            let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
            tokio::time::sleep(Duration::from_secs(1)).await;
            let took = stopped(stop, running).await;
            assert_eq!(took, Duration::ZERO, "{how:?}: nothing holds it up");
            assert_eq!(left_on_disk(desk.state.path()), 0, "{how:?}: nothing left");
            for group in CHATS {
                assert_eq!(
                    desk.side.posted_in(group),
                    [
                        "t1 Running: at work",
                        "words: word 2",
                        "t1 Cancelled: at work"
                    ],
                    "{how:?}: each once, in order"
                );
            }
            let sent = desk.side.answered();
            let tokens: HashSet<&str> = sent.iter().map(|sent| sent.token.mdk.as_str()).collect();
            assert_eq!(tokens.len(), sent.len(), "{how:?}: no token twice");
        }
    }

    // #472. A stop while the core still reads what arrived as it was down ends it at once, though
    // MDK never says what the first of those messages is. What the core had not read waits for
    // the next start, which hands each message over once.
    #[tokio::test(start_paused = true)]
    async fn a_stop_during_the_first_catch_up_ends_in_time() {
        let mut desk = Desked::start();
        for group in ["a", "b"] {
            desk.side.say_in(group, "go");
            assert_eq!(desk.prompted().await.text, "go");
        }
        stopped(desk.stop, desk.running).await;
        desk.side.said_in("a", "one", 1);
        desk.side.said_in("b", "two", 1);

        desk.side.unreadable();
        let store = store_in(desk.state.path());
        let (driver, _, mut prompts, _) = hand();
        let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(stopped(stop, running).await, Duration::ZERO);
        assert!(prompts.recv().await.is_none(), "nothing was handed over");

        desk.side.recovers();
        let handed = handed_next(&desk.side, &desk.config, desk.state.path()).await;
        assert_eq!(handed, ["one", "two"]);
    }

    // #472. A stop may come before the core has read a chat it has no mark for, as after an
    // import, or before it has read anything. What is history there stays what it was when that
    // core subscribed: the next one hands over what arrived since, once, and nothing older
    // (D-111).
    #[tokio::test(start_paused = true)]
    async fn what_an_early_stop_leaves_unread_is_not_taken_for_history() {
        for reads in [false, true] {
            let desk = Desked::start();
            stopped(desk.stop, desk.running).await;
            for group in ["a", "b"] {
                desk.side.said_in(group, "old", 1);
            }

            desk.side.unreadable();
            let store = store_in(desk.state.path());
            let (driver, _, mut prompts, _) = hand();
            let core = Core::new(desk.side.clone(), driver, &desk.config, store).unwrap();
            let (stop, running) = run_core(core, 5);
            for (group, words) in [("a", "one"), ("b", "two")] {
                let message = desk.side.said_in(group, words, 6);
                desk.side.announce(Live::Message(message));
            }
            if reads {
                // It is at the first new message, and has not looked at the second chat.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            stopped(stop, running).await;
            assert!(prompts.recv().await.is_none(), "nothing was handed over");

            desk.side.recovers();
            let handed = handed_next(&desk.side, &desk.config, desk.state.path()).await;
            assert_eq!(handed, ["one", "two"], "stopped as it reads: {reads}");
        }
    }

    // #472. A core that sees its stop when the time is over, as after a save on a slow disk, still
    // closes and saves what is open, but begins no send: that waits for the next start.
    #[tokio::test(start_paused = true)]
    async fn a_stop_seen_when_its_time_is_over_begins_no_send() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.harness.emit(working(&chat));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let before = desk.side.posted_in("g");

        let _ = desk.stop.send(Instant::now() - stop::CORE);
        desk.running.await.unwrap().unwrap();
        assert_eq!(desk.side.posted_in("g"), before);
        assert_eq!(left_on_disk(desk.state.path()), 1, "the turn's end");

        let handed = handed_next(&desk.side, &desk.config, desk.state.path()).await;
        assert!(handed.is_empty(), "{handed:?} was handed over again");
        let after = desk.side.posted_in("g").split_off(before.len());
        assert_eq!(after, ["t1 Cancelled: at work"]);
    }

    // #472. A stop waits a moment for a request the driver has not answered yet. One answered in
    // that time was taken, and nobody is told anything. After it the core gives up the request and
    // the driver together (D-066), and tells the sender that the message may not have arrived.
    // Either way the core ends in time, reads nothing more for the driver, and never hands that
    // message over again (D-037).
    #[tokio::test(start_paused = true)]
    async fn a_stop_waits_a_moment_for_a_request_and_gives_it_up_with_the_driver() {
        let moment = Duration::from_millis(500);
        for (slow, takes) in [
            (moment, moment),
            (Duration::from_secs(86_400), stop::DRIVER),
        ] {
            let (driver, _, mut seen) = slowed(slow);
            let desk = OnDesk::start(driver);
            desk.side.say("go");
            assert_eq!(recv_in_time(&mut seen).await.0, "slow");
            desk.side.say("next");
            assert_eq!(stopped(desk.stop, desk.running).await, takes);
            assert!(seen.recv().await.is_none(), "the driver is given no more");
            let told = desk.side.notices();
            let lost = |n: &String| n.starts_with("Your message may not have been passed");
            assert_eq!(told.iter().filter(|n| lost(n)).count(), told.len());
            assert_eq!(told.len(), usize::from(slow > moment), "{told:?}");

            let store = store_in(desk.state.path());
            let (driver, _, mut prompts, _) = hand();
            let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
            assert_eq!(recv_in_time(&mut prompts).await.text, "next");
            stopped(stop, running).await;
            assert!(prompts.recv().await.is_none(), "and nothing else");
        }
    }

    // #472. A driver that never takes how a file went is given up with that request a moment later
    // (D-066), and the core goes on to send what is left in the time it still has.
    #[tokio::test(start_paused = true)]
    async fn a_stop_gives_up_a_driver_that_never_takes_how_a_file_went() {
        let (driver, harness) = scripted("deaf", plain());
        let (seen_out, mut seen) = mpsc::unbounded_channel();
        let desk = OnDesk::start(driver.takes(move |handed| match handed {
            Handed::Prompt(prompt) => {
                let _ = seen_out.send(prompt.chat.id.clone());
                Takes::Now
            }
            _ => Takes::Never,
        }));
        desk.side.say("hi");
        let chat = recv_in_time(&mut seen).await;
        harness.emit(working(&chat));
        harness.emit(Output::SendFile(SendFile {
            id: "f0".into(),
            chat,
            path: desk.notes(),
        }));
        until(|| (desk.side.uploads().all == 1).then_some(())).await;
        desk.side.sends(Sends::Queue);

        let asked = Instant::now();
        let _ = desk.stop.send(Instant::now());
        assert_eq!(seen.recv().await, None, "the driver is given up");
        assert_eq!(asked.elapsed(), stop::DRIVER);
        assert!(!desk.running.is_finished(), "the core still sends");
        desk.side.recovers();
        let ran = tokio::time::timeout(stop::CORE, desk.running).await;
        ran.expect("the core ends in time").unwrap().unwrap();
        assert_eq!(
            desk.side.posted_in("g"),
            ["t1 Running: at work", "t1 Cancelled: at work"]
        );
    }

    // #472, D-199. When nothing holds it up, a stop takes no time, and "Stopped" goes out before
    // the core ends, after what the stop closes.
    #[tokio::test(start_paused = true)]
    async fn a_stop_that_nothing_holds_up_says_stopped_last() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.harness.emit(working(&chat));
        tokio::time::sleep(2 * START_GRACE).await;
        assert_eq!(stopped(desk.stop, desk.running).await, Duration::ZERO);
        let posted = desk.side.posted_in("g");
        let [.., closed, last] = posted.as_slice() else {
            panic!("{posted:?}");
        };
        assert_eq!(closed, "t1 Cancelled: at work");
        assert!(last.ends_with(" Done: Stopped"), "{posted:?}");
    }

    // #472, D-199. A core that crashed leaves its chat showing it as running. The next one is
    // stopped as it starts, while MDK holds up its first send, so before it has looked at who is in
    // its chats. "Stopped" is kept for that chat all the same, and goes out at the start after.
    #[tokio::test(start_paused = true)]
    async fn a_stop_as_the_core_starts_says_stopped_where_it_shows_as_running() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        tokio::time::sleep(2 * START_GRACE).await;
        desk.side.sends(Sends::Queue);
        desk.harness.emit(words(chat, 1));
        tokio::time::sleep(Duration::from_secs(1)).await;
        desk.running.abort();
        assert!(desk.running.await.unwrap_err().is_cancelled());

        desk.side.sends(Sends::Silent);
        let store = store_in(desk.state.path());
        let (driver, ..) = hand();
        let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(stopped(stop, running).await, stop::CORE);

        desk.side.recovers();
        let store = store_in(desk.state.path());
        let (driver, ..) = hand();
        let (stop, running) = run_on_desk(&desk.side, &desk.config, store, driver, None);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let posted = desk.side.posted_in("g");
        let [.., running_said, said, last] = posted.as_slice() else {
            panic!("{posted:?}");
        };
        assert!(running_said.ends_with(" Done: Running"), "{posted:?}");
        assert_eq!(said, "words: word 1");
        assert!(last.ends_with(" Done: Stopped"), "{posted:?}");
        stopped(stop, running).await;
    }

    // D-199. A core whose driver ended by itself was not stopped, and does not say it was: its
    // status goes stale.
    #[tokio::test(start_paused = true)]
    async fn a_core_whose_driver_ended_does_not_say_stopped() {
        let mut desk = Desked::start();
        desk.side.say("go");
        desk.prompted().await;
        tokio::time::sleep(2 * START_GRACE).await;
        desk.harness.end();
        let ran = tokio::time::timeout(stop::LIMIT, desk.running).await;
        ran.expect("the core ends").unwrap().unwrap();
        let posted = desk.side.posted_in("g");
        let last = posted.last().unwrap();
        assert!(last.ends_with(" Done: Running"), "{posted:?}");
    }

    // #489. A harness that did not start is an error that says why. A stop of the service takes the
    // harness too, and the core can see that before it hears of the stop: heard of within a moment,
    // it is none.
    #[tokio::test(start_paused = true)]
    async fn a_harness_that_does_not_start_is_an_error_unless_a_stop_took_it() {
        let silent = "Pi could not be started: it did not answer in time".to_string();
        for (stopped_after, expected) in [(None, Err(silent)), (Some(STOP_HEARD / 2), Ok(None))] {
            let (tell, asked) = tokio::sync::watch::channel(None);
            let starting = async { Err::<(), _>(Unstarted::Silent) };
            let started =
                tokio::spawn(async move { start_harness(&Stop(asked), "Pi", starting).await });
            if let Some(after) = stopped_after {
                tokio::time::sleep(after).await;
                tell.send_replace(Some(Instant::now()));
            }
            assert_eq!(started.await.unwrap(), expected, "{stopped_after:?}");
        }
    }

    // #489. A harness that went by itself ends the core with a failure that says how. A stop of the
    // service takes the harness too, and the core can see that before it hears of the stop: heard
    // of within a moment, it is no failure. A connector that went away is none either: its driver
    // has nothing to say of a harness.
    #[tokio::test(start_paused = true)]
    async fn a_harness_that_goes_by_itself_is_a_failure_unless_a_stop_took_it() {
        let given_up = "the harness stopped answering, so the core stopped".to_string();
        for (exit, stopped_after, expected) in [
            (Some(Exit::GivenUp), None, Err(given_up)),
            (Some(Exit::GivenUp), Some(STOP_HEARD / 2), Ok(())),
            (None, None, Ok(())),
        ] {
            let (driver, harness, ..) = hand();
            let desk = OnDesk::start(driver.exits(exit));
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(!desk.running.is_finished());
            harness.end();
            if let Some(after) = stopped_after {
                tokio::time::sleep(after).await;
                desk.stop.send(Instant::now()).unwrap();
            }
            let ran = tokio::time::timeout(stop::LIMIT, desk.running).await;
            let ran = ran.expect("the core ends").unwrap();
            assert_eq!(ran, expected, "{exit:?}, a stop after {stopped_after:?}");
        }
    }

    // #489. A harness that went stays the reason the core ended, also when what the core closes
    // after it cannot be saved.
    #[tokio::test(start_paused = true)]
    async fn a_harness_that_goes_stays_the_reason_when_the_last_save_fails() {
        let failing = Arc::new(AtomicBool::new(false));
        let fail = failing.clone();
        let store = move |dir: &Path| store_in(dir).failing_when(move |_| fail.load(SeqCst)).0;
        let (driver, harness, mut prompts, _) = hand();
        let desk = OnDesk::start_with(driver.exits(Some(Exit::GivenUp)), store, None);
        desk.side.say("go");
        let chat = prompts.recv().await.unwrap().chat.id;
        harness.emit(working(&chat));
        until(|| (desk.side.posted_in("g").len() == 1).then_some(())).await;
        failing.store(true, SeqCst);
        harness.end();
        let ran = tokio::time::timeout(stop::LIMIT, desk.running).await;
        let ran = ran.expect("the core ends").unwrap();
        let why = "the harness stopped answering, so the core stopped";
        assert_eq!(ran, Err(why.into()));
    }

    // #489. What the driver has for the log when a stop comes is logged first: it can be up to ten
    // seconds old, such as why a chat's Pi went before somebody restarted the agent for it. Half a
    // second into the stop, it can be what the stop itself did to the harness, and is not logged.
    #[tokio::test(start_paused = true)]
    async fn a_stop_loses_no_note_from_before_it() {
        for (asked_before, left) in [(Duration::ZERO, 0), (STOP_HEARD, 1)] {
            let (driver, harness, ..) = hand();
            let desk = OnDesk::start(driver);
            tokio::time::sleep(Duration::from_secs(1)).await;
            harness.notes.lock().unwrap().push(Note::Unknown(None));
            desk.stop.send(Instant::now() - asked_before).unwrap();
            let ran = tokio::time::timeout(stop::LIMIT, desk.running).await;
            ran.expect("the core ends").unwrap().unwrap();
            let unlogged = harness.notes.lock().unwrap().len();
            assert_eq!(unlogged, left, "a stop asked for {asked_before:?} ago");
        }
    }

    // #489. Once MDK has ended, nothing more can arrive: the core ends, and that is a failure too.
    #[tokio::test(start_paused = true)]
    async fn a_core_whose_mdk_ended_fails() {
        let desk = Desked::start();
        tokio::time::sleep(Duration::from_secs(1)).await;
        desk.side.announce(Live::Closed);
        let ran = tokio::time::timeout(stop::LIMIT, desk.running).await;
        let ran = ran.expect("the core ends").unwrap();
        assert_eq!(ran, Err("MDK ended, so the core stopped".into()));
    }

    // #472. A core whose driver ended by itself goes on sending what is left for a while. A stop
    // that comes meanwhile ends that in its time, too.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_in_time_after_the_driver_ended() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.harness.emit(working(&chat));
        until(|| (desk.side.posted_in("g").len() == 1).then_some(())).await;
        desk.side.sends(Sends::Queue);
        desk.harness.end();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!desk.running.is_finished(), "MDK may take it yet");
        let took = stopped(desk.stop, desk.running).await;
        assert!(took <= stop::CORE, "{took:?}");
        assert_eq!(left_on_disk(desk.state.path()), 1, "the turn's close");
    }

    // #472. A read of a file that never returns, as from a folder whose disk is gone, does not
    // hold the core past the stop's time: it ends with the program. The driver still hears that
    // the file was not sent, and the read's file reaches no MDK (D-145).
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_in_time_with_a_read_that_never_returns() {
        let mut desk = Desked::start();
        desk.side.say("go");
        let chat = desk.prompted().await.chat.id;
        desk.reads.send(false).unwrap();
        desk.send_files(&chat, 0, 1);
        desk.side.a_read_begins().await;
        let asked = Instant::now();
        let _ = desk.stop.send(Instant::now());
        // A read under way keeps the paused clock from moving on by itself.
        while !desk.running.is_finished() && asked.elapsed() < stop::LIMIT {
            tokio::time::advance(Duration::from_millis(100)).await;
            tokio::task::yield_now().await;
        }
        assert!(desk.running.is_finished(), "the core ends in time");
        assert!(asked.elapsed() <= stop::CORE + Duration::from_millis(200));
        assert_eq!(desk.side.reads().now, 1, "the read still goes on");
        let told = desk.harness.files();
        assert!(matches!(told.as_slice(), [(_, Err(_))]), "{told:?}");
        assert_eq!(desk.side.uploads().all, 0);
    }

    // Review of #198: the `no_effect` net looked whether the driver had anything ready with tokio's
    // budget set aside, so a connector that kept its socket readable with lines that give nothing
    // held that one look, and with it the core: its ticks, what MDK has and a stop all waited. Here
    // a control waits past its deadline while the driver reads such lines without end. The core
    // still hears the owner, and, once the driver goes quiet, the net settles the control, and the
    // core stops. The test runs on a thread of its own, so a core held up fails it and does not
    // hang it.
    #[test]
    fn a_driver_reading_lines_that_give_nothing_holds_up_no_tick_nor_stop() {
        let (done, finished) = std::sync::mpsc::channel();
        let test = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            for before in 0..2 * WAITS {
                runtime.block_on(async {
                    // Once it has taken the control, it reads lines while it is `noisy`. Each read
                    // costs some of tokio's budget, and gives nothing.
                    let noisy = Arc::new(AtomicBool::new(false));
                    let (starts, reads) = (noisy.clone(), noisy.clone());
                    let (seen_out, mut seen) = mpsc::unbounded_channel();
                    let (driver, _) = scripted("noisy", plain());
                    let driver = driver
                        .takes(move |handed| {
                            let words = match handed {
                                Handed::Prompt(prompt) => prompt.text.clone(),
                                _ => {
                                    starts.store(true, SeqCst);
                                    "/new".into()
                                }
                            };
                            let _ = seen_out.send(words);
                            Takes::Now
                        })
                        .first(move || {
                            let reads = reads.clone();
                            Box::pin(async move {
                                while reads.load(SeqCst) {
                                    tokio::task::coop::consume_budget().await;
                                }
                            })
                        });
                    let desk = OnDesk::start(driver);
                    for n in 0..before {
                        desk.side.say(&format!("hi {n}"));
                        assert_eq!(seen.recv().await.unwrap(), format!("hi {n}"));
                    }
                    desk.side.ask_in("g", Asked::NewSession);
                    assert_eq!(seen.recv().await.unwrap(), "/new");
                    // The clock moves on only when told: the core always has more to read.
                    for _ in 0..130 {
                        tokio::time::advance(Duration::from_secs(1)).await;
                    }
                    desk.side.say("still there?");
                    assert_eq!(seen.recv().await.unwrap(), "still there?");
                    noisy.store(false, SeqCst);
                    let settled = || {
                        (desk.side.notices().iter()).any(|n| n.starts_with("The agent took this"))
                    };
                    for _ in 0..30 {
                        if settled() {
                            break;
                        }
                        tokio::time::advance(Duration::from_secs(1)).await;
                    }
                    assert!(
                        settled(),
                        "the net settles the control once the driver is quiet"
                    );
                    // A stop is heard while the driver reads on.
                    noisy.store(true, SeqCst);
                    tokio::time::advance(Duration::from_secs(1)).await;
                    let _ = desk.stop.send(Instant::now());
                    desk.running.await.unwrap().unwrap();
                });
            }
            let _ = done.send(());
        });
        match finished.recv_timeout(Duration::from_secs(30)) {
            Ok(()) => test.join().unwrap(),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                std::panic::resume_unwind(test.join().unwrap_err())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("the core was held up by a driver reading lines that give nothing")
            }
        }
    }

    // Review of #198: a driver that is never idle, whose output keeps reaching the core after a
    // control's deadline, does not hold off the `no_effect` net (D-087, L1): what reached the core
    // after the deadline is not waited for. Here the driver talks for 200 s after it takes a
    // control whose effect it never shows, and has words ready each time the core looks, while
    // the clock moves on two seconds each time the core lets the test run.
    #[tokio::test(start_paused = true)]
    async fn a_driver_never_idle_after_the_deadline_does_not_hold_off_the_net() {
        // Caps what it says, so a broken core that stops yielding between saves fails loudly
        // instead of spinning indefinitely while the paused clock never reaches `ends`.
        const MAX_EVENTS: u64 = 1_000;
        let ends = Instant::now() + Duration::from_secs(200);
        let (driver, harness) = scripted("chatty", plain());
        let (talks_in, mut said) = (Arc::new(Mutex::new(None)), 0);
        let chat = talks_in.clone();
        let driver = driver
            .takes(move |handed| {
                if let Handed::Control(control) = handed
                    && let Action::NewSession { chat, .. } = &control.action
                {
                    *talks_in.lock().unwrap() = Some(chat.id.clone());
                }
                Takes::Now
            })
            .first(move || {
                match chat.lock().unwrap().clone() {
                    Some(_) if Instant::now() >= ends => harness.end(),
                    Some(chat) => {
                        assert!(
                            said < MAX_EVENTS,
                            "the core took {MAX_EVENTS} events without letting the clock move"
                        );
                        said += 1;
                        harness.emit(words(chat, said));
                    }
                    None => {}
                }
                Box::pin(std::future::ready(()))
            });
        let desk = OnDesk::start(driver);
        desk.side.ask_in("g", Asked::NewSession);
        let side = desk.side.clone();
        let mut running = desk.running;
        let mut ended = false;
        for _ in 0..200 {
            tokio::select! {
                ran = &mut running => {
                    ran.unwrap().unwrap();
                    ended = true;
                    break;
                }
                () = tokio::time::advance(Duration::from_secs(2)) => {}
            }
        }
        assert!(ended, "the core ended once the driver stopped");
        let notices = side.notices();
        assert!(
            notices.iter().any(|n| n.starts_with("The agent took this")),
            "the net fired while the driver talked: {notices:?}"
        );
    }

    // Issue #290: opening an existing chat with no saved read mark must recognize peer agents from
    // valid session items already in stored history (`start_of`) and from late-stored historical
    // items (`handle`), while keeping historical chat messages out of the harness and still
    // allowing a peer the owner explicitly listed by key (D-175).
    #[tokio::test]
    async fn stored_history_and_late_stored_session_items_mark_peer_agents() {
        let human = someone();
        let peer_a = PubKey::from("11".repeat(32).as_str());
        let peer_b = PubKey::from("22".repeat(32).as_str());
        let group = GroupKey::from("g");

        let tag = |parts: [&str; 2]| vec![parts[0].to_string(), parts[1].to_string()];
        let session_tags = |fields: &str| {
            vec![
                tag(["v", "1"]),
                tag(["state", "done"]),
                tag(["title", "Session"]),
                tag(["harness", "codex"]),
                tag(["item_id", "core-1"]),
                tag(["seq", "1"]),
                tag(["fields", fields]),
            ]
        };
        let session_fields = r#"{"type":"session","body":{"harness_version":"1","rights":{"prompt":"everyone","approve":"everyone"}}}"#;
        let tool_fields = r#"{"type":"tool","body":{"kind":"shell","name":"sh"}}"#;

        let msg = |received_at: u64, sender: &PubKey, kind: u64, content: &str, tags| Message {
            kind,
            tags,
            ..written(sender, &group, content, received_at)
        };

        let mut edit_session_tags = session_tags(session_fields);
        edit_session_tags.push(tag(["e", &"a".repeat(64)]));

        let initial_stored = vec![
            // Historical chat message: must never reach the harness.
            msg(50, &owner(), 9, "old prompt", Vec::new()),
            // Historical valid session item from peer_a, on the same page before the first new msg.
            msg(
                60,
                &peer_a,
                crate::carrier::ITEM_KIND,
                "",
                session_tags(session_fields),
            ),
            // Historical non-session item from human: must NOT mark human as an agent.
            msg(
                70,
                &human,
                crate::carrier::ITEM_KIND,
                "",
                session_tags(tool_fields),
            ),
            // First new message (> since=100): peer_a mentions the agent.
            msg(105, &peer_a, 9, "from peer a", Vec::new()),
            // Late-stored historical session edit (<= since=100) from peer_b, stored after that.
            msg(
                80,
                &peer_b,
                crate::carrier::EDIT_KIND,
                "",
                edit_session_tags,
            ),
            // New message from peer_b after its late-stored historical session item.
            msg(110, &peer_b, 9, "from peer b", Vec::new()),
            // New message from human (not an agent).
            msg(115, &human, 9, "from human", Vec::new()),
        ];

        let run_case = |prompt_setting: &str, stored: Vec<Message>| {
            let settings = format!("prompt = {prompt_setting}\n");
            let group = group.clone();
            async move {
                let state = tempfile::tempdir().unwrap();
                let config = config(&settings);
                let side = Mdk::new();
                // A direct chat, so every message in it is for the agent.
                side.joins(&group, &[owner()]);
                for message in stored {
                    side.arrives(message);
                }
                let (driver, _, mut prompts_rx, _) = hand();
                let mut core = Core::new(side, driver, &config, store_in(state.path())).unwrap();
                core.since = 100;
                core.catch_up_group(group).await.unwrap();
                let mut got = Vec::new();
                while let Ok(prompt) = prompts_rx.try_recv() {
                    got.push(prompt.text);
                }
                got
            }
        };

        // With `prompt = "everyone"`, peer_a and peer_b are recognized from history and ignored;
        // the old historical chat message is ignored; human's new message reaches the harness.
        let got = run_case("\"everyone\"", initial_stored.clone()).await;
        assert_eq!(got, vec!["from human"]);

        // When the owner explicitly lists peer_a by key, peer_a's new message still reaches the
        // harness even though peer_a's session item was recognized from history.
        let listed = format!("{{ people = [\"{}\"] }}", peer_a.as_str());
        let got_listed = run_case(&listed, initial_stored).await;
        assert_eq!(got_listed, vec!["from peer a"]);
    }

    #[tokio::test]
    async fn reinit_migrates_group_state_without_replaying_prompts() {
        let [old, new] = [1, 2].map(group);
        let state = tempfile::tempdir().unwrap();
        let config = config(&format!("full_activity = [\"{}\"]\n", old.as_str()));
        let side = Mdk::with(&[owner()]);
        side.owner_writes(&old, "before reinit", 110);
        let (driver, _, mut prompts_rx, _) = hand();
        let mut core = Core::new(side.clone(), driver, &config, store_in(state.path())).unwrap();
        core.since = 100;

        // Establish read mark and chat_id on the classical predecessor group.
        core.catch_up_group(old.clone()).await.unwrap();
        let first = prompts_rx.try_recv().unwrap();
        assert_eq!(first.text, "before reinit");
        let chat_id = first.chat.clone();
        assert_eq!(core.mark(&old), Some(1));

        // An unread message from before the ReInit (place 2) is stitched into `new`'s timeline
        // ahead of a new message in `new` (place 3).
        side.joins(&new, &[owner()]);
        side.owner_writes(&old, "unread before reinit", 115);
        side.owner_writes(&new, "after reinit", 120);

        // 1. Simulate a stale predecessor read where ReInit completes between lineage_head and
        //    stored(), and MDK cannot say from then on what became of `old`: catch_up_group(old)
        //    sees a row keyed by `new`, must NOT advance `read[old]` past places 2 and 3, and
        //    queues `new` for catch-up instead.
        let (mdk, from, to) = (side.clone(), old.clone(), new.clone());
        let mut moved = false;
        side.goes(move |call| match call {
            Call::Stored if !moved => {
                moved = true;
                mdk.moves(&from, &to);
                Goes::Well
            }
            Call::Head(group) if moved && **group == from => Goes::NotNow,
            _ => Goes::Well,
        });
        core.catch_up_group(old.clone()).await.unwrap();
        assert_eq!(core.mark(&old), Some(1));
        assert!(prompts_rx.try_recv().is_err());
        assert!(core.conversation.progress(&new).unwrap().behind);

        // 2. Simulate a transient NotNow on lineage_head(old): show_rights() must defer rather
        //    than minting a fresh chat_id for `new`, and catch_up_group(new) must defer rather
        //    than calling start_of(new) and replaying `before reinit`.
        core.show_rights().await.unwrap();
        assert!(core.members_again);
        core.catch_up_group(new.clone()).await.unwrap();
        assert!(
            prompts_rx.try_recv().is_err(),
            "transient lineage lookup failure must not fall through to start_of and replay"
        );
        assert!(core.waits(&new));

        // 3. Once lineage_head resolves `old` -> `new`, show_rights() and retrying the deferred
        //    group migrate state, deliver the stitched unread predecessor row (place 2) AND the
        //    successor row (place 3) under the exact same chat_id, and never replay place 1.
        //    MDK takes nothing that the core sends, which would have a place too.
        side.goes(|call| match call {
            Call::Send(..) => Goes::NotNow,
            _ => Goes::Well,
        });
        core.show_rights().await.unwrap();
        assert!(!core.members_again);
        if let Some(again) = &mut core.conversation.progress_mut(&new).unread {
            again.at = None;
        }
        core.catch_up_group(old.clone()).await.unwrap();

        let second = prompts_rx.try_recv().unwrap();
        assert_eq!(second.text, "unread before reinit");
        assert_eq!(
            second.chat, chat_id,
            "stitched predecessor row must be delivered under the same chat_id"
        );
        let third = prompts_rx.try_recv().unwrap();
        assert_eq!(third.text, "after reinit");
        assert_eq!(
            third.chat, chat_id,
            "ReInit must preserve the opaque chat_id and harness session"
        );
        assert!(
            prompts_rx.try_recv().is_err(),
            "predecessor prompt must not be replayed after ReInit"
        );
        assert_eq!(core.mark(&old), None);
        assert_eq!(core.mark(&new), Some(3));
    }
}
