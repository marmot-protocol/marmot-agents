//! What an agent says of a stop that finds it with no core: its connector went first, as when
//! systemd stops the two, or its harness was still starting.

use super::{Core, Prepared, Store, not_saved};
use crate::config::Config;
use crate::marmot::Side;
use crate::stop::{self, Stopping};
use marmot_agent_driver::{
    Answer, Capabilities, Control, Driver, FilesIn, Harness, MidTurn, Output, Prompt, Reason,
    Refusal, Sessions,
};
use std::future::Future;
use std::pin::pin;
use tokio::time::Instant;

/// Says "Stopped" in each chat that still shows the agent as running (D-199), if the program ends
/// because it was asked to stop, which `stop` gives the time of. A core that is asked to stop has
/// said so itself, and then there is no such chat. Otherwise a core with no driver says it, within
/// the time any core has (D-220). It closes nothing that an earlier core left open, as it does not
/// know what the harness can do, which a session item shows: the next core closes that. An error has
/// been said in the log, as [`Core::run`]'s has.
pub async fn say_stopped<M: Side>(
    marmot: M,
    config: &Config,
    store: Store,
    stop: impl Future<Output = Instant>,
) -> Result<(), String> {
    let stop = pin!(stop);
    let mut stop = Stopping::new(stop);
    if !stop.is_asked().await {
        return Ok(());
    }
    let prepared =
        Prepared::load(config, store).inspect_err(|why| eprintln!("marmot-agent: {why}"))?;
    let shown = prepared.kept.conversation.shown_running().next();
    let Some(harness) = shown.map(|(_, harness)| harness.to_string()) else {
        return Ok(());
    };
    let mut core = Core::from_prepared(marmot, NoDriver { harness }, config, prepared);
    // All of it is queued and saved before any is sent, as when a core closes.
    core.closing = true;
    let said = async {
        // First, as in any core: nothing may go to a group that MDK replaced meanwhile (`ReInit`).
        core.reconcile_reinit()?;
        core.say_stopped().await?;
        let sending = core.send_what_is_left();
        let sent = stop.within(stop::CORE, "while sending", sending).await;
        sent.unwrap_or(Ok(()))
    };
    let said = said.await;
    if let Some(doing) = stop.out_of_time() {
        stop::out_of_time(doing, Some(core.conversation.sends_queued()));
    }
    said.map_err(not_saved)
}

/// Stands in for the driver of an agent that has none. Nothing is asked of it.
struct NoDriver {
    /// What the chats were told that the harness is.
    harness: String,
}

impl Driver for NoDriver {
    fn harness(&self) -> Harness {
        Harness {
            name: self.harness.clone(),
            version: None,
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            interrupt: false,
            mid_turn: MidTurn::Queue,
            sessions: Sessions::Core,
            resume: false,
            approvals: false,
            files_in: FilesIn::None,
            subagents: false,
            stop_subagent: false,
            approval_commands: Vec::new(),
        }
    }

    async fn prompt(&mut self, _: Prompt) -> Result<(), Refusal> {
        Err(Refusal::new(Reason::Failed))
    }

    async fn answer(&mut self, _: Answer) -> Result<(), Refusal> {
        Err(Refusal::new(Reason::Failed))
    }

    async fn control(&mut self, _: Control) -> Result<(), Refusal> {
        Err(Refusal::new(Reason::Failed))
    }

    async fn next_event(&mut self) -> Option<Output> {
        None
    }
}
