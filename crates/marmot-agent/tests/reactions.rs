//! What people react with to the agent's messages goes to its harness with the chat's next prompt
//! (D-237). MDK is a stand-in here, and the real core runs on it. What MDK itself shows of a
//! reaction is checked in `tests/marmot.rs`.

mod common;

use common::driver::{Script, Scripted, Takes, plain, scripted};
use common::mdk::{Call, Goes, Mdk, config, group, owner, someone};
use common::state_file::store_in;
use common::{Running, rules};
use marmot_agent::run::Core;
use marmot_agent::{EventKey, PubKey};
use marmot_agent_driver::{Output, Reason, Refusal};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;
use tempfile::TempDir;

/// A chat of the agent with its owner and somebody else, where it said "Done.", and what its core
/// keeps.
struct Chat {
    mdk: Mdk,
    said: EventKey,
    state: TempDir,
}

impl Chat {
    async fn new() -> Self {
        let mdk = Mdk::with(&[owner(), someone()]);
        Self {
            said: says(&mdk, "Done.").await,
            mdk,
            state: tempfile::tempdir().unwrap(),
        }
    }

    /// Runs a core there, with `settings` at the top of its own, and a harness that takes everything.
    async fn start(&self, settings: &str) -> (Running, Script) {
        let (driver, harness) = scripted("reader", plain());
        (self.start_with(driver, settings).await, harness)
    }

    async fn start_with(&self, driver: Scripted, settings: &str) -> Running {
        let config = config(&format!("answers = \"every_message\"\n{settings}"));
        let store = store_in(self.state.path());
        let core = Core::new(self.mdk.clone(), driver, &config, store).unwrap();
        let core = Running::of(core, self.mdk.subscribe(1));
        goes_on().await;
        core
    }

    /// `who` reacts to what the agent said.
    fn reacts(&self, who: &PubKey, emoji: &str) {
        self.mdk.reacts(who, &group(1), &self.said, emoji, 1000);
    }

    /// The owner writes, and the core reads it.
    async fn owner_writes(&self, text: &str) {
        self.mdk.owner_writes(&group(1), text, 1000);
        goes_on().await;
    }
}

/// The agent says `text`.
async fn says(mdk: &Mdk, text: &str) -> EventKey {
    let (words, token) = (rules::words(text, None), rules::token(text, None));
    rules::send(mdk, &group(1), &words, &token).await.unwrap()
}

/// Lets the core go on past one of its ticks, on which it reads what was stored.
async fn goes_on() {
    tokio::time::sleep(Duration::from_secs(11)).await;
}

/// What the harness was handed: the emoji that each prompt brought, and its text.
fn prompts(harness: &Script) -> Vec<String> {
    let prompts = harness.prompts().into_iter().map(|prompt| {
        let emoji: String = prompt.reactions.iter().map(|r| &*r.emoji).collect();
        format!("{emoji}|{}", prompt.text)
    });
    prompts.collect()
}

// A reaction starts nothing, and nobody is told anything. The next prompt brings what came since the
// one before, oldest first, and no later one does. Catches a turn for each emoji, and one that the
// agent is told of with every message from then on.
#[tokio::test(start_paused = true)]
async fn a_reaction_starts_nothing_and_goes_with_the_next_prompt_once() {
    let chat = Chat::new().await;
    let (core, harness) = chat.start("").await;
    let sent = chat.mdk.sent().len();
    chat.reacts(&owner(), "👍");
    chat.reacts(&owner(), "🎉");
    goes_on().await;
    assert!(harness.prompts().is_empty());
    assert_eq!(chat.mdk.sent().len(), sent);

    chat.owner_writes("go on").await;
    chat.owner_writes("and then?").await;
    assert_eq!(prompts(&harness), ["👍🎉|go on", "|and then?"]);
    let prompt = &harness.prompts()[0];
    let reaction = &prompt.reactions[0];
    assert!(reaction.by == prompt.sender && reaction.text == "Done.");
    core.stop().await;
}

// What is held outlasts the core, however that ends, and the next core reads what came while none
// ran. Catches one that is lost, or brought twice.
#[tokio::test(start_paused = true)]
async fn reactions_outlast_a_restart() {
    for crashes in [false, true] {
        let chat = Chat::new().await;
        let (core, _) = chat.start("").await;
        chat.reacts(&owner(), "👍");
        goes_on().await;
        match crashes {
            true => core.crash().await,
            false => core.stop().await,
        }
        chat.reacts(&owner(), "🎉");
        let (core, harness) = chat.start("").await;
        chat.owner_writes("go on").await;
        assert_eq!(prompts(&harness), ["👍🎉|go on"], "crashes: {crashes}");
        core.stop().await;
    }
}

