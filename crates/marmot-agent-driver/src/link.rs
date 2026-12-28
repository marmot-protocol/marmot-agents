//! The connection to a harness, which every driver in Rust uses: it starts the harness, reads its
//! lines, writes to it, keeps the time limits and ends it. What a line means, and what follows from
//! it, is the driver's.
//!
//! The driver asks a [`Link`] what comes next, and only then is anything read: no task does it
//! beside the driver. So a harness that nobody reads waits at its pipe and fills no memory, and a
//! future that the core drops loses nothing, as what was read and what is still to be written is in
//! the [`Link`].

use crate::{Exit, Ready, Unstarted};
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::io;
use std::pin::{Pin, pin};
use std::process::Stdio;
use std::task::{Context, Poll, Waker, ready};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, BufReader, Lines, Take};
use tokio::process::{Child, Command};
use tokio::time::Sleep;

/// How long a harness has, unless set: to answer as it starts, to read what it is sent, and to do
/// what a chat or one of the core's requests waits for.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// How long a harness that was asked to end has before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// How long one that closed its output, or its input, has to end by itself, for its exit code.
const EXIT_WAIT: Duration = Duration::from_secs(1);

/// How much of what a harness writes is kept, in bytes, while it cannot be handed on: far more than
/// a healthy one writes in that time.
pub(crate) const ROOM: usize = 64 << 20;

/// How long one line can be, in bytes, give or take what is read at once. A session's whole history can
/// be one line.
const LINE: u64 = 256 << 20;

/// A harness's output, read by the line. The limit is on what is left of the one being read.
type Output = Lines<BufReader<Take<Box<dyn AsyncRead + Unpin + Send>>>>;

/// What comes next from a harness. It has no `Debug`, as a line holds what was said in the chat
/// (D-071).
pub enum LinkEvent<T> {
    /// A message is written, all of it: what the driver gave with it, if anything, happens now.
    Wrote(Option<T>),
    /// A line, and when it was read.
    Line(Instant, String),
    /// The harness has gone, or was given up. Nothing else comes any more.
    Over(Exit),
}

/// How a harness that the driver started is ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// It is killed.
    Kill,
    /// It gets SIGTERM, and is killed if it has not ended [`STOP_GRACE`] later. A script that runs
    /// the harness elsewhere cleans up on SIGTERM: `tools/pi/pi.sh` kills its container, which
    /// SIGKILL would leave running.
    Ask,
}

/// The connection to one harness. It ends with this, and so does the harness if the driver started
/// it.
///
/// What is to follow a message, a `T`, the driver gives with it, and gets back once the message is
/// written: an answer that the harness never got is not shown as given. It gets it back before any
/// line that is read later, so whoever takes a line knows of every message sent before it.
pub struct Link<T> {
    program: Option<(Child, Ending)>,
    /// None once the harness can be told nothing more.
    input: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    /// None once all it wrote is read.
    output: Option<Output>,
    /// The messages not written yet, in order.
    messages: VecDeque<Message<T>>,
    /// Lines read before the driver could take them, and their size ([`Link::read_ahead`]).
    ahead: VecDeque<(Instant, String)>,
    kept: usize,
    patience: Duration,
    /// The harness closed its input or its output: it has until then to end.
    going: Option<Instant>,
    /// Its output could not be read.
    unreadable: Option<io::ErrorKind>,
    over: Option<Exit>,
    timer: Option<Pin<Box<Sleep>>>,
}

/// A message for the harness.
struct Message<T> {
    bytes: Vec<u8>,
    written: usize,
    /// When the harness has had long enough to read it.
    due: Instant,
    then: Option<T>,
}

