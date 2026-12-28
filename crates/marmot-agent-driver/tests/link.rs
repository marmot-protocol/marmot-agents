//! The connection to a harness: over pipes whose other end the test holds, and to small programs.

use marmot_agent_driver::{Ending, Exit, Link, LinkEvent, Output, PATIENCE, Ready, Unstarted, now};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::process::Command;
use tokio::time::{advance, sleep, timeout};

/// The harness's end of a connection.
struct Harness {
    reads: DuplexStream,
    writes: DuplexStream,
}

impl Harness {
    async fn write(&mut self, text: &str) {
        self.writes.write_all(text.as_bytes()).await.unwrap();
    }
}

/// A connection over pipes that hold `room` bytes each.
fn connected(room: usize) -> (Link<u8>, Harness) {
    let (output, writes) = duplex(room);
    let (input, reads) = duplex(room);
    (Link::connect(output, input), Harness { reads, writes })
}

fn words(event: LinkEvent<u8>) -> String {
    match event {
        LinkEvent::Wrote(then) => format!("wrote {}", then.unwrap()),
        LinkEvent::Line(_, line) => line,
        LinkEvent::Over(exit) => exit.to_string(),
    }
}

/// What comes next, if there is something at once. If not, the wait for it is dropped.
async fn at_once(link: &mut Link<u8>) -> Option<String> {
    let next = timeout(Duration::ZERO, link.next(None, &Ready::default())).await;
    next.ok().map(words)
}

/// The driver drops its wait whenever the core has something else to do. A message that the harness
/// has no room for is finished all the same, and what follows it comes as soon as all of it is
/// written, and before what is read later. Catches a harness that reads half a line, and an answer
/// that shows as given while part of it is still with the driver.
#[tokio::test]
async fn a_message_is_finished_however_often_the_wait_is_dropped() {
    let (mut link, mut harness) = connected(8);
    assert_eq!(link.queue("first", Some(1)), Some(1), "there is room");
    assert_eq!(link.queue("second", Some(2)), None);
    let mut read = vec![0; 8];
    harness.reads.read_exact(&mut read).await.unwrap();
    assert_eq!(link.queue("the third", Some(3)), None, "another is first");
    harness.write("word\n").await;
    let mut events = Vec::new();
    while events.len() < 3 {
        match at_once(&mut link).await {
            Some(event) => events.push((event, read.len())),
            None => read.push(harness.reads.read_u8().await.unwrap()),
        }
    }
    let events: Vec<_> = events.iter().map(|(e, n)| (e.as_str(), *n)).collect();
    let third = "first\nsecond\nthe third\n".len() - 8; // the pipe holds the rest
    assert_eq!(
        events,
        [("wrote 2", 8), ("wrote 3", third), ("word", third)]
    );
    drop(link);
    harness.reads.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, b"first\nsecond\nthe third\n");
}

/// A harness that does not read a message in time is given up. It never gets that message whole
/// then, nor one behind it, wherever it stopped reading (D-066, D-098). Catches a request that was
/// refused, and that the harness carries out all the same once it reads again.
#[tokio::test(start_paused = true)]
async fn a_message_arrives_whole_in_time_or_never() {
    let messages = ["one that the pipe cannot hold", "another"];
    for stops in 0..messages.concat().len() {
        let (mut link, mut harness) = connected(8);
        link.queue(messages[0], Some(1));
        link.queue(messages[1], Some(2));
        let (mut read, mut wrote) = (Vec::new(), 0);
        while read.len() < stops {
            match at_once(&mut link).await {
                Some(_) => wrote += 1,
                None => read.push(harness.reads.read_u8().await.unwrap()),
            }
        }
        advance(PATIENCE + Duration::from_secs(1)).await;
        while let Some("wrote 1" | "wrote 2") = at_once(&mut link).await.as_deref() {
            wrote += 1;
        }
        let given_up = (wrote < 2).then_some(Exit::GivenUp);
        assert_eq!((link.exit(), link.is_busy()), (given_up, false));
        if given_up.is_none() {
            link.close();
        }
        while let Ok(byte) = harness.reads.read_u8().await {
            read.push(byte);
            at_once(&mut link).await;
        }
        let arrived = read.iter().filter(|byte| **byte == b'\n').count();
        let unwritten = link.unwritten().count();
        assert_eq!((arrived, unwritten), (wrote, 2 - wrote), "after {stops}");
    }
}

