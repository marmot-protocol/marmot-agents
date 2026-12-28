//! One stand-in for MDK, behind [`Side`], for tests that run the core with no MDK and no relay, on
//! a paused clock. It keeps the rules of the real side by itself, and `rules.rs` holds both to
//! them. The test says who is in which chat, what arrives and what goes wrong ([`Mdk::goes`]), and
//! looks at what the core sent.
//!
//! It forgets a token only with the event that a test has disappear. The real side also says so of
//! a token it does not know, once the first try is older than the group keeps its messages, which
//! its own tests check (`tests/marmot.rs`).
//!
//! Of what others send, it knows words, requests and reactions. A page holds any item too, where the
//! real side leaves out all but session items, and a test in which one comes live fails.

use super::taken::Taken;
use cgka_traits::agent_events::{validate_agent_item_edit_tags, validate_agent_item_tags};
use futures_util::FutureExt;
use marmot_agent::carrier::{self, Asked, EDIT_KIND, REQUEST_KIND};
use marmot_agent::config::Config;
use marmot_agent::files::{Folders, Outgoing};
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, MediaDownloadFailed, Message, NotNow, Outcome, Page, SendFailed,
    Side, Subscribed,
};
use marmot_agent::{
    EventKey, GroupKey, Heard, HeardReaction, HeardRequest, HeldReaction, IncomingFile, PubKey,
    Sending, Token, Where,
};
use marmot_agent_driver::Refusal;
use marmot_agent_events::TurnId;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// The kind of a chat message.
const CHAT: u64 = 9;
/// The kind of a reaction.
const REACTION: u64 = 7;

/// The agent's owner, who writes everything that arrives but what [`Mdk::asks`] sends.
pub fn owner() -> PubKey {
    PubKey(format!("0e{:062x}", 1))
}

/// Somebody else.
pub fn someone() -> PubKey {
    PubKey(format!("5e{:062x}", 1))
}

pub fn group(n: u8) -> GroupKey {
    GroupKey(format!("6c{n:062x}"))
}

/// What `author` writes to `group`, for [`Mdk::arrives`] in second `arrived`.
pub fn written(author: &PubKey, group: &GroupKey, text: &str, arrived: u64) -> Message {
    Message {
        group: group.clone(),
        event: EventKey(String::new()),
        sender: author.clone(),
        sender_name: None,
        kind: CHAT,
        content: text.into(),
        tags: Vec::new(),
        recorded_at: arrived,
        received_at: arrived,
        order: None,
        source_epoch: None,
    }
}

/// The settings of a core on the stand-in, with `more` at their top.
pub fn config(more: &str) -> Config {
    let settings = format!(
        "{more}home = \"/unused\"\nrelays = [\"wss://relay.invalid\"]\nowner = \"{}\"\n[connector]\n",
        owner().as_str()
    );
    Config::parse(&settings).unwrap()
}

