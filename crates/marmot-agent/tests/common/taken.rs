//! How far the core is with what a test hands it one at a time: the harness's outputs, and what
//! comes live from MDK.

use std::time::Instant;

#[derive(Clone, Copy)]
pub struct Taken {
    /// How many the core has taken.
    pub count: usize,
    /// Whether it waits for the next: the step that took the last has ended.
    pub waiting: bool,
    /// When it last began to wait, by the machine's clock.
    pub since: Instant,
}

impl Default for Taken {
    fn default() -> Self {
        Self {
            count: 0,
            waiting: false,
            since: Instant::now(),
        }
    }
}

impl Taken {
    /// The core waits for the next one.
    pub fn waits(&mut self) {
        self.waiting = true;
        self.since = Instant::now();
    }

    /// The core took one, and its step begins.
    pub fn took_one(&mut self) {
        self.count += 1;
        self.waiting = false;
    }
}
