//! The program's stop (D-220). A service manager asks for it with a signal, and kills a program
//! that takes too long to end. So the whole stop has one deadline, [`LIMIT`] after the signal, and
//! ends by itself before it, whatever MDK or the harness is doing. What it had no time for is on
//! disk, and the next start takes it up, as after a crash.

use std::future::Future;
use std::sync::Once;
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long a stop may take in all, from the signal to the end of the program.
///
/// systemd kills the core 30 seconds after the signal, as the installer's unit says. launchd does
/// so after 5 seconds when its file names no limit, as the files of older installs do. An upgrade
/// writes the files of one agent only, while every agent on the machine runs the new core. So the
/// limit is under 5 seconds, on both systems. `install/test_install.py` checks it against both.
pub const LIMIT: Duration = Duration::from_secs(4);

/// The core's part of [`LIMIT`]. What it has not sent by then waits for the next start.
pub(crate) const CORE: Duration = Duration::from_millis(2500);

/// When MDK's shutdown is given up, which has the time after [`CORE`]. The rest of [`LIMIT`] is for
/// what is then still at work on a thread, so it ends at the end of a step.
const MDK: Duration = Duration::from_millis(3500);

/// How long, of [`CORE`], the core waits for a request its driver has not answered yet. After it,
/// the core gives up the request and the driver together (D-066), and still has time to send.
pub(crate) const DRIVER: Duration = Duration::from_secs(1);

/// Whether the program was asked to stop, and when. Every clone tells the same.
#[derive(Clone)]
pub struct Stop(pub(crate) watch::Receiver<Option<Instant>>);

impl Stop {
    /// Listens, from this call on, for SIGTERM, which is how systemd and launchd stop a service,
    /// and for Ctrl-C in a terminal.
    pub fn listen() -> Self {
        let signalled = signalled();
        let (tell, asked) = watch::channel(None);
        // On a task of its own, so the time is the signal's even while the program is busy.
        tokio::spawn(async move {
            signalled.await;
            tell.send_replace(Some(Instant::now()));
        });
        Self(asked)
    }

    /// Ends once the program was asked to stop, and gives when that was.
    pub fn asked(&self) -> impl Future<Output = Instant> + Send + use<> {
        let mut asked = self.0.clone();
        async move {
            match asked.wait_for(Option::is_some).await.map(|at| *at) {
                Ok(Some(at)) => at,
                // Nobody is left to ask.
                _ => std::future::pending().await,
            }
        }
    }

    /// What `work` gives, or nothing once the program was asked to stop: `work` is then dropped.
    pub async fn unless_asked<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.asked() => None,
            done = work => Some(done),
        }
    }

    /// How long it is until `part` of the stop's time is over. A program that ends for another
    /// reason, as when its harness does, has all of it from now.
    fn left(&self, part: Duration) -> Duration {
        let asked = *self.0.borrow();
        asked.map_or(part, |at| (at + part).duration_since(Instant::now()))
    }

    /// Ends MDK with `shutdown`, and gives it up when its time is over. MDK then takes up at the
    /// next start what it had not finished, as after a crash. It runs as a task of its own, so an
    /// MDK that blocks its thread holds up nothing.
    pub async fn shut_down(&self, shutdown: impl Future<Output = ()> + Send + 'static) {
        let ending = tokio::spawn(shutdown);
        if tokio::time::timeout(self.left(MDK), ending).await.is_err() {
            out_of_time("while MDK shut down", None);
        }
    }

    /// Ends the program's `runtime`, and waits for its threads until the time is over. If one is
    /// still at work then, as one of MDK's or one that reads from a disk that is gone, this ends the
    /// program, with `status`, and does not return ([`leave`]).
    pub fn end(&self, runtime: Runtime, status: u8) {
        let over = Instant::now() + self.left(LIMIT);
        runtime.shutdown_timeout(self.left(LIMIT));
        if Instant::now() >= over {
            out_of_time("while threads ended", None);
            leave(status);
        }
    }
}