/// A harness may have to write before it reads on, so what it writes is read while a message waits
/// for it. It is handed on later, but came when it was read (D-156). Catches a healthy harness that
/// is given up because it and the driver wait for each other, the first time or after it has
/// written a lot, and a control settled as without effect although the harness said in time that it
/// had one.
#[tokio::test(start_paused = true)]
async fn a_harness_that_writes_before_it_reads_on_is_read() {
    let (mut link, mut harness) = connected(1 << 16);
    let message = "x".repeat(1 << 20);
    let harness = tokio::spawn(async move {
        for _ in 0..2 {
            for _ in 0..40 {
                harness.write(&format!("{}\n", "x".repeat(1 << 20))).await;
                sleep(Duration::from_millis(1)).await;
            }
            let mut message = vec![0; (1 << 20) + 1];
            harness.reads.read_exact(&mut message).await.unwrap();
        }
        harness
    });
    for _ in 0..2 {
        assert_eq!(link.queue(&message, Some(1)), None);
        let start = now();
        let next = link.next(None, &Ready::default()).await;
        assert_eq!(words(next), "wrote 1", "it comes before the lines");
        assert_eq!(link.oldest(), Some(start));
        for line in 0..40 {
            let next = link.next(None, &Ready::default()).await;
            let read = start + Duration::from_millis(line);
            assert!(matches!(next, LinkEvent::Line(at, _) if at == read));
        }
        assert_eq!(link.oldest(), None);
    }
    harness.await.unwrap();
}

/// But one that writes on and on, and does not read, fills only so much memory (#501). Once it is
/// given up, nothing of it is handed on any more.
#[tokio::test(start_paused = true)]
async fn what_is_read_while_a_message_waits_has_a_limit() {
    let (mut link, harness) = connected(1 << 16);
    link.queue(&"x".repeat(1 << 20), None);
    let Harness { reads, mut writes } = harness;
    let flood = tokio::spawn(async move {
        let (line, mut taken) = (format!("{}\n", "x".repeat(1 << 20)), 0);
        while writes.write_all(line.as_bytes()).await.is_ok() {
            taken += 1;
        }
        taken
    });
    for _ in 0..2 {
        let next = link.next(None, &Ready::default()).await;
        assert!(matches!(next, LinkEvent::Over(Exit::GivenUp)));
    }
    let taken = flood.await.unwrap();
    assert!((32..100).contains(&taken), "{taken} MiB were read");
    drop(reads);
}

/// Nor does one line without an end. Lines that have one are read however many there are, and long
/// ones too: a session's whole history can be one line.
#[tokio::test]
async fn one_line_has_a_limit() {
    let line = || (tokio::io::repeat(b'x').take(200 << 20)).chain(&b"\n"[..]);
    let output = line().chain(line()).chain(tokio::io::repeat(b'x'));
    let mut link = Link::<u8>::connect(output, tokio::io::sink());
    for _ in 0..2 {
        let next = link.next(None, &Ready::default()).await;
        assert_eq!(words(next).len(), 200 << 20);
    }
    let next = link.next(None, &Ready::default()).await;
    assert_eq!(words(next), "the harness closed its output");
}

/// What the driver holds for the core can be another harness's, as one chat's Pi can have filled it.
/// So a harness is given up over it only once it would add to it, and not while it has yet to read a
/// message.
#[tokio::test(start_paused = true)]
async fn what_is_held_ends_a_harness_only_once_it_would_add_to_it() {
    let mut held = Ready::default();
    while !held.is_full() {
        held.push(Output::AskAgain("c-1".into()));
    }
    let (mut link, mut harness) = connected(16);
    assert_eq!(link.queue("one that the pipe cannot hold", Some(1)), None);
    let next = timeout(PATIENCE / 2, link.next(None, &held)).await;
    assert!(next.is_err(), "it has time to read the message");
    harness.reads.read_exact(&mut [0; 16]).await.unwrap();
    assert_eq!(words(link.next(None, &held).await), "wrote 1");
    let next = timeout(Duration::from_secs(3600), link.next(None, &held)).await;
    assert!(next.is_err(), "it says nothing");
    harness.write("word\n").await;
    let next = words(link.next(None, &held).await);
    assert_eq!(next, "the harness stopped answering");
}

/// The core can be busy elsewhere for longer than the harness has. An answer that came in time still
/// counts.
#[tokio::test(start_paused = true)]
async fn what_came_in_time_is_read_however_late_it_is_asked_for() {
    let (mut link, mut harness) = connected(64);
    let due = link.due();
    harness.write("one\ntwo\n").await;
    advance(PATIENCE + Duration::from_secs(1)).await;
    let mut said = Vec::new();
    while link.exit().is_none() {
        said.push(words(link.next(Some(due), &Ready::default()).await));
    }
    assert_eq!(said, ["one", "two", "the harness stopped answering"]);
}

/// That there is always more to read keeps no wait going for good: a harness that writes without a
/// pause has as long again, for what it is waited for and to end.
#[tokio::test(start_paused = true)]
async fn a_harness_that_never_pauses_is_given_up() {
    let connect = |input| Link::<u8>::connect(tokio::io::repeat(b'\n'), input);
    let (open, _reads) = duplex(64);
    let (closed, _) = duplex(64);
    let (mut waited_for, mut going) = (connect(open), connect(closed));
    let due = waited_for.due();
    going.queue("hello", None);
    for (link, due, limit) in [
        (&mut waited_for, Some(due), 2 * PATIENCE),
        (&mut going, None, PATIENCE + Duration::from_secs(1)),
    ] {
        let start = now();
        while let LinkEvent::Line(at, _) = link.next(due, &Ready::default()).await {
            assert!(at - start <= limit, "it goes on");
            advance(Duration::from_secs(1)).await;
        }
        assert_eq!(link.exit(), Some(Exit::GivenUp));
    }
}

