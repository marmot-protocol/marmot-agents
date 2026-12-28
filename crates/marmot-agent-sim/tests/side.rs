//! The simulated MDK keeps the rules that the real one keeps, by the checks that both run.

#[path = "../../marmot-agent/tests/common/rules.rs"]
mod rules;

use marmot_agent::{EventKey, GroupKey, PubKey};
use marmot_agent_sim::side::{SimSide, lock};
use marmot_agent_sim::world::World;
use marmot_agent_sim::{Posted, What};
use std::sync::{Arc, Mutex};

/// The number of a new message of the owner's, not yet posted.
fn message(world: &mut World, group: &GroupKey, what: What) -> usize {
    let chat = world.chat_of(group).expect("a chat of this world") as u8;
    world.posted.push(Posted { chat, what });
    world.msgs.push(None);
    world.msgs.len() - 1
}

impl rules::Scene for SimSide {
    type Side = Self;

    fn side(&self) -> Self {
        self.clone()
    }

    fn person(&self) -> PubKey {
        lock(&self.world).owner.clone()
    }

    async fn invite_twice(&self) -> [GroupKey; 2] {
        let mut world = lock(&self.world);
        [0, 1].map(|chat| {
            world.invite(chat);
            world.chats[chat].group.clone()
        })
    }

    async fn write(&self, group: &GroupKey, text: &str) {
        let mut world = lock(&self.world);
        let new = message(&mut world, group, What::Prompt { approval: false });
        world.post(new).expect("posted").content = text.into();
        world.store(new);
    }

    async fn ask(&self, group: &GroupKey) {
        let mut world = lock(&self.world);
        let new = message(&mut world, group, What::NewSession);
        world.store(new);
    }

    /// Nobody reacts in the simulated MDK.
    async fn react(&self, _group: &GroupKey, _target: &EventKey, _emoji: &str) -> bool {
        false
    }

    async fn edited(&self, _group: &GroupKey, edit: &EventKey) -> EventKey {
        let world = lock(&self.world);
        let row = world.rows.iter().find(|row| row.event == *edit);
        (row.expect("it went out").edits.clone()).expect("an edit")
    }

    /// Nothing disappears in the simulated MDK.
    async fn disappear(&self, _group: &GroupKey, _event: &EventKey) -> bool {
        false
    }
}

#[tokio::test(start_paused = true)]
async fn the_simulated_mdk_keeps_the_rules_of_the_real_one() {
    let world = World::new(2, Vec::new(), true);
    let side = SimSide {
        agent: world.agent.clone(),
        world: Arc::new(Mutex::new(world)),
        notify: Arc::default(),
    };
    rules::keeps_the_rules(&side).await;
}