/// Ends the program with `status`, at once, whatever its threads are at.
///
/// An exit in the usual way first has the libraries of the program clean up. SQLCipher then frees
/// what a thread at work in MDK's store is using, and the program crashed in one of four stops that
/// gave MDK up. MDK's store takes this end as it takes a kill.
pub fn leave(status: u8) -> ! {
    signal_hook::low_level::exit(status.into())
}

/// Ends when SIGTERM or SIGINT comes. Both are listened for from the call, not from the first
/// poll.
fn signalled() -> impl Future<Output = ()> {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    let term = signal(SignalKind::terminate()).ok();
    let interrupt = signal(SignalKind::interrupt()).ok();
    async move {
        let next = |signal: Option<Signal>| async move {
            match signal {
                Some(mut signal) => {
                    signal.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = next(term) => {}
            () = next(interrupt) => {}
        }
    }
}

/// The stop a core may be asked for, as the core sees it.
pub(crate) struct Stopping<S> {
    stop: S,
    /// When it was asked for, once it was.
    at: Option<Instant>,
    /// What was given up first as its time was over, if anything was.
    out_of_time: Option<&'static str>,
}

impl<S: Future<Output = Instant> + Unpin> Stopping<S> {
    /// A stop that is asked for once `stop` ends, which gives when that was. The core may see it
    /// later, as after a save on a slow disk, and then has only the rest of the time.
    pub(crate) fn new(stop: S) -> Self {
        Self {
            stop,
            at: None,
            out_of_time: None,
        }
    }

    /// Ends once the stop was asked for, and gives when that was.
    pub(crate) async fn asked(&mut self) -> Instant {
        if let Some(at) = self.at {
            return at;
        }
        let at = (&mut self.stop).await;
        *self.at.insert(at)
    }

    /// How long ago the stop was asked for, once the core has seen that it was.
    pub(crate) fn since(&self) -> Option<Duration> {
        self.at.map(|at| at.elapsed())
    }

    /// Whether the stop has been asked for by now.
    pub(crate) async fn is_asked(&mut self) -> bool {
        at_once(self.asked()).await.is_some()
    }

    /// What `work` gives, or nothing once the stop is asked for: `work` is then dropped.
    pub(crate) async fn unless_asked<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        self.before(Duration::ZERO, work).await
    }

    /// What `work` gives, or nothing once `part` of the stop's time is over: `work`, which is what
    /// the program is at while `doing`, is then dropped at what it waits for. If it waits for
    /// nothing it is done, however late it is. Until a stop is asked for, `work` has all the time it
    /// needs.
    pub(crate) async fn within<T>(
        &mut self,
        part: Duration,
        doing: &'static str,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let mut work = std::pin::pin!(work);
        let mut done = self.before(part, work.as_mut()).await;
        if done.is_none() {
            // The time can be over before `work` begins, which may have nothing to do.
            done = at_once(work).await;
        }
        if done.is_none() {
            self.out_of_time.get_or_insert(doing);
        }
        done
    }

    /// What the program was at when a part of the stop's time was over first, if one was.
    pub(crate) fn out_of_time(&self) -> Option<&'static str> {
        self.out_of_time
    }

    async fn before<T>(&mut self, part: Duration, work: impl Future<Output = T>) -> Option<T> {
        let over = async {
            let end = self.asked().await + part;
            if end > Instant::now() {
                tokio::time::sleep_until(end).await;
            }
        };
        tokio::select! {
            // The stop is looked at first. Work that always has something ready uses up tokio's
            // budget for the task, and a stop looked at after it would never be seen.
            biased;
            () = over => None,
            done = work => Some(done),
        }
    }
}

/// What `work` gives, or nothing if it has to wait.
async fn at_once<T>(work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        done = work => Some(done),
        () = std::future::ready(()) => None,
    }
}