impl<T> Link<T> {
    /// Starts a harness.
    pub fn start(command: &mut Command, ending: Ending) -> Result<Self, Unstarted> {
        let spawned = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // It can hold paths and words from the chat (D-071).
            .stderr(Stdio::null())
            .kill_on_drop(ending == Ending::Kill)
            .spawn();
        let mut child = spawned.map_err(|error| match command.as_std().get_current_dir() {
            Some(folder) => Unstarted::run_in(folder, &error),
            None => Unstarted::Program(error.kind()),
        })?;
        let (Some(output), Some(input)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(Unstarted::Io(io::ErrorKind::BrokenPipe));
        };
        let mut link = Self::connect(output, input);
        link.program = Some((child, ending));
        Ok(link)
    }

    /// Connects to a harness that runs already, over its output and its input.
    pub fn connect(
        output: impl AsyncRead + Unpin + Send + 'static,
        input: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Self {
        let output: Box<dyn AsyncRead + Unpin + Send> = Box::new(output);
        Self {
            program: None,
            input: Some(Box::new(input)),
            output: Some(BufReader::new(output.take(LINE)).lines()),
            messages: VecDeque::new(),
            ahead: VecDeque::new(),
            kept: 0,
            patience: PATIENCE,
            going: None,
            unreadable: None,
            over: None,
            timer: None,
        }
    }

    /// Greets a harness that starts, and gives back what `answer` makes of the line that answers.
    pub async fn greet<R>(
        &mut self,
        hello: &str,
        answer: impl Fn(String) -> Option<R>,
    ) -> Result<R, Unstarted> {
        self.queue(hello, None);
        let (due, nothing) = (self.due(), Ready::default());
        loop {
            match self.next_by(due, &nothing).await {
                LinkEvent::Wrote(_) => {}
                LinkEvent::Line(_, line) => {
                    if let Some(answer) = answer(line) {
                        return Ok(answer);
                    }
                }
                LinkEvent::Over(exit) => {
                    return Err(self.unreadable.map_or(exit.into(), Unstarted::Io));
                }
            }
        }
    }

    /// How long the harness has from now on, for each thing it is waited for: [`PATIENCE`] unless
    /// set.
    pub fn set_patience(&mut self, patience: Duration) {
        self.patience = patience;
    }

    /// When a harness that is asked for something now has had long enough.
    pub fn due(&self) -> Instant {
        now() + self.patience
    }

    /// Sends `line`, and gives back `then` if all of it is written at once. If the harness has no
    /// room for it, the rest is written as the driver asks what comes next, and `then` comes with
    /// [`LinkEvent::Wrote`]. A harness that has not taken all of it in time is given up. Nothing more
    /// reaches it then, neither the rest of this message nor one behind it (D-098).
    ///
    /// A driver that asks only after that time, as the core was busy, offers the harness the rest once
    /// more first: it may have had room for long.
    pub fn queue(&mut self, line: &str, then: Option<T>) -> Option<T> {
        let waits = !self.messages.is_empty();
        self.messages.push_back(Message {
            bytes: format!("{line}\n").into_bytes(),
            written: 0,
            due: self.due(),
            then,
        });
        if waits {
            return None;
        }
        match self.poll_write(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(then) => then,
            Poll::Pending => None,
        }
    }

    /// Whether the driver has to ask on before it knows how it stands with the harness: a message is
    /// still to be written, or the harness is going.
    pub fn is_busy(&self) -> bool {
        self.over.is_none() && (self.input.is_none() || !self.messages.is_empty())
    }

    /// Whether lines wait until a message is written.
    fn is_writing(&self) -> bool {
        self.input.is_some() && !self.messages.is_empty()
    }

    /// How the harness went, once [`LinkEvent::Over`] has said so or the driver gave it up.
    pub fn exit(&self) -> Option<Exit> {
        self.over
    }

    /// Closes the harness's input: it is told nothing more.
    pub fn close(&mut self) {
        self.input = None;
    }

    /// What was to follow each message that was not written, oldest first, once the harness is over.
    /// And whether every byte of the message was handed over all the same, before the connection
    /// failed: the harness may have read it.
    pub fn unwritten(&mut self) -> impl Iterator<Item = (T, bool)> {
        (self.messages.drain(..)).filter_map(|m| Some((m.then?, m.written == m.bytes.len())))
    }

    /// When the oldest line was read that is not handed out yet.
    pub fn oldest(&self) -> Option<Instant> {
        self.ahead.front().map(|(at, _)| *at)
    }

    /// What comes next. The harness has until `due` for what the driver waits for, if it waits for
    /// anything. `held` is what the driver has read and cannot hand on yet, as while one of the core's
    /// requests waits for more: a harness that would add to it once it is full is given up too.
    ///
    /// Safe to drop at any point.
    pub async fn next(&mut self, due: Option<Instant>, held: &Ready) -> LinkEvent<T> {
        poll_fn(|cx| self.poll_next(cx, due, held)).await
    }

    /// [`Link::next`], for a wait that holds up everything else, so that it ends at `due` for sure.
    /// The harness is given up then even if there is more to read, as there always is from one that
    /// writes without a pause.
    pub async fn next_by(&mut self, due: Instant, held: &Ready) -> LinkEvent<T> {
        if now() >= due {
            self.give_up();
        }
        self.next(Some(due), held).await
    }

    /// [`Link::next`], for a driver that has several harnesses.
    pub fn poll_next(
        &mut self,
        cx: &mut Context<'_>,
        due: Option<Instant>,
        held: &Ready,
    ) -> Poll<LinkEvent<T>> {
        if let Poll::Ready(then) = self.poll_write(cx) {
            return Poll::Ready(LinkEvent::Wrote(then));
        }
        // What the harness wrote in time is read first, as the core may have been busy since. But
        // one that writes without a pause is given up all the same, after as long again.
        let late = |due: Instant| now() > due + self.patience;
        if due.is_some_and(late) || self.going.is_some_and(late) {
            self.give_up();
        }
        if self.is_writing() {
            self.read_ahead(cx);
        }
        if !self.is_writing() {
            let line = match self.ahead.pop_front() {
                Some(line) => {
                    self.kept -= size(&line.1);
                    Poll::Ready(line)
                }
                None => self.poll_line(cx),
            };
            match line {
                Poll::Ready(_) if held.is_full() => self.give_up(),
                Poll::Ready((at, line)) => return Poll::Ready(LinkEvent::Line(at, line)),
                Poll::Pending => {}
            }
        }
        if self.over.is_none() {
            let exit = match self.going {
                Some(until) => ready!(self.poll_exit(cx, until)),
                None => {
                    let written = self.messages.front().map(|message| message.due);
                    ready!(self.poll_until(cx, due.into_iter().chain(written).min()));
                    Exit::GivenUp
                }
            };
            self.end(exit);
        }
        self.over
            .map_or(Poll::Pending, |exit| Poll::Ready(LinkEvent::Over(exit)))
    }

    /// Reads what the harness writes while the driver can take none of it, and keeps up to [`ROOM`]
    /// of it: while the harness has yet to read a message, as it may not get to its input before its
    /// output is read, or while the driver waits for another harness.
    pub fn read_ahead(&mut self, cx: &mut Context<'_>) {
        while self.kept < ROOM
            && let Poll::Ready(line) = self.poll_line(cx)
        {
            self.kept += size(&line.1);
            self.ahead.push_back(line);
        }
    }

    /// Writes the first message, as far as the harness has room. Ready with what the driver gave with
    /// it once all of it is written.
    fn poll_write(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        while let (Some(input), Some(message)) = (&mut self.input, self.messages.front_mut()) {
            let (input, rest) = (Pin::new(input), &message.bytes[message.written..]);
            let written = match rest {
                [] => ready!(input.poll_flush(cx)).map(|()| None),
                _ => ready!(input.poll_write(cx, rest)).map(Some),
            };
            match written {
                Ok(None) => {
                    let message = self.messages.pop_front();
                    return Poll::Ready(message.and_then(|message| message.then));
                }
                Ok(Some(bytes @ 1..)) => message.written += bytes,
                Ok(Some(0)) | Err(_) => self.goes(),
            }
        }
        Poll::Pending
    }

    /// The next line the harness wrote, and when it was read.
    fn poll_line(&mut self, cx: &mut Context<'_>) -> Poll<(Instant, String)> {
        let Some(output) = &mut self.output else {
            return Poll::Pending;
        };
        let line = ready!(Pin::new(&mut *output).poll_next_line(cx));
        let left = output.get_mut().get_mut();
        match line {
            Ok(Some(line)) if left.limit() > 0 => {
                left.set_limit(LINE);
                return Poll::Ready((now(), line));
            }
            Ok(Some(_)) => self.unreadable = Some(io::ErrorKind::InvalidData), // it has no end
            Ok(None) => {}
            Err(error) => self.unreadable = Some(error.kind()),
        }
        self.output = None;
        self.goes();
        Poll::Pending
    }

    /// The harness takes nothing more. What it wrote is read all the same, and it has a moment to
    /// end, for its exit code.
    fn goes(&mut self) {
        self.input = None;
        self.going.get_or_insert_with(|| now() + EXIT_WAIT);
    }

    /// How a harness that is going ended. All it wrote is handed out once its output has ended. One
    /// that still runs `until` then, or that the driver did not start, has no exit code.
    fn poll_exit(&mut self, cx: &mut Context<'_>, until: Instant) -> Poll<Exit> {
        if self.output.is_none() {
            let status = match &mut self.program {
                Some((child, _)) => pin!(child.wait()).poll(cx).map(Result::ok),
                None => Poll::Ready(None),
            };
            if let Poll::Ready(status) = status {
                return Poll::Ready(Exit::Ended(status));
            }
        }
        self.poll_until(cx, Some(until)).map(|()| Exit::Ended(None))
    }

    /// Ready at `at`, or never.
    fn poll_until(&mut self, cx: &mut Context<'_>, at: Option<Instant>) -> Poll<()> {
        let Some(at) = at.map(tokio::time::Instant::from_std) else {
            return Poll::Pending;
        };
        let sleep = || Box::pin(tokio::time::sleep_until(at));
        let timer = self.timer.get_or_insert_with(sleep);
        if timer.deadline() != at {
            timer.as_mut().reset(at);
        }
        timer.as_mut().poll(cx)
    }

    /// Ends a harness that has stopped working. [`Link::next`] does it when the time is over. A driver
    /// that does it by itself sees to what follows, as for [`LinkEvent::Over`].
    pub fn give_up(&mut self) {
        if self.over.is_none() {
            self.end(Exit::GivenUp);
        }
    }

    /// The harness is over: nothing more is written to it or read from it, also when the driver did
    /// not start it and cannot stop it.
    fn end(&mut self, exit: Exit) {
        self.over = Some(exit);
        self.input = None;
        self.output = None;
        self.ahead.clear();
        self.stop();
    }

    /// Ends the harness if the driver started it and it still runs. Dropped, a child that is not
    /// asked to end is killed.
    fn stop(&mut self) {
        let Some((mut child, Ending::Ask)) = self.program.take() else {
            return;
        };
        let id = child.id().and_then(|id| i32::try_from(id).ok());
        let Some(pid) = id.and_then(rustix::process::Pid::from_raw) else {
            return;
        };
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if (tokio::time::timeout(STOP_GRACE, child.wait()).await).is_err() {
                    let _ = child.kill().await;
                }
            });
        }
    }
}

impl<T> Drop for Link<T> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// About how much memory a line takes while it is kept, one of no length included.
pub(crate) fn size(line: &str) -> usize {
    line.len() + 64
}

/// Now, on the runtime's clock, as [`Driver::arrived`](crate::Driver::arrived) gives it.
pub fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}