// Only who may prompt the agent in a chat reaches it with a reaction there: who may as it comes, and
// still may as the prompt goes. Catches anybody in a group who puts words before the agent, since an
// app can send any text as the emoji.
#[tokio::test(start_paused = true)]
async fn only_who_may_prompt_reaches_the_agent_with_a_reaction() {
    for (then, now) in [("owner", "everyone"), ("everyone", "owner")] {
        let chat = Chat::new().await;
        let (core, _) = chat.start(&format!("prompt = \"{then}\"\n")).await;
        chat.reacts(&someone(), "👎");
        chat.reacts(&owner(), "👍");
        goes_on().await;
        core.stop().await;
        let (core, harness) = chat.start(&format!("prompt = \"{now}\"\n")).await;
        chat.owner_writes("go on").await;
        assert_eq!(prompts(&harness), ["👍|go on"], "{then}, then {now}");
        core.stop().await;
    }
}

// A slash command goes exactly as typed (D-031), and a prompt does not wait for reactions that MDK
// cannot read for a moment. What was reacted waits for the one after. Catches it lost, and a command
// that no longer works.
#[tokio::test(start_paused = true)]
async fn reactions_wait_for_a_prompt_that_can_bring_them() {
    let chat = Chat::new().await;
    let (core, harness) = chat.start("").await;
    chat.reacts(&owner(), "👍");
    chat.owner_writes("/compact").await;
    chat.mdk.goes(|call| match call {
        Call::Reactions => Goes::NotNow,
        _ => Goes::Well,
    });
    chat.owner_writes("go on").await;
    chat.mdk.recovers();
    chat.owner_writes("and then?").await;
    assert_eq!(prompts(&harness), ["|/compact", "|go on", "👍|and then?"]);
    core.stop().await;
}

// Reactions share the fate of the prompt they go with. Once that is handed over, neither is given
// again, also when the harness refuses it or the core crashes meanwhile (D-037). When the driver had
// ended and never got it, the next one gets both (D-139). Catches reactions brought twice, or lost
// with a prompt that is not.
#[tokio::test(start_paused = true)]
async fn reactions_share_the_fate_of_their_prompt() {
    for (case, next) in [
        ("it is refused", vec!["|again"]),
        ("the core crashes", vec!["|again"]),
        ("the driver had ended", vec!["👍|go on", "|again"]),
    ] {
        let chat = Chat::new().await;
        let (driver, harness) = scripted("reader", plain());
        let ends = harness.clone();
        let driver = driver.takes(move |_| match case {
            "it is refused" => Takes::Refuses(Refusal::new(Reason::Failed)),
            "the core crashes" => Takes::Never,
            _ => {
                ends.end();
                Takes::Refuses(Refusal::ended())
            }
        });
        let core = chat.start_with(driver, "").await;
        chat.reacts(&owner(), "👍");
        chat.owner_writes("go on").await;
        assert_eq!(prompts(&harness), ["👍|go on"], "{case}");
        core.crash().await;
        let (core, harness) = chat.start("").await;
        chat.owner_writes("again").await;
        assert_eq!(prompts(&harness), next, "{case}");
        core.stop().await;
    }
}

// Catches a chat full of reactions that makes the state, or a prompt, as large as somebody likes.
#[tokio::test(start_paused = true)]
async fn a_chat_holds_the_latest_sixteen_reactions() {
    let chat = Chat::new().await;
    let (core, harness) = chat.start("").await;
    for emoji in 'a'..='t' {
        chat.reacts(&owner(), &emoji.to_string());
    }
    chat.owner_writes("go on").await;
    assert_eq!(prompts(&harness), ["efghijklmnopqrst|go on"]);
    core.stop().await;
}

// A prompt can wait for minutes, for its files or for the harness (D-197, D-244). It brings what the
// chat shows as it is handed over. Catches reactions read as the message comes, with a text that was
// edited since, or to a message that is gone.
#[tokio::test(start_paused = true)]
async fn a_prompt_that_waited_brings_what_the_chat_shows_by_then() {
    let chat = Chat::new().await;
    let ready = Arc::new(AtomicBool::new(true));
    let (driver, harness) = scripted("reader", plain());
    let is_ready = ready.clone();
    let driver = driver.ready_when(move |_| is_ready.load(SeqCst));
    let core = chat.start_with(driver, "").await;
    chat.owner_writes("hello").await;
    let gone = says(&chat.mdk, "Never mind.").await;
    chat.reacts(&owner(), "👍");
    chat.mdk.reacts(&owner(), &group(1), &gone, "👎", 1000);
    ready.store(false, SeqCst);
    chat.owner_writes("go on").await;
    assert_eq!(prompts(&harness), ["|hello"]);

    chat.mdk.disappears(&gone);
    let edit = rules::words("All done.", Some(&chat.said));
    let token = rules::token("the edit", Some("Done."));
    rules::send(&chat.mdk, &group(1), &edit, &token)
        .await
        .unwrap();
    ready.store(true, SeqCst);
    let id = harness.prompts()[0].chat.id.clone();
    harness.emit(Output::AskAgain(id));
    goes_on().await;
    chat.owner_writes("and then?").await;
    assert_eq!(prompts(&harness), ["|hello", "👍|go on", "|and then?"]);
    assert_eq!(harness.prompts()[1].reactions[0].text, "All done.");
    core.stop().await;
}