/// Says that the stop's time was over, what it was at, and how many sends the next start has to
/// make, and nothing else (D-071). A program stops once, so it says so once.
pub(crate) fn out_of_time(doing: &str, left: Option<usize>) {
    static SAID: Once = Once::new();
    SAID.call_once(|| eprintln!("marmot-agent: {}", out_of_time_line(doing, left)));
}

fn out_of_time_line(doing: &str, left: Option<usize>) -> String {
    let left = match left {
        None => String::new(),
        Some(1) => "; 1 send waits for the next start".into(),
        Some(left) => format!("; {left} sends wait for the next start"),
    };
    format!("the stop ran out of time {doing}{left}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program asked to stop now.
    fn asked_now() -> Stop {
        Stop(watch::channel(Some(Instant::now())).1)
    }

    // An MDK whose shutdown never ends does not keep the program alive past the deadline, which
    // counts from the signal, not from the shutdown's start.
    #[tokio::test(start_paused = true)]
    async fn an_mdk_that_never_shuts_down_is_given_up_at_the_deadline() {
        let began = Instant::now();
        let stop = asked_now();
        tokio::time::sleep(CORE).await;
        stop.shut_down(std::future::pending()).await;
        assert_eq!(began.elapsed(), MDK);
    }

    // An MDK that shuts down in time is waited for, and no longer.
    #[tokio::test(start_paused = true)]
    async fn an_mdk_that_shuts_down_in_time_is_waited_for() {
        let began = Instant::now();
        let (ended, end) = tokio::sync::oneshot::channel();
        let shutdown = async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = ended.send(());
        };
        asked_now().shut_down(shutdown).await;
        assert_eq!(began.elapsed(), Duration::from_secs(1));
        assert!(end.await.is_ok(), "it shut down to its end");
    }

    // A core that was busy when the stop came, as with a save on a slow disk, has only the rest of
    // the time once it looks: the time counts from the signal.
    #[tokio::test(start_paused = true)]
    async fn a_stop_that_is_seen_late_has_only_the_time_that_is_left() {
        let began = Instant::now();
        let stop = asked_now();
        tokio::time::sleep(DRIVER).await;
        let asked = std::pin::pin!(stop.asked());
        let mut seen = Stopping::new(asked);
        let sending = std::future::pending::<()>();
        assert_eq!(seen.within(CORE, "while sending", sending).await, None);
        assert_eq!(began.elapsed(), CORE);
    }

    // Once the time is over, as when a save on a slow disk took all of it, what has nothing to wait
    // for is done all the same, and the log names only what was given up.
    #[tokio::test(start_paused = true)]
    async fn a_step_that_waits_for_nothing_is_done_however_late_it_is() {
        let stop = asked_now();
        tokio::time::sleep(CORE).await;
        let asked = std::pin::pin!(stop.asked());
        let mut late = Stopping::new(asked);
        assert_eq!(late.within(CORE, "at once", async { 1 }).await, Some(1));
        assert_eq!(late.out_of_time(), None);
        let waits = std::future::pending::<()>();
        assert_eq!(late.within(CORE, "while it waits", waits).await, None);
        assert_eq!(late.out_of_time(), Some("while it waits"));
    }

    // The parts of the stop leave each other time: the driver's lies in the core's, MDK has a second
    // of its own, and its threads have half of one.
    #[test]
    fn every_part_of_the_stop_has_time() {
        assert!(DRIVER < CORE && CORE + Duration::from_secs(1) <= MDK);
        assert!(MDK + Duration::from_millis(500) <= LIMIT);
    }

    // The line says what the stop was at and how much is left, and nothing of what or for whom.
    #[test]
    fn a_stop_out_of_time_says_what_it_was_at_and_how_many_sends_are_left() {
        assert_eq!(
            out_of_time_line("while sending", Some(12)),
            "the stop ran out of time while sending; 12 sends wait for the next start"
        );
        assert_eq!(
            out_of_time_line("while MDK shut down", None),
            "the stop ran out of time while MDK shut down"
        );
    }
}
