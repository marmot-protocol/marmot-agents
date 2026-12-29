//! A core that goes round and round without ever waiting fails its test, instead of hanging it.

use std::future::{Future, poll_fn};
use std::pin::pin;
use tokio::time::Instant;

/// Runs `core`, which panics once it goes round and round, as when it leaves a retry that is due as
/// it was. A clock that the test has paused stands still meanwhile, so nothing else in the test
/// could end it. A clock that runs moves on from one poll to the next, and then this does nothing.
pub async fn unless_it_spins<T>(core: impl Future<Output = T>) -> T {
    let mut core = pin!(core);
    let (mut at, mut polls) = (Instant::now(), 0);
    poll_fn(|cx| {
        let now = Instant::now();
        polls = if now == at { polls + 1 } else { 0 };
        at = now;
        // On 2026-12-29 no test had more than 281.
        assert!(
            polls < 10_000,
            "the core goes round and round while the clock stands still"
        );
        core.as_mut().poll(cx)
    })
    .await
}
