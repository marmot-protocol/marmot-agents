//! One stand-in for MDK, behind [`Side`], for tests that run the core with no MDK and no relay, on
//! a paused clock. It keeps the rules of the real side by itself, and `rules.rs` holds both to
//! them. The test says who is in which chat, what arrives and what goes wrong ([`Mdk::goes`]), and
//! looks at what the core sent.

use cgka_traits::agent_events::{validate_agent_item_edit_tags, validate_agent_item_tags};
use futures_util::FutureExt;
use marmot_agent::carrier::{self, Asked, EDIT_KIND, REQUEST_KIND};
use marmot_agent::config::Config;
use marmot_agent::files::Outgoing;
use marmot_agent::marmot::{
    FileFailed, Incoming, Live, Message, NotNow, Outcome, Page, SendFailed, Side, Subscribed,
};
use marmot_agent::{EventKey, GroupKey, Heard, HeardRequest, PubKey, Sending, Token, Where};
use marmot_agent_events::TurnId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// The kind of a chat message.
const CHAT: u64 = 9;

/// The agent's owner, who writes everything that arrives.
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
    /// To say who is in a group.
    Members(&'a GroupKey),
    TwoPeople(&'a GroupKey),
    /// To list the invitations. When MDK cannot, the core sees none.
    Invitations,
    /// Whether to accept an invitation.
    Decide(bool),
    Stored,
    /// To take a send to a group that it has not taken yet.
    Send(&'a GroupKey, &'a Sending),
    /// To say what comes live, which the core asks again and again as its loop goes round. It
    /// always goes well.
    Next,
}

/// How a call goes.
pub enum Goes {
    Well,
    /// Well, after this long, if the core still waits then.
    After(Duration),
    /// MDK cannot now, and does nothing.
    NotNow,
    /// MDK never answers. Only for a call that the core waits for.
    Never,
    /// MDK takes it, and its answer is lost. Only for a send.
    Lost,
    /// MDK takes it, and says that it has it queued: it went, once it is asked again. Only for a
    /// send.
    Queued,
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
    token: Token,
    bytes: carrier::Outgoing,
    /// Whether it has disappeared since, and MDK's record of its token with it.
    gone: bool,
}

struct Chat {
    group: GroupKey,
    members: Vec<PubKey>,
    /// Who invited the agent, until it decides.
    invited_by: Option<PubKey>,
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
    rows: Vec<Row>,
    sent: Vec<Sent>,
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

    /// The next place, and the event that goes there.
    fn next(&self) -> (i64, EventKey) {
        let place = self.rows.len() as i64 + 1;
        (place, EventKey(format!("{place:064x}")))
    }

    /// What `group` is now: the last group that took its place, or else itself.
    fn head<'a>(&'a self, mut group: &'a GroupKey) -> &'a GroupKey {
        while let Some(new) = self.replaced.get(group) {
            group = new;
        }
        group
    }

    /// What went to `group` under `token`: each group has tokens of its own.
    fn sent_under(&self, group: &GroupKey, token: &str) -> Option<&Sent> {
        let head = self.head(group);
        (self.sent.iter()).find(|sent| self.head(&sent.group) == head && sent.token.mdk == token)
    }
}

type How = Box<dyn FnMut(&Call) -> Goes + Send>;

#[derive(Clone)]
pub struct Mdk {
    agent: PubKey,
    state: Arc<Mutex<State>>,
    how: Arc<Mutex<How>>,
}

impl Mdk {
    /// The agent in no chat.
    pub fn new() -> Self {
        Self {
            agent: PubKey(format!("a9{:062x}", 1)),
            state: Arc::default(),
            how: Arc::new(Mutex::new(Box::new(|_| Goes::Well))),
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

    /// `by` invites the agent to `group`, a chat of the two.
    pub fn invite(&self, group: &GroupKey, by: &PubKey) {
        self.state().put(Chat {
            group: group.clone(),
            members: vec![self.agent.clone(), by.clone()],
            invited_by: Some(by.clone()),
        });
    }

    /// The owner writes to `group`, and it arrives in second `arrived`. Gives the message as MDK
    /// announces it, with no place.
    pub fn owner_writes(&self, group: &GroupKey, text: &str, arrived: u64) -> Message {
        self.arrives(group, CHAT, text, Vec::new(), arrived)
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
        let out = carrier::request(&self.agent, target, asked, "asked");
        self.arrives(group, out.kind, &out.content, out.tags, arrived)
    }

    fn arrives(
        &self,
        group: &GroupKey,
        kind: u64,
        content: &str,
        tags: Vec<Vec<String>>,
        arrived: u64,
    ) -> Message {
        let mut state = self.state();
        let (place, event) = state.next();
        let message = Message {
            group: group.clone(),
            event,
            sender: owner(),
            sender_name: None,
            kind,
            content: content.into(),
            tags,
            recorded_at: arrived,
            received_at: arrived,
            order: Some(place),
            source_epoch: None,
        };
        state.rows.push(Row {
            place,
            group: group.clone(),
            message: Some(message.clone()),
        });
        Message {
            order: None,
            ..message
        }
    }

    /// The agent said something in `group` before the test's core ran, as its old connector.
    pub fn agent_wrote(&self, group: &GroupKey) {
        let mut state = self.state();
        let (place, _) = state.next();
        state.rows.push(Row {
            place,
            group: group.clone(),
            message: None,
        });
    }

    /// What others sent to `group`, in the order MDK stored it.
    pub fn messages(&self, group: &GroupKey) -> Vec<Message> {
        (self.state().rows.iter())
            .filter(|row| row.group == *group)
            .filter_map(|row| row.message.clone())
            .collect()
    }

    /// What the agent sent, oldest first.
    pub fn sent(&self) -> Vec<Sent> {
        self.state().sent.clone()
    }

    /// What the agent sent as `event` disappears.
    pub fn disappears(&self, event: &EventKey) {
        let mut state = self.state();
        let sent = state.sent.iter_mut().find(|sent| sent.event == *event);
        sent.expect("the agent sent it").gone = true;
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

    /// For a call that the core waits for.
    async fn answers(&self, call: Call<'_>) -> Result<(), NotNow> {
        match self.how(&call) {
            Goes::Well => Ok(()),
            Goes::After(wait) => {
                tokio::time::sleep(wait).await;
                Ok(())
            }
            Goes::NotNow => Err(NotNow),
            Goes::Never => std::future::pending().await,
            Goes::Lost | Goes::Queued => panic!("only a send can go so"),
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
        match events.recv().await {
            Some(live) => live,
            None => std::future::pending().await,
        }
    }

    async fn publish_name(&self, _name: &str, _relays: &[String]) -> Result<(), NotNow> {
        self.answers(Call::PublishName).await
    }

    async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        let state = self.state();
        let chat = match state.joined(&message.group) {
            Some(chat) if message.sender != self.agent => Where {
                group: message.group,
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
                    event: message.event,
                    author: message.sender,
                    author_name,
                    // A test's seconds are not this machine's.
                    age_secs: 0,
                    target,
                    asked,
                })
            }));
        }
        Ok(Some(Incoming::Heard(Heard {
            chat,
            event: message.event,
            author: message.sender,
            author_name,
            text: message.content,
            reply_to: None,
            mentions_agent: false,
            attachments: Vec::new(),
            incoming_files: Vec::new(),
        })))
    }

    fn invitations(&self) -> Vec<(GroupKey, Option<PubKey>)> {
        if self.can(Call::Invitations).is_err() {
            return Vec::new();
        }
        (self.state().chats.iter())
            .filter(|chat| chat.invited_by.is_some())
            .map(|chat| (chat.group.clone(), chat.invited_by.clone()))
            .collect()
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
        let rows: Vec<&Row> = (state.rows.iter())
            .filter(|row| row.group == *group && row.place > after)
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
        let refused = SendFailed::Refused { gone: false };
        let bytes = bytes(what).ok_or(refused.clone())?;
        let group = &self.state().head(group).clone();
        // MDK answers a token it took before anything can go wrong with the send.
        if let Some(sent) = self.state().sent_under(group, &token.mdk) {
            let same = sent.bytes == bytes && sent.token.edits == token.edits;
            return match sent {
                sent if sent.gone => Err(SendFailed::Forgotten),
                sent if same => Ok(sent.event.clone()),
                _ => Err(refused),
            };
        }
        let how = self.how(&Call::Send(group, what));
        match how {
            Goes::After(wait) => tokio::time::sleep(wait).await,
            Goes::NotNow => return Err(SendFailed::Busy),
            Goes::Never => std::future::pending().await,
            Goes::Well | Goes::Lost | Goes::Queued => {}
        }
        let mut state = self.state();
        if state.joined(group).is_none() {
            return Err(refused);
        }
        let mut what = what.clone();
        if let Some(edited) = edited(&mut what) {
            let first = token.edits.as_deref().expect("edits go by their token");
            let first = state.sent_under(group, first).filter(|first| !first.gone);
            *edited = first.ok_or(SendFailed::FirstGone)?.event.clone();
        }
        let (place, event) = state.next();
        state.rows.push(Row {
            place,
            group: group.clone(),
            message: None,
        });
        state.sent.push(Sent {
            group: group.clone(),
            event: event.clone(),
            at: Instant::now(),
            what,
            token: token.clone(),
            bytes,
            gone: false,
        });
        match how {
            Goes::Lost => Err(SendFailed::Unknown),
            Goes::Queued => Err(SendFailed::Pending(event)),
            _ => Ok(event),
        }
    }

    async fn send_file(
        &self,
        _group: &GroupKey,
        _file: &Outgoing,
        _turn: Option<&TurnId>,
    ) -> Result<EventKey, FileFailed> {
        Err(FileFailed::Failed)
    }

    fn outcome(&self, group: &GroupKey, token: &Token) -> Result<Outcome, NotNow> {
        Ok(match self.state().sent_under(group, &token.mdk) {
            Some(sent) if sent.gone => Outcome::Forgotten,
            Some(sent) => Outcome::Went(sent.event.clone()),
            None => Outcome::NotTaken,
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