/// A shell that runs `script` in `folder`.
fn program(script: &str, folder: &Path, ending: Ending) -> Link<u8> {
    let mut command = Command::new("sh");
    command.args(["-c", script]).current_dir(folder);
    Link::start(&mut command, ending).unwrap()
}

/// All that a harness wrote comes first, half a line at its end included. Then how it ended, for the
/// core's log (D-228).
#[tokio::test]
async fn how_a_harness_ended_comes_after_all_it_wrote() {
    for (end, how) in [
        ("exit 7", "the harness ended (exit status: 7)"),
        ("kill -9 $$", "the harness ended (signal: 9 (SIGKILL))"),
    ] {
        let script = format!("printf 'a line\nand a half'; {end}");
        let mut link = program(&script, Path::new("."), Ending::Kill);
        let mut said = Vec::new();
        while link.exit().is_none() {
            said.push(words(link.next(None, &Ready::default()).await));
        }
        assert_eq!(said, ["a line", "and a half", how]);
    }
}

/// A harness that closed its output is going, though it has a moment to end, and the driver is busy
/// until it is over. Catches a message that is handed to it then and lost, where it could have
/// waited for the next one (D-139).
#[tokio::test]
async fn a_harness_that_goes_is_busy_until_it_is_over() {
    let mut link = program("exec sleep 600 >&-", Path::new("."), Ending::Kill);
    while !link.is_busy() {
        assert_eq!(at_once(&mut link).await, None, "it was never busy");
    }
    let next = link.next(None, &Ready::default()).await;
    assert_eq!(words(next), "the harness closed its output");
    assert!(!link.is_busy());
}

/// Why a harness did not start is for the log, in a kind of error and none of its words (D-228).
#[tokio::test]
async fn a_greeting_that_is_not_text_says_so() {
    let mut link = program("printf '\\377\n'", Path::new("."), Ending::Kill);
    let why = link.greet("hello", Some).await.unwrap_err();
    assert_eq!(why, Unstarted::Io(ErrorKind::InvalidData));
}

/// A harness that takes nothing more may still say why, so its exit counts only once its output has
/// ended. The driver then hears which messages were not written. One that does not end has a second.
#[tokio::test]
async fn a_harness_that_closed_its_input_is_read_to_its_end() {
    let script = "exec <&-; echo closed; (sleep 0.1; echo last words) & exit 7";
    let mut link = program(script, Path::new("."), Ending::Kill);
    assert_eq!(words(link.next(None, &Ready::default()).await), "closed");
    assert_eq!(link.queue("hello", Some(1)), None);
    let mut said = Vec::new();
    while link.exit().is_none() {
        said.push(words(link.next(None, &Ready::default()).await));
    }
    assert_eq!(said, ["last words", "the harness ended (exit status: 7)"]);
    assert_eq!(link.unwritten().collect::<Vec<_>>(), [(1, false)]);

    tokio::time::pause(); // from here on the clock runs ahead by itself
    let (mut link, harness) = connected(64);
    drop(harness.reads);
    link.queue("hello", None);
    let start = now();
    let next = words(link.next(None, &Ready::default()).await);
    assert_eq!(next, "the harness closed its output");
    assert_eq!((now() - start).as_secs(), 1);
}

/// Starts `script`, whose first line is its process id, and ends it once it has written that. Gives
/// back the id.
async fn ended(script: &str, folder: &Path, ending: Ending) -> String {
    let mut link = program(script, folder, ending);
    words(link.next(None, &Ready::default()).await)
}

/// Waits until a process has gone.
async fn gone(pid: &str) {
    let start = std::time::Instant::now();
    while Path::new("/proc").join(pid).exists() {
        assert!(start.elapsed().as_secs() < 10, "it still runs");
        sleep(Duration::from_millis(100)).await;
    }
}

/// A script that runs the harness elsewhere cleans up on SIGTERM, as `tools/pi/pi.sh` does, which
/// SIGKILL would not let it. So a harness that is to be asked gets SIGTERM, and ten seconds before
/// it is killed. Any other is killed at once.
#[tokio::test]
async fn a_harness_is_asked_to_end_or_killed() {
    let work = tempfile::tempdir().unwrap();
    let cleans = "trap 'echo >cleaned; exit' TERM; echo $$; while :; do sleep 0.01; done";
    gone(&ended(cleans, work.path(), Ending::Ask).await).await;
    assert!(work.path().join("cleaned").exists(), "it was not killed");

    let ignores = "trap '' TERM; echo $$; exec sleep 600";
    gone(&ended(ignores, work.path(), Ending::Kill).await).await;

    let pid = ended(ignores, work.path(), Ending::Ask).await;
    tokio::time::pause(); // the clock runs ahead by itself
    sleep(Duration::from_secs(9)).await;
    tokio::time::resume();
    sleep(Duration::from_millis(50)).await; // one that was killed is gone by then
    assert!(Path::new("/proc").join(&pid).exists(), "it has time left");
    tokio::time::pause();
    gone(&pid).await;
}