/// What the core asks of MDK, for a test to say how it goes.
pub enum Call<'a> {
    PublishName,
    Groups,
    /// To say which group took the place of this one.
    Head(&'a GroupKey),
    /// To say who is in a group.
    Members(&'a GroupKey),
    TwoPeople(&'a GroupKey),
    /// To list the invitations.
    Invitations,
    /// Whether to accept an invitation.
    Decide(bool),
    Stored,
    /// To say what a message is to the agent.
    Incoming(&'a Message),
    /// To say what the chat shows of some reactions.
    Reactions,
    /// To take a send to a group that it has not taken yet.
    Send(&'a GroupKey, &'a Sending),
    /// To let a send go that it has queued, which it does whether or not the core asks. It is asked
    /// each time the core tries the send again or asks what became of it, and each time the test
    /// looks at what was sent. Unless that goes well, MDK keeps it queued.
    Queued,
    /// To upload a file and send it.
    SendFile,
    /// To download the file of a message.
    Download,
    /// To read a file that the agent asks to send. A thread waits for it, and as long as one does, the
    /// paused clock moves only when it is told.
    ReadFile,
    /// To say what comes live, which the core asks again and again as its loop goes round. It
    /// always goes well.
    Next,
}

/// How a call goes.
pub enum Goes {
    Well,
    /// Well, after this long, if the core still waits then.
    After(Duration),
    /// Well, once this holds `true`, if the core still waits then, or once the test that could say
    /// so has ended. Only for a call that the core waits for.
    Held(watch::Receiver<bool>),
    /// MDK cannot now, and does nothing.
    NotNow,
    /// MDK never answers. Only for a call that the core waits for.
    Never,
    /// MDK takes it, and its answer is lost. Only for a send or a file.
    Lost,
    /// MDK takes it, and says that it has it queued ([`Call::Queued`]). Only for a send.
    Queued,
}

/// How many calls of one kind there were.
#[derive(Clone, Copy, Default)]
pub struct Calls {
    /// Those still under way.
    pub now: usize,
    /// The most that were at once.
    pub most: usize,
    pub all: usize,
}

/// A call under way, for as long as it lives: one that the core gave up is over.
struct UnderWay(Arc<Mutex<Calls>>);

impl UnderWay {
    fn new(calls: &Arc<Mutex<Calls>>) -> Self {
        let mut so_far = calls.lock().unwrap();
        so_far.all += 1;
        so_far.now += 1;
        so_far.most = so_far.most.max(so_far.now);
        Self(calls.clone())
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.lock().unwrap().now -= 1;
    }
}

/// Something the agent sent.
#[derive(Clone)]
pub struct Sent {
    /// The group it was sent in. One that took its place since shows it before its own.
    pub group: GroupKey,
    pub event: EventKey,
    /// When MDK took it, which is the event's time. MDK keeps only the whole second of it.
    pub at: Instant,
    /// As the core handed it over, but an edit names the event that its token stands for.
    pub what: Sending,
    pub token: Token,
    /// How many times the core handed it over and was told that it went.
    answers: usize,
    bytes: carrier::Outgoing,
    fate: Fate,
}

/// What became of a send that MDK took.
#[derive(Clone, Copy, PartialEq)]
enum Fate {
    Queued,
    Out,
    /// It disappeared, and MDK's record of its token with it.
    Gone,
}

struct Chat {
    group: GroupKey,
    members: Vec<PubKey>,
    /// Until the agent decides on its invitation: who sent it, if MDK can name them.
    invited_by: Option<Option<PubKey>>,
}

/// Something stored, at its place in the one order of all chats. What the agent sent has a place
/// too, and is no message to it.
struct Row {
    place: i64,
    group: GroupKey,
    message: Option<Message>,
}

#[derive(Default)]
struct State {
    chats: Vec<Chat>,
    /// In the order of their places, which count from 1.
    rows: Vec<Row>,
    sent: Vec<Sent>,
    /// Which of `sent` went under a token. Each group has tokens of its own.
    tokens: HashMap<String, Vec<usize>>,
    /// How many sends MDK would never take.
    refused: usize,
    /// Each group that MDK replaced, and the one in its place.
    replaced: HashMap<GroupKey, GroupKey>,
    /// Each invitation decided, and whether it was accepted.
    decided: Vec<(GroupKey, bool)>,
    /// Where the core that subscribed last hears of things.
    live: Option<mpsc::UnboundedSender<Live>>,
}

impl State {
    fn chat(&self, group: &GroupKey) -> Option<&Chat> {
        self.chats.iter().find(|chat| chat.group == *group)
    }

    /// A chat the agent is in.
    fn joined(&self, group: &GroupKey) -> Option<&Chat> {
        self.chat(group).filter(|chat| chat.invited_by.is_none())
    }

    fn put(&mut self, chat: Chat) {
        self.chats.retain(|c| c.group != chat.group);
        self.chats.push(chat);
    }

    /// Stores what `group` got, `message` if others sent it, and gives the event it is.
    fn store(&mut self, group: &GroupKey, message: Option<Message>) -> EventKey {
        let place = self.rows.len() as i64 + 1;
        let event = EventKey(format!("{place:064x}"));
        self.rows.push(Row {
            place,
            group: group.clone(),
            message: message.map(|message| Message {
                event: event.clone(),
                order: Some(place),
                ..message
            }),
        });
        event
    }

    /// What `group` is now: the last group that took its place, or else itself.
    fn head<'a>(&'a self, mut group: &'a GroupKey) -> &'a GroupKey {
        while let Some(new) = self.replaced.get(group) {
            group = new;
        }
        group
    }

    /// What MDK took for `group` under `token`.
    fn sent_under(&self, group: &GroupKey, token: &str) -> Option<&Sent> {
        let head = self.head(group);
        let mut under = self.tokens.get(token)?.iter().map(|at| &self.sent[*at]);
        under.find(|sent| self.head(&sent.group) == head)
    }

    /// Keeps `sent` under its token.
    fn keep(&mut self, sent: Sent) {
        let under = self.tokens.entry(sent.token.mdk.clone()).or_default();
        under.push(self.sent.len());
        self.sent.push(sent);
    }

    /// The words that the agent sent as `event`, as they were last edited, while they are there.
    fn said(&self, event: &EventKey) -> Option<&String> {
        let mut said = None;
        for sent in &self.sent {
            let Sending::Words { text, edit, .. } = &sent.what else {
                continue;
            };
            let there = match edit {
                None => sent.event == *event && sent.fate != Fate::Gone,
                Some(first) => first == event && said.is_some(),
            };
            if there {
                said = Some(text);
            }
        }
        said
    }

    fn sent_as(&mut self, event: &EventKey) -> &mut Sent {
        // Most often it is the last one.
        let sent = self.sent.iter_mut().rfind(|sent| sent.event == *event);
        sent.expect("the agent sent it")
    }
}

type How = Box<dyn FnMut(&Call) -> Goes + Send>;

#[derive(Clone)]
pub struct Mdk {
    agent: PubKey,
    state: Arc<Mutex<State>>,
    how: Arc<Mutex<How>>,
    /// How far the core is with what comes live.
    pub heard: Arc<Mutex<Taken>>,
    uploads: Arc<Mutex<Calls>>,
    downloads: Arc<Mutex<Calls>>,
    reads: Arc<Mutex<Calls>>,
}

impl Mdk {
    /// The agent in no chat.
    pub fn new() -> Self {
        Self {
            agent: PubKey(format!("a9{:062x}", 1)),
            state: Arc::default(),
            how: Arc::new(Mutex::new(Box::new(|_| Goes::Well))),
            heard: Arc::default(),
            uploads: Arc::default(),
            downloads: Arc::default(),
            reads: Arc::default(),
        }
    }

    /// The agent in one chat, [`group`] 1, with `others`.
    pub fn with(others: &[PubKey]) -> Self {
        let mdk = Self::new();
        mdk.joins(&group(1), others);
        mdk
    }

    /// The agent is in `group` with `others` from now on, whoever was in it before.
    pub fn joins(&self, group: &GroupKey, others: &[PubKey]) {
        self.state().put(Chat {
            group: group.clone(),
            members: [std::slice::from_ref(&self.agent), others].concat(),
            invited_by: None,
        });
    }

    /// `new`, which the agent is in already, takes the place of `old` (`ReInit`): what is in `old` is
    /// in `new` from now on.
    pub fn moves(&self, old: &GroupKey, new: &GroupKey) {
        let mut state = self.state();
        state.chats.retain(|chat| chat.group != *old);
        for row in state.rows.iter_mut().filter(|row| row.group == *old) {
            row.group = new.clone();
            if let Some(message) = &mut row.message {
                message.group = new.clone();
            }
        }
        state.replaced.insert(old.clone(), new.clone());
    }

    /// `by` invites the agent to `group`, a chat of the two, or somebody whom MDK cannot name.
    pub fn invite<'a>(&self, group: &GroupKey, by: impl Into<Option<&'a PubKey>>) {
        let by = by.into().cloned();
        self.state().put(Chat {
            group: group.clone(),
            members: vec![self.agent.clone(), by.clone().unwrap_or_else(someone)],
            invited_by: Some(by),
        });
    }

    /// The owner writes to `group`, and it arrives in second `arrived`. Gives the message as MDK
    /// announces it, with no place.
    pub fn owner_writes(&self, group: &GroupKey, text: &str, arrived: u64) -> Message {
        self.arrives(written(&owner(), group, text, arrived))
    }

    /// The owner sends a control to `group`, about the item `target` if they name one, and it
    /// arrives in second `arrived`.
    pub fn owner_asks(
        &self,
        group: &GroupKey,
        target: Option<&EventKey>,
        asked: &Asked,
        arrived: u64,
    ) -> Message {
        self.asks(&owner(), group, target, asked, arrived)
    }

    /// As [`Mdk::owner_asks`], from `author`.
    pub fn asks(
        &self,
        author: &PubKey,
        group: &GroupKey,
        target: Option<&EventKey>,
        asked: &Asked,
        arrived: u64,
    ) -> Message {
        self.arrives(self.request(author, group, target, asked, arrived))
    }

    /// What `author` sends with [`Mdk::asks`], for [`Mdk::arrives`].
    pub fn request(
        &self,
        author: &PubKey,
        group: &GroupKey,
        target: Option<&EventKey>,
        asked: &Asked,
        arrived: u64,
    ) -> Message {
        let out = carrier::request(&self.agent, target, asked, "asked");
        Message {
            kind: out.kind,
            content: out.content,
            tags: out.tags,
            ..written(author, group, "", arrived)
        }
    }

    /// `author` reacts with `emoji` to what the agent sent to `group` as `target`, and it arrives in
    /// second `arrived`.
    pub fn reacts(
        &self,
        author: &PubKey,
        group: &GroupKey,
        target: &EventKey,
        emoji: &str,
        arrived: u64,
    ) -> Message {
        self.arrives(Message {
            kind: REACTION,
            tags: vec![vec!["e".into(), target.0.clone()]],
            ..written(author, group, emoji, arrived)
        })
    }

    /// MDK stores `message`, as an event of its own. Gives it as MDK announces it, with no place.
    pub fn arrives(&self, message: Message) -> Message {
        let event = self.state().store(&message.group, Some(message.clone()));
        Message { event, ..message }
    }

    /// The agent said something in `group` before the test's core ran, as its old connector.
    pub fn agent_wrote(&self, group: &GroupKey) {
        self.state().store(group, None);
    }

    /// What others sent to `group`, in the order MDK stored it.
    pub fn messages(&self, group: &GroupKey) -> Vec<Message> {
        (self.state().rows.iter())
            .filter(|row| row.group == *group)
            .filter_map(|row| row.message.clone())
            .collect()
    }

    /// What the agent sent and MDK let go, oldest first.
    pub fn sent(&self) -> Vec<Sent> {
        let mut sent = self.state().sent.clone();
        sent.retain(|sent| sent.fate != Fate::Queued || self.lets_go(sent));
        sent
    }

    /// As [`Mdk::sent`], with each as often as the core handed it over and was told that it went.
    /// MDK posts it once, so more than once was for nothing, unless the core did not hear it before.
    /// Nobody would see here that MDK refused a send, so that fails the test.
    pub fn answered(&self) -> Vec<Sent> {
        let refused = self.state().refused;
        assert_eq!(refused, 0, "MDK refused a send");
        let each = |sent: Sent| std::iter::repeat_n(sent.clone(), sent.answers.max(1));
        self.sent().into_iter().flat_map(each).collect()
    }

    /// What the agent sent as `event` disappears.
    pub fn disappears(&self, event: &EventKey) {
        self.state().sent_as(event).fate = Fate::Gone;
    }

    /// The files the agent sent, or tried to.
    pub fn uploads(&self) -> Calls {
        *self.uploads.lock().unwrap()
    }

    /// The files that the core asked for of what others sent.
    pub fn downloads(&self) -> Calls {
        *self.downloads.lock().unwrap()
    }

    /// The core's reads of files that the agent asks to send.
    pub fn reads(&self) -> Calls {
        *self.reads.lock().unwrap()
    }

    /// The groups whose invitations the agent accepted, or declined.
    pub fn decided(&self, accepted: bool) -> Vec<GroupKey> {
        (self.state().decided.iter())
            .filter(|(_, accept)| *accept == accepted)
            .map(|(group, _)| group.clone())
            .collect()
    }

    /// What a core that subscribes in second `since` runs on.
    pub fn subscribe(&self, since: u64) -> Subscribed<mpsc::UnboundedReceiver<Live>> {
        let (live, events) = mpsc::unbounded_channel();
        self.state().live = Some(live);
        Subscribed { events, since }
    }

    /// Tells the core that subscribed last.
    pub fn announce(&self, live: Live) {
        let state = self.state();
        let core = state.live.as_ref().expect("a core subscribed");
        core.send(live).unwrap();
    }

    /// From now on, each call goes as `how` says.
    pub fn goes(&self, how: impl FnMut(&Call) -> Goes + Send + 'static) {
        *self.how.lock().unwrap() = Box::new(how);
    }

    /// From now on, every call goes well.
    pub fn recovers(&self) {
        self.goes(|_| Goes::Well);
    }

    fn how(&self, call: &Call) -> Goes {
        (self.how.lock().unwrap())(call)
    }

    /// How a call goes that the core waits for, once its wait is over.
    async fn waited(&self, call: Call<'_>) -> Goes {
        match self.how(&call) {
            Goes::After(wait) => tokio::time::sleep(wait).await,
            Goes::Held(mut held) => drop(held.wait_for(|go| *go).await),
            Goes::Never => std::future::pending().await,
            goes => return goes,
        }
        Goes::Well
    }

    /// For a call that the core waits for.
    async fn answers(&self, call: Call<'_>) -> Result<(), NotNow> {
        match self.waited(call).await {
            Goes::Well => Ok(()),
            Goes::NotNow => Err(NotNow),
            _ => panic!("only a send can go so"),
        }
    }

    /// For a call that MDK answers at once.
    fn can(&self, call: Call) -> Result<(), NotNow> {
        match self.how(&call) {
            Goes::Well => Ok(()),
            Goes::After(wait) => {
                // Nothing can wait here, but the first poll moves the paused clock on.
                let _ = tokio::time::advance(wait).now_or_never();
                Ok(())
            }
            Goes::NotNow => Err(NotNow),
            _ => panic!("the core does not wait for this call"),
        }
    }

    /// Whether `sent`, which MDK has queued, goes out now.
    fn lets_go(&self, sent: &Sent) -> bool {
        let goes = matches!(self.how(&Call::Queued), Goes::Well);
        if goes {
            self.state().sent_as(&sent.event).fate = Fate::Out;
        }
        goes
    }

    /// Tells the core that what it handed over went as `event`. The answer comes from MDK's engine,
    /// and other tasks run meanwhile: the core can stop, and not hear that MDK has it.
    async fn went(&self, event: EventKey) -> Result<EventKey, SendFailed> {
        self.state().sent_as(&event).answers += 1;
        tokio::task::yield_now().await;
        Ok(event)
    }

    fn refuses(&self) -> SendFailed {
        self.state().refused += 1;
        SendFailed::Refused { gone: false }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl Side for Mdk {
    type Events = mpsc::UnboundedReceiver<Live>;

    fn agent(&self) -> &PubKey {
        &self.agent
    }

    async fn next(&self, events: &mut Self::Events) -> Live {
        self.how(&Call::Next);
        self.heard.lock().unwrap().waits();
        let Some(live) = events.recv().await else {
            return std::future::pending().await;
        };
        self.heard.lock().unwrap().took_one();
        live
    }

    async fn publish_name(&self, _name: &str, _relays: &[String]) -> Result<(), NotNow> {
        self.answers(Call::PublishName).await
    }

    async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        self.answers(Call::Incoming(&message)).await?;
        let state = self.state();
        let chat = match state.joined(&message.group) {
            Some(chat) if message.sender != self.agent => Where {
                group: message.group.clone(),
                name: None,
                direct: chat.members.len() == 2,
                members: chat.members.len(),
            },
            _ => return Ok(None),
        };
        let author_name = "Owner".to_string();
        if message.kind == REQUEST_KIND {
            let read = carrier::read_request(&self.agent, &message.tags);
            return Ok(read.map(|(target, asked)| {
                Incoming::Asked(HeardRequest {
                    chat,
                    // As it arrived: a test's seconds are not this machine's.
                    age_secs: message.age(message.received_at),
                    event: message.event,
                    author: message.sender,
                    author_name,
                    target,
                    asked,
                })
            }));
        }
        if message.kind == REACTION {
            let target = message.target().filter(|to| state.said(to).is_some());
            return Ok(target.map(|target| {
                let event = message.event;
                Incoming::Reacted(message.sender, HeldReaction { event, target })
            }));
        }
        assert_eq!(message.kind, CHAT, "the stand-in hears no items");
        let files = message.tags.iter().filter(|tag| tag[0] == "imeta");
        let incoming_files = files.map(|tag| IncomingFile {
            name: "notes.txt".into(),
            media_type: "text/plain".into(),
            imeta: tag.clone(),
            source_epoch: None,
        });
        Ok(Some(Incoming::Heard(Heard {
            chat,
            event: message.event,
            author: message.sender,
            author_name,
            text: message.content,
            reply_to: None,
            mentions_agent: false,
            attachments: Vec::new(),
            incoming_files: incoming_files.collect(),
        })))
    }

    fn reactions(
        &self,
        _group: &GroupKey,
        held: &[HeldReaction],
    ) -> Result<Vec<HeardReaction>, NotNow> {
        self.can(Call::Reactions)?;
        let state = self.state();
        let shown = held.iter().filter_map(|HeldReaction { event, target }| {
            let mut stored = state.rows.iter().filter_map(|row| row.message.as_ref());
            let reaction = stored.find(|message| message.event == *event)?;
            Some(HeardReaction {
                author: reaction.sender.clone(),
                author_name: "Owner".into(),
                emoji: reaction.content.clone(),
                text: state.said(target)?.clone(),
            })
        });
        Ok(shown.collect())
    }

    fn invitations(&self) -> Result<Vec<(GroupKey, Option<PubKey>)>, NotNow> {
        self.can(Call::Invitations)?;
        Ok((self.state().chats.iter())
            .filter_map(|chat| Some((chat.group.clone(), chat.invited_by.clone()?)))
            .collect())
    }

    fn has_sent(&self, group: &GroupKey) -> Result<bool, NotNow> {
        self.can(Call::Stored)?;
        let state = self.state();
        let group = state.head(group);
        Ok((state.rows.iter()).any(|row| row.group == *group && row.message.is_none()))
    }

    async fn decide(&self, group: &GroupKey, accept: bool) -> bool {
        if self.answers(Call::Decide(accept)).await.is_err() {
            return false;
        }
        let mut state = self.state();
        let waits = |chat: &Chat| chat.group == *group && chat.invited_by.is_some();
        let Some(at) = state.chats.iter().position(waits) else {
            return false;
        };
        if accept {
            state.chats[at].invited_by = None;
        } else {
            state.chats.remove(at);
        }
        state.decided.push((group.clone(), accept));
        true
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        self.can(Call::Groups)?;
        Ok((self.state().chats.iter())
            .filter(|chat| chat.invited_by.is_none())
            .map(|chat| chat.group.clone())
            .collect())
    }

    fn lineage_head(&self, group: &GroupKey) -> Result<Option<GroupKey>, NotNow> {
        self.can(Call::Head(group))?;
        Ok(Some(self.state().head(group).clone()))
    }

    fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        self.can(Call::TwoPeople(group))?;
        let state = self.state();
        let two = state.chat(group).filter(|chat| chat.members.len() == 2);
        Ok(two.map(|chat| chat.members.clone()))
    }

    async fn members(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        self.answers(Call::Members(group)).await?;
        Ok(self.state().chat(group).map(|chat| chat.members.clone()))
    }

    fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow> {
        self.can(Call::Stored)?;
        let state = self.state();
        let group = state.head(group);
        let rows: Vec<&Row> = (state.rows.iter())
            .skip(after.max(0) as usize)
            .filter(|row| row.group == *group)
            .take(limit)
            .collect();
        Ok(Page {
            messages: rows.iter().filter_map(|row| row.message.clone()).collect(),
            last: rows.last().map(|row| row.place),
            more: rows.len() == limit,
        })
    }

    async fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
        let bytes = bytes(what).ok_or_else(|| self.refuses())?;
        let group = &self.state().head(group).clone();
        // MDK answers a token it took before anything can go wrong with the send.
        let taken = self.state().sent_under(group, &token.mdk).cloned();
        if let Some(sent) = taken {
            if sent.fate == Fate::Gone {
                return Err(SendFailed::Forgotten);
            }
            if sent.bytes != bytes || sent.token.edits != token.edits {
                return Err(self.refuses());
            }
            if sent.fate == Fate::Queued {
                let goes = self.answers(Call::Queued).await;
                goes.map_err(|NotNow| SendFailed::Pending(sent.event.clone()))?;
                self.state().sent_as(&sent.event).fate = Fate::Out;
            }
            return self.went(sent.event).await;
        }
        let how = self.waited(Call::Send(group, what)).await;
        if matches!(how, Goes::NotNow) {
            return Err(SendFailed::Busy);
        }
        if self.state().joined(group).is_none() {
            return Err(self.refuses());
        }
        let mut what = what.clone();
        if let Some(edited) = edited(&mut what) {
            let first = token.edits.as_deref().expect("edits go by their token");
            let state = self.state();
            let first = state.sent_under(group, first);
            let first = first.filter(|first| first.fate != Fate::Gone);
            *edited = first.ok_or(SendFailed::FirstGone)?.event.clone();
        }
        let event = self.state().store(group, None);
        self.state().keep(Sent {
            group: group.clone(),
            event: event.clone(),
            at: Instant::now(),
            what,
            token: token.clone(),
            answers: 0,
            bytes,
            fate: match how {
                Goes::Queued => Fate::Queued,
                _ => Fate::Out,
            },
        });
        match how {
            Goes::Lost => Err(SendFailed::Unknown),
            Goes::Queued => Err(SendFailed::Pending(event)),
            _ => self.went(event).await,
        }
    }

    async fn send_file(
        &self,
        group: &GroupKey,
        _file: &Outgoing,
        _turn: Option<&TurnId>,
    ) -> Result<EventKey, FileFailed> {
        let _under_way = UnderWay::new(&self.uploads);
        let how = self.waited(Call::SendFile).await;
        let mut state = self.state();
        if matches!(how, Goes::NotNow) {
            return Err(FileFailed::Busy);
        }
        if state.joined(group).is_none() {
            return Err(FileFailed::Failed);
        }
        let event = state.store(group, None);
        match how {
            Goes::Lost => Err(FileFailed::Failed),
            _ => Ok(event),
        }
    }

    fn read_file(&self, folders: &Folders, path: &Path) -> Result<Outgoing, Refusal> {
        let _under_way = UnderWay::new(&self.reads);
        let read = tokio::runtime::Handle::current().block_on(self.answers(Call::ReadFile));
        read.expect("what refuses a file is the folder it is in");
        folders.read(path)
    }

    async fn download_media(
        &self,
        _group: &GroupKey,
        _file: &IncomingFile,
        _allow_loopback: bool,
    ) -> Result<Vec<u8>, MediaDownloadFailed> {
        let _under_way = UnderWay::new(&self.downloads);
        let there = self.answers(Call::Download).await;
        there.map_err(|NotNow| MediaDownloadFailed::Failed)?;
        Ok(b"hello".to_vec())
    }

    fn outcome(&self, group: &GroupKey, token: &Token) -> Result<Outcome, NotNow> {
        let Some(sent) = self.state().sent_under(group, &token.mdk).cloned() else {
            return Ok(Outcome::NotTaken);
        };
        Ok(match sent.fate {
            Fate::Gone => Outcome::Forgotten,
            Fate::Queued if !self.lets_go(&sent) => Outcome::Queued(sent.event),
            _ => Outcome::Went(sent.event),
        })
    }
}

/// The event that an edit names.
fn edited(what: &mut Sending) -> Option<&mut EventKey> {
    match what {
        Sending::Item { item, .. } => item.first.as_mut(),
        Sending::Words { edit, .. } => edit.as_mut(),
    }
}

/// What MDK is handed for a send. It never reads the event that an edit names, and goes by the
/// edit's token. `None` when it refuses the send: too large, or an item it cannot read.
fn bytes(what: &Sending) -> Option<carrier::Outgoing> {
    match what {
        Sending::Item { item, .. } => {
            let mut out = carrier::item(item).ok()?;
            let reads = if out.edits().is_some() {
                out.tags = out.tags_but_target();
                validate_agent_item_edit_tags(&out.tags).is_ok()
            } else {
                validate_agent_item_tags(&out.tags).is_ok()
            };
            reads.then_some(out)
        }
        Sending::Words {
            text,
            turn,
            remark,
            edit,
            settles,
            thread,
            ..
        } => {
            assert!(thread.is_none(), "the stand-in has no threads");
            let (kind, tags) = match edit {
                Some(_) => (EDIT_KIND, Vec::new()),
                None => (CHAT, carrier::words_tags(turn.as_ref(), *remark, settles)),
            };
            let content = carrier::fit_words(text, &tags).ok()?;
            Some(carrier::Outgoing {
                kind,
                content,
                tags,
            })
        }
    }
}
