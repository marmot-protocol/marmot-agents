//! The Marmot side: what arrives in the agent's groups, turned into what the conversation takes,
//! and what the conversation sends, handed to MDK (D-002).
//!
//! An agent item goes out as kind 1201 and its later versions as MDK's edits of it, and an answer
//! or a control comes in as kind 1202, as [`carrier`] writes and reads them (D-076). The agent's
//! words are chat messages carrying their turn (D-022).

use crate::activity::{FullActivity, owners_chat};
use crate::carrier::{self, EDIT_KIND, ITEM_KIND, REQUEST_KIND};
use crate::config::Config;
use crate::conversation::{
    Heard, HeardQuote, HeardReaction, HeardRequest, HeldReaction, IncomingFile, Sending, Token,
    Where,
};
use crate::files::{Folders, Outgoing};
use crate::groups::Listed;
use crate::home;
use crate::keys::{EventKey, GroupKey, PubKey};
use crate::store::StateKey;
use cgka_traits::GroupId;
use cgka_traits::engine::GroupEvent;
use marmot_account::{AccountHome, AccountHomeError, AccountSummary};
use marmot_agent_driver::Refusal;
use marmot_agent_events::TurnId;
use marmot_app::{
    AppError, AppMessageQuery, AppMessageRecord, LocalSendStatus, MarmotApp, MarmotAppConfig,
    MarmotAppEvent, MarmotAppRuntime, MediaFileTransferControl, MediaFileUploadAttachmentRequest,
    MediaFileUploadRequest,
};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// The kind of a chat message.
const CHAT: u64 = 9;
/// The kind of an emoji reaction.
const REACTION: u64 = cgka_traits::app_event::MARMOT_APP_EVENT_KIND_REACTION;
/// What a quote says in place of a message its author deleted (D-185).
const QUOTE_DELETED: &str = "[this message was deleted]";
/// And in place of one the chat no longer shows for another reason.
const QUOTE_GONE: &str = "[this message is not available]";
/// How much of a message a quote holds, in characters (D-187).
const QUOTE_MAX_CHARS: usize = 2_000;
/// How many of a message's files a quote names, and how much of each one's name and type, in
/// characters (D-188).
const QUOTE_MAX_FILES: usize = 16;
const QUOTE_MAX_FILE_CHARS: usize = 200;
/// How much of the message it is to, and of the emoji, comes with a reaction, in characters
/// (D-237). An app can send any text as the emoji.
const REACTED_MAX_CHARS: usize = 200;
const EMOJI_MAX_CHARS: usize = 32;

/// Opens the account home the settings name: its accounts, and MDK's app and runtime on it.
/// This is what first opens the store, which MDK upgrades forward only. MDK holds the home for as
/// long as the app or a runtime made from it lives, so a second core on the same home is refused
/// here, and the two never write over each other's state, which lives in the same home. One that a
/// restore left in parts is refused as well: what is still aside in it would be missed or made anew
/// (D-245).
pub fn open(config: &Config) -> Result<(AccountHome, MarmotApp, MarmotAppRuntime), String> {
    let whole = || match home::in_parts(&config.home) {
        Ok(false) => Ok(()),
        Ok(true) => Err(format!("the account home {}", home::IN_PARTS)),
        Err(error) => Err(format!(
            "the account home could not be opened ({})",
            error.kind()
        )),
    };
    // First, as MDK tidies the home once it has its lock.
    whole()?;
    start_sqlite();
    let home = AccountHome::open(&config.home);
    let base = if config.white_noise {
        MarmotAppConfig::white_noise()
    } else {
        MarmotAppConfig::default()
    };
    let settings = base.with_allow_loopback_relay_endpoints(config.allow_loopback_relays);
    let app = MarmotApp::try_with_relays_and_account_home_and_config(
        &config.home,
        config.relays.clone(),
        home.clone(),
        settings,
    )
    .map_err(|error| match error {
        // Another process holds the home.
        AppError::RuntimeBusy => {
            "the account home could not be opened; is another core running on it?".into()
        }
        error => format!("the account home could not be opened ({})", kind(&error)),
    })?;
    // And once more with that lock, as a restore may have been at work until then.
    whole()?;
    let runtime = MarmotAppRuntime::new(app.clone());
    Ok((home, app, runtime))
}

/// What kind of error MDK gave, for the log: the system's word for it, or else MDK's own. Its
/// message can name a path, a relay or a group (D-071).
pub fn kind(error: &AppError) -> String {
    match error {
        AppError::Io(error) | AppError::AccountHome(AccountHomeError::Io(error)) => {
            error.kind().to_string()
        }
        error => error.privacy_safe_kind().into(),
    }
}

/// Starts SQLite, and SQLCipher with it, on this thread, once in the process. Call it before
/// anything in the process opens a database through MDK.
///
/// SQLite marks itself started before SQLCipher's own start has run, outside any lock. A second
/// thread that opens and keys a database in that moment finds SQLCipher not started, and MDK
/// reports "An error occurred with PRAGMA key or rekey. PRAGMA key requires a key of one or more
/// characters" (SQLCipher 4.17, issue #96). So only the first databases a process opens, from
/// several threads at once, can fail, and more often the busier the machine. One connection
/// opened here first, behind a `Once`, runs both starts to the end before any other thread can
/// open one.
pub fn start_sqlite() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        // A database in memory needs no file and no key. Should it fail, MDK's own open reports
        // why.
        let _ = rusqlite::Connection::open_in_memory();
    });
}

/// The home's one identity: one agent identity per core (D-072).
pub fn identity(home: &AccountHome) -> Result<AccountSummary, String> {
    let accounts = home.accounts().map_err(|error| {
        let kind = kind(&AppError::AccountHome(error));
        format!("the account home could not be read ({kind})")
    })?;
    let mut signing = accounts.into_iter().filter(|a| a.local_signing);
    match (signing.next(), signing.next()) {
        (Some(account), None) => Ok(account),
        _ => Err("the home must hold exactly one identity; run `marmot-agent init` first".into()),
    }
}

/// The key of the state that `account`'s agent keeps, made from its secret key, which is in `home`
/// (D-249).
pub fn state_key(home: &AccountHome, account: &AccountSummary) -> Result<StateKey, String> {
    let keys = home.load_signing_keys(&account.label).map_err(|error| {
        let kind = kind(&AppError::AccountHome(error));
        format!("the agent's secret key could not be read ({kind})")
    })?;
    let secret = Zeroizing::new(keys.secret_key().to_secret_bytes());
    Ok(StateKey::of(&secret))
}

/// One message as the Marmot side gets it, live or from storage.
#[derive(Clone)]
pub struct Message {
    /// The group.
    pub group: GroupKey,
    /// The event's id.
    pub event: EventKey,
    /// Who sent it.
    pub sender: PubKey,
    /// Their name, when known.
    pub sender_name: Option<String>,
    /// Its kind.
    pub kind: u64,
    /// Its content.
    pub content: String,
    /// Its tags.
    pub tags: Vec<Vec<String>>,
    /// When the sender says it was sent, in seconds.
    pub recorded_at: u64,
    /// When it arrived here, by this machine's clock, in whole seconds: when MDK received it from
    /// a relay, which may be before it was stored and long before it is announced live.
    pub received_at: u64,
    /// Its place in this machine's storage, which only grows: the order messages arrived in here,
    /// whatever their senders' clocks say. Known for a stored message; a live one has none, since
    /// it only wakes its group's reader, which reads it from storage.
    pub order: Option<i64>,
    /// The MLS epoch the message arrived in, when known, for encrypted media key derivation.
    pub source_epoch: Option<u64>,
}

impl Message {
    /// How old it is at `now`, in seconds: as its sender's clock says, but at least as long as it has
    /// been here, since that clock can be ahead.
    pub fn age(&self, now: u64) -> u64 {
        now.saturating_sub(self.recorded_at.min(self.received_at))
    }

    /// The message it replies or reacts to: its first `e` tag, as MDK reads it.
    pub fn target(&self) -> Option<EventKey> {
        let tag = self.tags.iter().find(|t| t.len() >= 2 && t[0] == "e")?;
        Some(EventKey(tag[1].clone()))
    }
}

/// Prints the kind and nothing else (D-071).
impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl From<AppMessageRecord> for Message {
    fn from(record: AppMessageRecord) -> Self {
        Self {
            group: GroupKey(record.group_id_hex),
            event: EventKey(record.message_id_hex),
            sender: PubKey(record.sender),
            sender_name: None,
            kind: record.kind,
            content: record.plaintext,
            tags: record.tags,
            recorded_at: record.recorded_at,
            received_at: record.received_at,
            order: Some(record.insert_order),
            source_epoch: record.source_epoch,
        }
    }
}

impl From<marmot_app::ReceivedMessage> for Message {
    fn from(message: marmot_app::ReceivedMessage) -> Self {
        Self {
            group: GroupKey(hex::encode(message.group_id.as_slice())),
            event: EventKey(message.message_id_hex),
            sender: PubKey(message.sender),
            sender_name: message.sender_display_name,
            kind: message.kind,
            content: message.plaintext,
            tags: message.tags,
            recorded_at: message.recorded_at,
            received_at: message.received_at,
            order: None,
            source_epoch: None,
        }
    }
}

/// MDK could not be read now, for a passing failure: what it was asked for is asked again later,
/// and nothing is taken as read meanwhile. Not "not there", which is an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotNow;

/// What a message is for the conversation.
pub enum Incoming {
    /// A chat message.
    Heard(Heard),
    /// An answer or a control.
    Asked(HeardRequest),
    /// A session item another member sent: that member is an agent (D-175).
    SessionItem(PubKey),
    /// A reaction to one of the agent's own messages, and who reacted (D-237).
    Reacted(PubKey, HeldReaction),
}

/// The agent's account in MDK.
#[derive(Clone)]
pub struct Marmot {
    /// MDK's runtime.
    pub runtime: MarmotAppRuntime,
    /// MDK's app, for what the runtime does not offer.
    pub app: MarmotApp,
    /// The account's label in its home.
    pub label: String,
    /// The agent's public key.
    pub agent: PubKey,
    /// Faults put in the way of sends: none in use. For the tests of what the core does when MDK
    /// fails, as the simulator will put them (`docs/design/verification.md`).
    pub faults: Faults,
}

/// Faults the next sends, the next decisions on an invitation, and the next readings of where a
/// group is, or of where its messages end, meet, one each, oldest first.
#[derive(Clone, Default)]
pub struct Faults {
    next: Arc<Mutex<VecDeque<Fault>>>,
    /// The tokens of sends MDK keeps queued ([`Fault::Held`], [`Fault::Owned`]), until when, until
    /// when its engine has them after that ([`Fault::Owned`]), and the event MDK named when it
    /// took each, once it did.
    held: Arc<Mutex<HashMap<String, Held>>>,
}

/// A send a fault keeps in MDK: until when MDK says it is queued, until when its engine has it
/// after that, and the event MDK named when it took it, once it did.
type Held = (std::time::Instant, std::time::Instant, Option<String>);

/// What a send meets.
pub enum Fault {
    /// The send goes out, and MDK's reply is lost, as when the wait for it runs out.
    LoseReply,
    /// MDK refuses the send with this error, before it takes it.
    Refuse(AppError),
    /// MDK refuses a send for this item key (`<chat>/<item>`) with this error, before it takes it.
    /// Sends for other items pass untouched.
    RefuseKey(String, AppError),
    /// The send meets what MDK says of a try it took and dropped before it went out, as when its
    /// engine fails it. Nothing is handed to MDK; the core tries again under a new token.
    Reject,
    /// MDK cannot say where a group is, the next time a message is read: a passing failure, as
    /// when the group's state cannot be read for a moment.
    PlaceFails,
    /// MDK cannot give what it stored for a group, the next time the core reads it.
    StoredFails,
    /// MDK cannot give what the chat shows of the agent's words, the next time the core reads them
    /// for a reaction.
    WordsFail,
    /// The relays cannot be read for the agent's profile, the next time the core reads it.
    ProfileFails,
    /// The relays that answer hold no profile for the agent, the next time the core reads it.
    ProfileMissing,
    /// The agent's profile is read, and the next publish of its name fails.
    NameFails,
    /// MDK is too busy for an invitation, the next time it is asked to decide on one.
    InviteBusy,
    /// MDK takes the send and keeps it queued this long before its engine takes it, as when the
    /// engine is held up: until then MDK says it is queued.
    Held(Duration),
    /// MDK takes the send and keeps it queued for `queued`, and then says for `owned` that its
    /// engine has it, as it says for good of a send whose publish failed once its engine took
    /// it. After that, MDK says what it says. MDK names the event it took it as throughout.
    Owned {
        /// How long MDK says it is queued, from its first try.
        queued: Duration,
        /// How long MDK then says its engine has it.
        owned: Duration,
    },
}

impl Faults {
    /// The next send meets `fault`.
    pub fn push(&self, fault: Fault) {
        self.next.lock().expect("never poisoned").push_back(fault);
    }

    /// MDK's engine takes the send under `token` now, which a fault keeps queued: from now on MDK
    /// says its engine has it, for as long as the fault said.
    pub fn engine_takes(&self, token: &str) {
        let mut held = self.held.lock().expect("never poisoned");
        if let Some((queued, owned, _)) = held.get_mut(token) {
            let now = std::time::Instant::now();
            *owned = now + owned.saturating_duration_since(*queued);
            *queued = now;
        }
    }

    /// Whether every fault pushed has been met.
    pub fn is_empty(&self) -> bool {
        self.next.lock().expect("never poisoned").is_empty()
    }

    /// The oldest fault for a send of `key`, one that is none of the others.
    fn next_send(&self, key: &str) -> Option<Fault> {
        self.next(|f| match f {
            Fault::PlaceFails
            | Fault::StoredFails
            | Fault::WordsFail
            | Fault::ProfileFails
            | Fault::ProfileMissing
            | Fault::NameFails
            | Fault::InviteBusy => false,
            Fault::RefuseKey(target, _) => target == key,
            _ => true,
        })
    }

    /// Keeps the send under `token` queued for `queued`, from its first try, and then owned by
    /// MDK's engine for `owned`.
    fn hold(&self, token: &str, queued: Duration, owned: Duration) {
        let mut held = self.held.lock().expect("never poisoned");
        let until = std::time::Instant::now() + queued;
        held.entry(token.to_string())
            .or_insert((until, until + owned, None));
    }

    /// MDK took the send under `token`, which a fault keeps, as `event`.
    fn took(&self, token: &str, event: &EventKey) {
        let mut held = self.held.lock().expect("never poisoned");
        if let Some((_, _, named)) = held.get_mut(token) {
            named.get_or_insert_with(|| event.0.clone());
        }
    }

    /// What MDK says of the send under `token` now, if a fault decides it: nothing before MDK
    /// took it.
    fn held(&self, token: &str) -> Option<LocalSendStatus> {
        let held = self.held.lock().expect("never poisoned");
        let (queued, owned, named) = held.get(token)?;
        let message_id_hex = named.clone()?;
        let now = std::time::Instant::now();
        if *queued > now {
            Some(LocalSendStatus::Queued { message_id_hex })
        } else if *owned > now {
            Some(LocalSendStatus::EngineOwned { message_id_hex })
        } else {
            None
        }
    }

    /// The oldest fault `which` picks.
    fn next(&self, which: impl Fn(&Fault) -> bool) -> Option<Fault> {
        let mut faults = self.next.lock().expect("never poisoned");
        let at = faults.iter().position(which)?;
        faults.remove(at)
    }
}

impl Marmot {
    /// What a message is for the conversation, if anything: a chat message, an answer or a
    /// control for this agent, a session item, or a reaction to the agent's words, from someone
    /// else, in a group the agent has accepted. [`NotNow`] when MDK could not say where its group
    /// is, or what it quotes, for a passing failure: the message is read again later, never taken as
    /// one that is not for the agent. A reaction holds up nothing: when MDK cannot say what it is
    /// to, it is taken as one to the agent's words, and [`Marmot::reactions`] looks again.
    pub async fn incoming(&self, message: Message) -> Result<Option<Incoming>, NotNow> {
        if message.sender == self.agent {
            return Ok(None);
        }
        let is_request = message.kind == REQUEST_KIND;
        let session_item = carrier::is_session_item(message.kind, &message.tags);
        let reacted_to = match message.kind {
            REACTION => self.agents_words(&message),
            _ => None,
        };
        if message.kind != CHAT && !is_request && !session_item && reacted_to.is_none() {
            return Ok(None);
        }
        let Some(chat) = self.place(&message.group).await? else {
            return Ok(None);
        };
        if session_item {
            return Ok(Some(Incoming::SessionItem(message.sender)));
        }
        if let Some(target) = reacted_to {
            let event = message.event;
            let reaction = HeldReaction { event, target };
            return Ok(Some(Incoming::Reacted(message.sender, reaction)));
        }
        let author_name = self.name(&message.sender, message.sender_name.clone());
        if is_request {
            let Some((target, asked)) = carrier::read_request(&self.agent, &message.tags) else {
                return Ok(None);
            };
            let age_secs = message.age(now());
            return Ok(Some(Incoming::Asked(HeardRequest {
                chat,
                event: message.event,
                author: message.sender,
                author_name,
                age_secs,
                target,
                asked,
            })));
        }
        let mentions_agent = message
            .tags
            .iter()
            .any(|t| t.len() >= 2 && t[0] == "p" && t[1] == self.agent.as_str());
        let text = without_mention(&message.content, &self.agent);
        let (reply_to, quoted_files) = match self.quoted(&message)? {
            Some((quote, files)) => (Some(quote), files),
            None => (None, Vec::new()),
        };
        let mut incoming_files = incoming_files_of(&message.tags, message.source_epoch);
        // A slash command goes to the harness as typed (D-031): do not pull quoted attachments
        // into a command like `/compact`.
        if !text.starts_with('/') {
            incoming_files.extend(quoted_files);
        }
        Ok(Some(Incoming::Heard(Heard {
            chat,
            event: message.event,
            author: message.sender,
            author_name,
            text,
            reply_to,
            mentions_agent,
            attachments: Vec::new(),
            incoming_files,
        })))
    }

    /// Where a group is: whether it is a direct chat, and how many members it has. `None` for a
    /// group the agent has not accepted, or one MDK no longer has; [`NotNow`] when MDK could not
    /// be read.
    async fn place(&self, group: &GroupKey) -> Result<Option<Where>, NotNow> {
        let Some(id) = group_id(group) else {
            return Ok(None);
        };
        let Some(record) = (self.app)
            .group(&self.label, group.as_str())
            .map_err(|_| NotNow)?
        else {
            return Ok(None);
        };
        if record.pending_confirmation || record.archived {
            return Ok(None);
        }
        if self
            .faults
            .next(|f| matches!(f, Fault::PlaceFails))
            .is_some()
        {
            return Err(NotNow);
        }
        let state = match self.runtime.group_mls_state(&self.label, &id).await {
            Ok(state) => state,
            // Gone for good: there is no one to answer.
            Err(AppError::UnknownGroup(_) | AppError::GroupRemoved(_)) => return Ok(None),
            Err(_) => return Err(NotNow),
        };
        Ok(Some(Where {
            group: group.clone(),
            name: None,
            // MDK marks a direct chat: no name and two members. A named group of two is a group.
            direct: record.direct_member_ids_hex.is_some(),
            members: state.member_count,
        }))
    }

    /// The accounts in `group` now, the agent among them, as MDK lists its members. `None` for a
    /// group MDK no longer has; [`NotNow`] when MDK could not be read.
    pub async fn members(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        let Some(id) = group_id(group) else {
            return Ok(None);
        };
        match self.runtime.group_members(&self.label, &id).await {
            Ok(members) => Ok(Some(
                (members.into_iter())
                    .map(|m| PubKey(m.member_id_hex))
                    .collect(),
            )),
            Err(AppError::UnknownGroup(_) | AppError::GroupRemoved(_)) => Ok(None),
            Err(_) => Err(NotNow),
        }
    }

    /// The two accounts in `group` now, as MDK keeps them for a direct chat: no name and two
    /// accounts, however many devices each has in it. `None` for a named group, one of more or
    /// fewer accounts, or one MDK does not have; [`NotNow`] when MDK could not be read.
    pub fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        let record = (self.app)
            .group(&self.label, group.as_str())
            .map_err(|_| NotNow)?;
        Ok(record
            .and_then(|r| r.direct_member_ids_hex)
            .map(|ids| ids.into_iter().map(PubKey).collect()))
    }

    fn name(&self, person: &PubKey, given: Option<String>) -> String {
        given
            .or_else(|| self.runtime.display_name_for_account_id(person.as_str()))
            .unwrap_or_else(|| "Someone".into())
    }

    /// The message a chat message replies to, read from storage, together with any inbound
    /// attachment descriptors on that message while it is still shown. `None` when it replies to
    /// nothing, or to a message not stored here; [`NotNow`] when storage could not be read. A
    /// message the chat no longer shows is quoted by its author alone, with no attachments
    /// (D-185, D-236).
    fn quoted(&self, message: &Message) -> Result<Option<(HeardQuote, Vec<IncomingFile>)>, NotNow> {
        let Some(target) = message.target() else {
            return Ok(None);
        };
        let record = self
            .runtime
            .message_by_id(&self.label, message.group.as_str(), target.as_str())
            .map_err(|_| NotNow)?;
        let Some(record) = record else {
            return Ok(None);
        };
        // The stored event keeps its first text for good. What the chat shows now is in MDK's
        // timeline: the text as last edited, and none once the message is deleted or invalidated.
        let shown = self
            .runtime
            .message_target(&self.label, message.group.as_str(), target.as_str())
            .map_err(|_| NotNow)?;
        let (text, files) = quoted_content(
            shown.map(|s| (s.deleted, s.invalidated, s.plaintext)),
            &record.tags,
            record.source_epoch,
        );
        let author = PubKey(record.sender);
        Ok(Some((
            HeardQuote {
                event: target,
                author_name: self.name(&author, None),
                author,
                text,
            },
            files,
        )))
    }

    /// The message of the agent's own that a reaction is to: words it sent, which the chat still
    /// shows. `None` for a reaction to anything else, an item such as an approval among them,
    /// where an emoji could be taken for an answer (D-237). When MDK cannot be read for a moment,
    /// it may be to anything: [`Marmot::reactions`] tells before the agent learns of it.
    fn agents_words(&self, reaction: &Message) -> Option<EventKey> {
        let target = reaction.target()?;
        let nothing = matches!(self.shown_words(&reaction.group, &target), Ok(None));
        (!nothing).then_some(target)
    }

    /// The text of a chat message of the agent's own as the chat shows it now, without the files
    /// it carries. `None` when it is no such message, or the chat no longer shows it.
    fn shown_words(&self, group: &GroupKey, message: &EventKey) -> Result<Option<String>, NotNow> {
        let fails = self.faults.next(|f| matches!(f, Fault::WordsFail));
        if fails.is_some() {
            return Err(NotNow);
        }
        let shown = (self.runtime)
            .message_target(&self.label, group.as_str(), message.as_str())
            .map_err(|_| NotNow)?;
        Ok(shown
            .filter(|s| s.sender == self.agent.as_str() && s.kind == CHAT)
            .filter(|s| !s.deleted && !s.invalidated)
            .map(|s| s.plaintext))
    }

    /// Those of `held` that the chat still shows, as it shows them now: one taken back is gone, as
    /// is one whose message is gone, or was never the agent's words (D-237).
    pub fn reactions(
        &self,
        group: &GroupKey,
        held: &[HeldReaction],
    ) -> Result<Vec<HeardReaction>, NotNow> {
        let mut shown = Vec::new();
        for HeldReaction { event, target } in held {
            let reaction = (self.runtime)
                .message_reactions(&self.label, group.as_str(), target.as_str())
                .map_err(|_| NotNow)?
                .into_iter()
                .find(|r| r.reaction_message_id_hex == event.as_str());
            let Some(reaction) = reaction else { continue };
            let Some(text) = self.shown_words(group, target)? else {
                continue;
            };
            let author = PubKey(reaction.sender);
            shown.push(HeardReaction {
                author_name: self.name(&author, None),
                author,
                emoji: excerpt(reaction.emoji, EMOJI_MAX_CHARS),
                text: excerpt(text, REACTED_MAX_CHARS),
            });
        }
        Ok(shown)
    }

    /// Sends something to a group under `token`, and gives back the id of the event it became.
    /// MDK keeps the send under [`Token::mdk`] before it answers (its `submit_*` calls), and a
    /// send tried again under the same token, after an answer that was lost or a restart, gives
    /// back the same event and sends nothing: what went out goes out once. The event comes back
    /// once MDK has taken the send into its engine, which delivers it from there. MDK is asked
    /// once: while it still has the send queued the answer is [`SendFailed::Pending`], and the
    /// core asks again later by trying it again under the same token, with nothing held up
    /// meanwhile. MDK may drop it before its engine takes it ([`SendFailed::Rejected`]), and then
    /// nothing of it went out.
    pub async fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
        let id = group_id(group).ok_or(SendFailed::Refused { gone: false })?;
        let fault = self.faults.next_send(what.key());
        match fault {
            Some(Fault::Refuse(error) | Fault::RefuseKey(_, error)) => {
                return Err(send_failed(&error));
            }
            Some(Fault::Reject) => return Err(SendFailed::Rejected),
            Some(Fault::Held(long)) => self.faults.hold(&token.mdk, long, Duration::ZERO),
            Some(Fault::Owned { queued, owned }) => self.faults.hold(&token.mdk, queued, owned),
            _ => {}
        }
        if let Some(tried) = token.tried_at
            && self.may_have_let_go(group, tried)?
        {
            match self.status(&id, &token.mdk) {
                // MDK still keeps it: tried again, it is answered from what MDK keeps.
                Ok(Some(_)) => {}
                Ok(None) => return Err(SendFailed::Forgotten),
                Err(_) => return Err(SendFailed::Unknown),
            }
        }
        let taken = match self.submit(&id, what, token).await {
            Ok(Taken::Kept(event)) => {
                self.faults.took(&token.mdk, &event);
                event
            }
            // Words an older core sent, without a token: their edit goes as it went then. Sent
            // again, it shows the same text, and adds nothing anyone sees.
            Ok(Taken::Sent(event)) => return Ok(event),
            Err(error) => {
                return Err(match self.status(&id, &token.mdk) {
                    // A try MDK dropped is refused if tried again; that is the drop, not a
                    // refusal.
                    Ok(Some(LocalSendStatus::Rejected | LocalSendStatus::RefusedNewMembers)) => {
                        SendFailed::Rejected
                    }
                    // MDK answers a token it took with what it made of it, before it looks at
                    // the group: so it never took this one, and the group is going or gone.
                    Ok(None) if group_ended(&error) => SendFailed::Refused { gone: false },
                    // Nor this edit: it checks the token before the first event the edit names.
                    Ok(None) if token.edits.is_some() && first_gone(&error) => {
                        SendFailed::FirstGone
                    }
                    // Nor these words: it places a thread message before it keeps it.
                    Ok(None) if in_thread(what) && thread_gone(&error) => SendFailed::ThreadGone,
                    _ => send_failed(&error),
                });
            }
        };
        match self.status(&id, &token.mdk) {
            Ok(Some(LocalSendStatus::EngineOwned { .. } | LocalSendStatus::Completed(_))) => {}
            Ok(Some(LocalSendStatus::Rejected | LocalSendStatus::RefusedNewMembers)) => {
                return Err(SendFailed::Rejected);
            }
            // Queued, or not to be read for a moment: MDK has it, and goes on with it.
            Ok(Some(LocalSendStatus::Queued { .. }) | None) | Err(_) => {
                return Err(SendFailed::Pending(taken));
            }
        }
        if let Some(Fault::LoseReply) = fault {
            return Err(SendFailed::Unknown);
        }
        Ok(taken)
    }

    /// Hands a send to MDK, which keeps it under `token` and gives back the event it will be.
    async fn submit(&self, id: &GroupId, what: &Sending, token: &Token) -> Result<Taken, AppError> {
        let label = &self.label;
        let mdk = token.mdk.clone();
        let accepted = match what {
            Sending::Item { item, .. } => {
                let out = carrier::item(item).map_err(|_| too_large())?;
                if out.edits().is_none() {
                    (self.runtime)
                        .submit_custom_event(label, id, out.kind, out.tags, out.content, mdk)
                        .await?
                } else {
                    // A later version is MDK's edit of the first event, which MDK names from the
                    // token that event went under; the core sent every first event under one.
                    let original = token.edits.clone().ok_or_else(|| {
                        AppError::InvalidAppMessagePayload("no token for the first event".into())
                    })?;
                    let tags = out.tags_but_target();
                    (self.runtime)
                        .submit_tagged_edit_for_local_send(
                            label,
                            id,
                            original,
                            out.content,
                            tags,
                            mdk,
                        )
                        .await?
                }
            }
            Sending::Words {
                edit: Some(target),
                text,
                ..
            } => {
                let text = carrier::fit_words(text, &[]).map_err(|_| too_large())?;
                let Some(original) = token.edits.clone() else {
                    let summary = (self.runtime)
                        .edit_message(label, id, target.as_str(), &text)
                        .await?;
                    let event = summary.message_ids.into_iter().next();
                    return event
                        .map(|e| Taken::Sent(EventKey(e)))
                        .ok_or(AppError::UnknownGroup(String::new()));
                };
                (self.runtime)
                    .submit_tagged_edit_for_local_send(label, id, original, text, Vec::new(), mdk)
                    .await?
            }
            Sending::Words {
                text,
                turn,
                remark,
                settles,
                thread,
                ..
            } => {
                let tags = carrier::words_tags(turn.as_ref(), *remark, settles);
                // Sized with the thread's tags too, which MDK adds to a thread message.
                let sized: Vec<Vec<String>> = (tags.iter().cloned())
                    .chain(thread.iter().flat_map(|t| carrier::thread_tags(t, true)))
                    .collect();
                let text = carrier::fit_words(text, &sized).map_err(|_| too_large())?;
                match thread.as_ref().and_then(|t| t.parent.as_ref()) {
                    // A subagent's words are a thread message under its `task` item, which MDK
                    // tags from that item's place (D-122).
                    Some(parent) => {
                        let parent = parent.as_str().to_string();
                        (self.runtime)
                            .submit_thread_message(label, id, parent, text, Vec::new(), tags, mdk)
                            .await?
                    }
                    None => {
                        (self.runtime)
                            .submit_tagged_text(label, id, text, tags, mdk)
                            .await?
                    }
                }
            }
        };
        Ok(Taken::Kept(EventKey(accepted.message_id_hex)))
    }

    /// Whether MDK may have let go of a token first tried at `tried` (seconds since 1970). MDK
    /// forgets a token with the message it made, and a group's messages disappear once they are
    /// as old as the group says; a message is never older than its first try. An error when MDK
    /// cannot say for a moment.
    fn may_have_let_go(&self, group: &GroupKey, tried: u64) -> Result<bool, SendFailed> {
        let record = (self.app)
            .group(&self.label, group.as_str())
            .map_err(|_| SendFailed::Unknown)?;
        let keep = record.map_or(0, |r| r.message_retention.disappearing_message_secs);
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_secs());
        Ok(keep > 0 && now.saturating_sub(tried) >= keep)
    }

    /// What MDK says became of the send it keeps under `token`.
    fn status(&self, id: &GroupId, token: &str) -> Result<Option<LocalSendStatus>, AppError> {
        if let Some(status) = self.faults.held(token) {
            return Ok(Some(status));
        }
        (self.runtime).local_send_status(&self.label, id, token)
    }

    /// Sends a file to a group as an encrypted attachment, tagged with its turn like the agent's
    /// words (D-022, D-090), and gives back the id of the chat message it became. MDK reads the
    /// file from the core's private copy and encrypts it a piece at a time, so it is never held
    /// in memory whole.
    pub async fn send_file(
        &self,
        group: &GroupKey,
        file: &Outgoing,
        turn: Option<&TurnId>,
    ) -> Result<EventKey, AppError> {
        let id = group_id(group).ok_or_else(|| AppError::UnknownGroup(String::new()))?;
        let request = upload_request(file, turn)?;
        let control = Arc::new(MediaFileTransferControl::default());
        let uploaded = (self.runtime)
            .upload_media_files(&self.label, &id, request, control)
            .await?;
        uploaded
            .sent
            .and_then(|sent| sent.message_ids.into_iter().next())
            .map(EventKey)
            .ok_or(AppError::UnknownGroup(String::new()))
    }

    /// The invitations waiting for a decision, each with who sent it; [`NotNow`] when MDK could not
    /// list them, which is not an agent with none.
    pub fn invitations(&self) -> Result<Vec<(GroupKey, Option<PubKey>)>, NotNow> {
        let pending = (self.app)
            .pending_group_invites(&self.label)
            .map_err(|_| NotNow)?;
        Ok((pending.into_iter())
            .map(|invite| {
                let group = GroupKey(hex::encode(invite.group_id.as_slice()));
                let welcomer = invite.welcomer.map(|w| PubKey(hex::encode(w.as_slice())));
                (group, welcomer)
            })
            .collect())
    }

    /// Whether the agent has sent anything to `group`, by what MDK stored.
    pub fn has_sent(&self, group: &GroupKey) -> Result<bool, NotNow> {
        let query = AppMessageQuery {
            group_id_hex: Some(group.as_str().to_string()),
            ..AppMessageQuery::default()
        };
        let rows = (self.runtime)
            .messages_with_query(&self.label, query)
            .map_err(|_| NotNow)?;
        Ok(rows.iter().any(|row| row.direction == "sent"))
    }

    /// Accepts or declines an invitation. MDK is asked once, since the core's loop waits for the
    /// answer, though not long for a decline: while MDK is busy catching up, the core asks again
    /// later.
    pub async fn decide(&self, group: &GroupKey, accept: bool) -> Result<(), AppError> {
        let id = group_id(group).ok_or_else(|| AppError::UnknownGroup(String::new()))?;
        if (self.faults)
            .next(|f| matches!(f, Fault::InviteBusy))
            .is_some()
        {
            return Err(AppError::AccountWorkerBusy);
        }
        if accept {
            self.runtime
                .accept_group_invite(&self.label, &id)
                .await
                .map(drop)
        } else {
            self.runtime
                .decline_group_invite(&self.label, &id)
                .await
                .map(drop)
        }
    }

    /// The groups the agent has accepted; [`NotNow`] when MDK could not list them, which is not
    /// an account with none.
    pub fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        Ok((self.accepted()?)
            .map(|g| GroupKey(g.group_id_hex))
            .collect())
    }

    /// MDK's record of each group the agent has accepted, for [`Marmot::groups`] and
    /// [`Marmot::listed`] alike.
    fn accepted(&self) -> Result<impl Iterator<Item = marmot_app::AppGroupRecord>, NotNow> {
        let groups = self.app.groups(&self.label).map_err(|_| NotNow)?;
        Ok((groups.into_iter()).filter(|g| !g.pending_confirmation && !g.archived))
    }

    /// The current group id for `group`: `group` itself, or its `ReInit` successor when MDK has
    /// replaced it (e.g. a classical-to-post-quantum upgrade). `None` when MDK does not know
    /// `group`; [`NotNow`] when MDK could not be read.
    pub fn lineage_head(&self, group: &GroupKey) -> Result<Option<GroupKey>, NotNow> {
        let record = self
            .app
            .group(&self.label, group.as_str())
            .map_err(|_| NotNow)?;
        Ok(record.map(|r| GroupKey(r.group_id_hex)))
    }

    /// Each group the agent has accepted, as `marmot-agent groups` shows it to `owner`: its id, its
    /// name, whether it is the owner's two-person chat and whether `activity` lists it (D-136).
    /// [`NotNow`] when MDK could not list them.
    pub fn listed(&self, owner: &PubKey, activity: &FullActivity) -> Result<Vec<Listed>, NotNow> {
        let mut activity = activity.clone();
        for listed in activity.listed_groups().to_vec() {
            if let Some(head) = self.lineage_head(&listed)?
                && head != listed
            {
                activity.rebind(&listed, &head);
            }
        }
        Ok((self.accepted()?)
            .map(|g| {
                let two: Option<Vec<PubKey>> =
                    (g.direct_member_ids_hex).map(|ids| ids.into_iter().map(PubKey).collect());
                let group = GroupKey(g.group_id_hex);
                Listed {
                    owners_chat: owners_chat(&self.agent, owner, two.as_deref()),
                    full_activity: activity.includes(&group),
                    name: g.profile.name,
                    group,
                }
            })
            .collect())
    }

    /// A page of what was stored for a group after `after`, in storage order: at most `limit`
    /// rows, MDK's own paging forward in the order messages arrived here (its
    /// `messages_after_insert_order`), so a message that arrived late with an earlier time is read
    /// in its place. The page holds the chat messages, reactions, answers and controls others
    /// sent, and the session items other agents sent (D-175); its last place counts the rows the
    /// core does not read too, such as the agent's own and other agents' other items.
    pub fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow> {
        if (self.faults)
            .next(|f| matches!(f, Fault::StoredFails))
            .is_some()
        {
            return Err(NotNow);
        }
        let query = AppMessageQuery {
            group_id_hex: Some(group.as_str().to_string()),
            kinds: Some(vec![CHAT, REACTION, REQUEST_KIND, ITEM_KIND, EDIT_KIND]),
            limit: Some(limit),
        };
        let rows = (self.runtime)
            .messages_after_insert_order(&self.label, query, after)
            .map_err(|_| NotNow)?;
        let last = rows.last().map(|r| r.insert_order);
        let more = rows.len() >= limit;
        let messages = (rows.into_iter())
            .filter(|r| r.direction == "received" && !r.invalidated)
            .map(Message::from)
            // Of the agent items and edits, the core reads only session items (D-175).
            .filter(|m| {
                !matches!(m.kind, ITEM_KIND | EDIT_KIND)
                    || carrier::is_session_item(m.kind, &m.tags)
            })
            .collect();
        Ok(Page {
            messages,
            last,
            more,
        })
    }
}

/// One page of what a group stored, in storage order.
#[derive(Debug, Default)]
pub struct Page {
    /// The chat messages, reactions, answers and controls others sent, in storage order.
    pub messages: Vec<Message>,
    /// The place of the last row of the page, whether or not it is one of `messages`: the next
    /// page starts after it. `None` when nothing was stored after the place asked for.
    pub last: Option<i64>,
    /// Whether the page was full, so more may follow it.
    pub more: bool,
}

/// What MDK gave back for a send.
enum Taken {
    /// MDK keeps it under its token, as this event.
    Kept(EventKey),
    /// It went out without a token, as this event.
    Sent(EventKey),
}

/// What a send that cannot fit in 64 KB fails with, before it reaches MDK: a refusal, which drops
/// it with a notice (S7).
fn too_large() -> AppError {
    AppError::InvalidAppMessagePayload("over the size limit".into())
}

/// The start of `text`: all of it when it fits in `max` characters, or else its first `max`
/// characters and a mark that it was cut.
fn excerpt(text: String, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// Turns a quoted message's timeline state (`deleted`, `invalidated`, `plaintext`) and original
/// event tags into the quote text and any forwardable attachment descriptors. Deleted, invalidated,
/// or missing timeline targets drop both text and attachments (D-185, D-236).
fn quoted_content(
    shown: Option<(bool, bool, String)>,
    tags: &[Vec<String>],
    source_epoch: Option<u64>,
) -> (String, Vec<IncomingFile>) {
    match shown {
        Some((true, _, _)) => (QUOTE_DELETED.to_owned(), Vec::new()),
        Some((false, false, plaintext)) => (
            quote_of(plaintext, files_of(tags, source_epoch)),
            incoming_files_of(tags, source_epoch),
        ),
        _ => (QUOTE_GONE.to_owned(), Vec::new()),
    }
}

/// What a quote says of a message the chat shows: the start of its text, then a line for each of
/// its `files`, a name and a type, up to [`QUOTE_MAX_FILES`], and a line more when there are more.
fn quote_of(text: String, files: impl IntoIterator<Item = (String, String)>) -> String {
    let mut files = files.into_iter().map(|(name, kind)| {
        let (name, kind) = (
            excerpt(name, QUOTE_MAX_FILE_CHARS),
            excerpt(kind, QUOTE_MAX_FILE_CHARS),
        );
        format!("[file: {name} ({kind})]")
    });
    let mut lines = vec![excerpt(text, QUOTE_MAX_CHARS)];
    lines.extend(files.by_ref().take(QUOTE_MAX_FILES));
    if files.next().is_some() {
        lines.push("[and more files]".to_owned());
    }
    lines.retain(|line| !line.is_empty());
    lines.join("\n")
}

/// The files a message carries, each by its name and type, read from the message's own tags.
/// Nothing is fetched, so where a file is kept does not matter here.
fn files_of(tags: &[Vec<String>], source_epoch: Option<u64>) -> Vec<(String, String)> {
    (tags.iter())
        .filter(|tag| tag.first().is_some_and(|name| name == "imeta"))
        .filter_map(|tag| marmot_app::media_attachment_from_imeta_tag(tag, source_epoch, true).ok())
        .map(|file| (file.file_name, file.media_type))
        .collect()
}

/// The inbound attachment descriptors on a message, read from its `imeta` tags without fetching
/// anything. A tag that cannot be parsed is still kept with fallback metadata so an admitted
/// prompt reports a clear download error instead of silently dropping the attachment.
fn incoming_files_of(tags: &[Vec<String>], source_epoch: Option<u64>) -> Vec<IncomingFile> {
    (tags.iter())
        .filter(|tag| tag.first().is_some_and(|name| name == "imeta"))
        .map(|tag| {
            let (name, media_type) =
                match marmot_app::media_attachment_from_imeta_tag(tag, source_epoch, true) {
                    Ok(file) => (file.file_name, file.media_type.trim().to_ascii_lowercase()),
                    Err(_) => (
                        "attachment".to_string(),
                        "application/octet-stream".to_string(),
                    ),
                };
            IncomingFile {
                name,
                media_type,
                imeta: tag.clone(),
                source_epoch,
            }
        })
        .collect()
}

/// The group's id, as MDK takes it.
fn group_id(group: &GroupKey) -> Option<GroupId> {
    hex::decode(group.as_str()).ok().map(GroupId::new)
}

/// The text without the mention of the agent that addressed it, which the harness need not read.
fn without_mention(text: &str, agent: &PubKey) -> String {
    let Ok(npub) = marmot_app::npub_for_account_id(agent.as_str()) else {
        return text.to_string();
    };
    let mut text = text.replace(&format!("nostr:{npub}"), "");
    text = text.replace(&format!("@{npub}"), "");
    text.trim().to_string()
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What the run loop needs from the Marmot side, so the core can run on MDK, as [`Marmot`] does,
/// or on a stand-in that a simulator controls (`docs/design/verification.md`). Each method does
/// what [`Marmot`]'s method of the same name does; MDK's errors are reduced to what the core
/// tells apart.
pub trait Side: Clone + Send + Sync + 'static {
    /// Where live events come from.
    type Events: Send;

    /// The agent's public key.
    fn agent(&self) -> &PubKey;

    /// The next live event. Dropping the wait loses nothing.
    fn next(&self, events: &mut Self::Events) -> impl Future<Output = Live> + Send;

    /// Publishes the agent's name in its profile, keeping the rest of it, unless the name is
    /// already right. [`NotNow`] when the profile could not be read, so nothing was published
    /// over it, or the name could not be published: the core tries again later.
    fn publish_name(
        &self,
        name: &str,
        relays: &[String],
    ) -> impl Future<Output = Result<(), NotNow>> + Send;

    /// What a message is for the conversation, if anything; [`NotNow`] when that could not be
    /// told for a passing failure.
    fn incoming(
        &self,
        message: Message,
    ) -> impl Future<Output = Result<Option<Incoming>, NotNow>> + Send;

    /// Those of `held` that the chat still shows, each as it shows it now, in the same order
    /// (D-237). [`NotNow`] when that could not be read. A stand-in without reactions has none.
    fn reactions(
        &self,
        _group: &GroupKey,
        _held: &[HeldReaction],
    ) -> Result<Vec<HeardReaction>, NotNow> {
        Ok(Vec::new())
    }

    /// The invitations waiting for a decision, each with who sent it; [`NotNow`] when they could not
    /// be listed, which is not an agent with none.
    fn invitations(&self) -> Result<Vec<(GroupKey, Option<PubKey>)>, NotNow>;

    /// Whether the agent has sent anything to `group`, also while its invitation there still waits,
    /// as the old connector of an agent that was moved over does. [`NotNow`] when MDK could not say.
    fn has_sent(&self, group: &GroupKey) -> Result<bool, NotNow>;

    /// Accepts or declines an invitation; whether that was done. The core can stop waiting for a
    /// decline, and asks again later if the invitation is still there.
    fn decide(&self, group: &GroupKey, accept: bool) -> impl Future<Output = bool> + Send;

    /// The groups the agent has accepted; [`NotNow`] when they could not be listed.
    fn groups(&self) -> Result<Vec<GroupKey>, NotNow>;

    /// The current group id for `group`: `group` itself, or its `ReInit` successor when MDK has
    /// replaced it. `None` when MDK does not know `group`; [`NotNow`] when MDK could not be read.
    fn lineage_head(&self, group: &GroupKey) -> Result<Option<GroupKey>, NotNow> {
        Ok(Some(group.clone()))
    }

    /// The two accounts in `group` now, when MDK marks it a two-person chat: no name and two
    /// accounts. `None` for any other group; [`NotNow`] when MDK could not say.
    fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow>;

    /// The accounts in `group` now, the agent among them. `None` for a group that is gone, or
    /// from a stand-in that keeps no members: then the core shows no rights there and sends no
    /// session item of its own (D-175, D-176). [`NotNow`] when MDK could not say.
    fn members(
        &self,
        _group: &GroupKey,
    ) -> impl Future<Output = Result<Option<Vec<PubKey>>, NotNow>> + Send {
        std::future::ready(Ok(None))
    }

    /// A page of what was stored for a group after `after`, in storage order: at most `limit`
    /// rows, of which the page holds what others sent.
    fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow>;

    /// Sends something to a group under `token`, and gives back the id of the event it became.
    /// A send tried again under the same token gives back the same event and sends nothing.
    fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> impl Future<Output = Result<EventKey, SendFailed>> + Send;

    /// Sends a file to a group, tagged with its turn.
    fn send_file(
        &self,
        group: &GroupKey,
        file: &Outgoing,
        turn: Option<&TurnId>,
    ) -> impl Future<Output = Result<EventKey, FileFailed>> + Send;

    /// Reads a file the agent asks to send from the folders it may come from, before it is sent:
    /// what [`Folders::read`] does, on a thread that may block. A stand-in may take its time, as a
    /// slow disk does.
    fn read_file(&self, folders: &Folders, path: &Path) -> Result<Outgoing, Refusal> {
        folders.read(path)
    }

    /// Downloads and decrypts an inbound attachment for an admitted prompt, returning its
    /// plaintext bytes.
    fn download_media(
        &self,
        _group: &GroupKey,
        _file: &IncomingFile,
        _allow_loopback: bool,
    ) -> impl Future<Output = Result<Vec<u8>, MediaDownloadFailed>> + Send {
        std::future::ready(Err(MediaDownloadFailed::Failed))
    }

    /// What became of a send handed to MDK under `token`, as MDK says when asked: the send is
    /// not handed to it again. [`NotNow`] when MDK could not say.
    fn outcome(&self, group: &GroupKey, token: &Token) -> Result<Outcome, NotNow>;
}

/// What became of a send handed to MDK under its token, as MDK says when asked
/// ([`Side::outcome`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It went out, or goes out, as MDK was handed it: MDK's engine took it, and this is the
    /// event it is.
    Went(EventKey),
    /// MDK keeps it queued, to post as it was handed, as this event.
    Queued(EventKey),
    /// MDK took it and dropped it before it went out: nothing of it went, and MDK refuses its
    /// token from now on.
    Dropped,
    /// MDK never took it.
    NotTaken,
    /// MDK no longer knows its token: it was first tried so long ago that its group's messages
    /// have disappeared since, and it may have gone out (D-109).
    Forgotten,
}

/// Live events, and when they were subscribed to: what a group the core has no read mark for
/// received by then is its history (L3).
pub struct Subscribed<E> {
    /// The events, from the moment they were subscribed to.
    pub events: E,
    /// That moment, by this machine's clock in whole seconds, as a message's `received_at` is.
    pub since: u64,
}

/// Subscribes to MDK's live events, noting when. A core subscribes before MDK starts, so it
/// misses nothing MDK announces while it starts, and before its harness starts, so what arrives
/// while a slow harness starts is not taken as history.
pub fn subscribe(
    runtime: &MarmotAppRuntime,
) -> Subscribed<tokio::sync::broadcast::Receiver<MarmotAppEvent>> {
    let events = runtime.subscribe();
    Subscribed {
        events,
        since: now(),
    }
}

/// A live event, as the core takes it.
pub enum Live {
    /// A message arrived in one of the agent's groups: its group is read from its mark. MDK may
    /// announce a message again, or not in the order it stored them (its `MessageReceived`).
    Message(Message),
    /// The agent joined a group, or one of its groups changed: invitations are looked at again.
    Groups,
    /// Something the core does not act on.
    Other,
    /// The core fell behind and missed events: it reads what was stored.
    Lagged,
    /// No more events will come.
    Closed,
}

/// What a failed send means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendFailed {
    /// MDK did not take it, and may later: it is tried again.
    Busy,
    /// MDK refused it, and will again.
    Refused {
        /// It was an edit of a message that is gone.
        gone: bool,
    },
    /// MDK may have taken it, and the answer was lost or is not known yet: it is tried again
    /// under the same token, which MDK answers with the same event, sending nothing twice.
    Unknown,
    /// MDK took it, and dropped it before it went out: nothing of it went. MDK refuses its token
    /// from now on, so it is tried again under a new one.
    Rejected,
    /// MDK keeps it under its token, queued, and its engine has not taken it yet: it is tried
    /// again soon under the same token, which MDK answers from what it keeps. MDK named the event
    /// it will be when it took it, which the core keeps: should someone join the chat meanwhile,
    /// the send is not handed to MDK again, and is asked after ([`Side::outcome`]).
    Pending(EventKey),
    /// It was an edit, and MDK no longer has the event it edits: the group's messages disappeared
    /// since it went, or it reached no one and was deleted. MDK did not take this edit. A later
    /// version of an item then goes out as a new first event, and the agent's words as a new
    /// message.
    FirstGone,
    /// It was a subagent's words, a thread message under its `task` item, and MDK no longer has
    /// that item to place it by: the group's messages disappeared since it went. MDK did not take
    /// it. The words then go in the main chat, as the agent's words.
    ThreadGone,
    /// It was first tried so long ago that its group's messages have disappeared since, and
    /// MDK no longer knows its token: it may have gone out, and tried again it could go out
    /// twice. It is given up, and the chat told it may not have been delivered.
    Forgotten,
}

/// What a failed file send means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFailed {
    /// MDK's account was busy and did not take it: it may be offered again.
    Busy,
    /// Anything else, which may have come after MDK took it.
    Failed,
}

/// What a failed inbound media download means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaDownloadFailed {
    /// The `imeta` tag was malformed or used a disallowed URL.
    Invalid,
    /// The `imeta` tag declared a file size above the core's inbound cap.
    TooLarge,
    /// Downloading or decrypting the attachment failed.
    Failed,
}

/// Whether MDK refused a send because its group is being disbanded, or because MDK has no such
/// group: for good, unlike other failures to read its storage, which pass.
fn group_ended(error: &AppError) -> bool {
    matches!(
        error,
        AppError::GroupDisbanding(_)
            | AppError::Storage(cgka_traits::storage::StorageError::NotFound)
    )
}

/// Whether MDK refused an edit because it no longer has the first event it names, for which it has
/// two texts. The first is for an event that disappeared with the group's messages, and with it
/// the token it went under. The second is for one that reached no one, as when every relay refused
/// it for good, and was then deleted: MDK keeps its token, and nothing to edit. An event that
/// reached the group and was deleted there is neither: MDK refuses it as an edit target
/// ([`AppError::InvalidEditTarget`]).
fn first_gone(error: &AppError) -> bool {
    matches!(
        error,
        AppError::InvalidAppMessagePayload(why)
            if why == "original local send was not found"
                || why == "original local message is unavailable"
    )
}

/// Whether `what` is words to go in a subagent's thread, as a new thread message.
fn in_thread(what: &Sending) -> bool {
    matches!(what, Sending::Words { edit: None, thread: Some(t), .. } if t.parent.is_some())
}

/// Whether MDK refused a thread message because it does not have the message it answers to place it
/// by (`thread_placement`). MDK has a text for a lost thread root too, which the core never meets:
/// its thread messages answer its own `task` items, and one in a thread names the root with its
/// kind and author ([`carrier::thread_tags`]), by which MDK places the message.
fn thread_gone(error: &AppError) -> bool {
    matches!(
        error,
        AppError::InvalidAppMessagePayload(why) if why == "thread parent is unavailable"
    )
}

/// What MDK's error says of a send: whether MDK took it.
fn send_failed(error: &AppError) -> SendFailed {
    match error {
        AppError::AccountWorkerBusy
        | AppError::RuntimeBusy
        | AppError::AccountSessionBusy
        | AppError::GroupCatchingUp(_)
        | AppError::GroupCommitPending(_) => SendFailed::Busy,
        AppError::InvalidEditTarget => SendFailed::Refused { gone: true },
        // MDK dates the edits of one chat message a second apart, and takes none that this puts
        // more than half a minute ahead: the edit is taken once the clock has caught up.
        AppError::InvalidAppMessagePayload(why) if why.starts_with("pending edit rate limit") => {
            SendFailed::Busy
        }
        // MDK makes an event's id from its kind, tags, content and second, and keeps the id of
        // every send it took, even one it dropped: the same bytes under another token in that
        // second are the same event. MDK took nothing, and in the next second they are another.
        AppError::InvalidAppMessagePayload(why)
            if why.starts_with("message identity collision") =>
        {
            SendFailed::Busy
        }
        AppError::InvalidAppMessagePayload(_)
        | AppError::EventTooLarge { .. }
        | AppError::UnknownGroup(_)
        | AppError::GroupRemoved(_)
        | AppError::UserBlocked => SendFailed::Refused { gone: false },
        _ => SendFailed::Unknown,
    }
}

impl Side for Marmot {
    type Events = tokio::sync::broadcast::Receiver<MarmotAppEvent>;

    fn agent(&self) -> &PubKey {
        &self.agent
    }

    async fn next(&self, events: &mut Self::Events) -> Live {
        use tokio::sync::broadcast::error::RecvError;
        match events.recv().await {
            Ok(MarmotAppEvent::MessageReceived(received))
                if received.account_id_hex == self.agent.as_str() =>
            {
                Live::Message(Message::from(received.message))
            }
            // MDK announces each message again among its group's events. It changes nothing about
            // the group, and has reached the core as the message above.
            Ok(MarmotAppEvent::GroupEvent(marmot_app::RuntimeGroupEvent {
                event: GroupEvent::MessageReceived { .. },
                ..
            })) => Live::Other,
            Ok(
                MarmotAppEvent::GroupJoined { account_id_hex, .. }
                | MarmotAppEvent::GroupEvent(marmot_app::RuntimeGroupEvent {
                    account_id_hex, ..
                }),
            ) if account_id_hex == self.agent.as_str() => Live::Groups,
            Ok(_) => Live::Other,
            Err(RecvError::Lagged(_)) => Live::Lagged,
            Err(RecvError::Closed) => Live::Closed,
        }
    }

    async fn publish_name(&self, name: &str, relays: &[String]) -> Result<(), NotNow> {
        let relays = (relays.iter())
            .map(|r| cgka_traits::TransportEndpoint(r.clone()))
            .collect();
        let read = (self.faults).next(|f| matches!(f, Fault::ProfileFails | Fault::ProfileMissing));
        let current = match read {
            Some(Fault::ProfileFails) => Err(()),
            Some(_) => Ok(None),
            None => self
                .runtime
                .fetch_current_user_profile_for_account_id(self.agent.as_str(), relays)
                .await
                .map_err(drop),
        };
        // MDK's publisher replaces the profile's about, picture, NIP-05 and lightning address
        // with those of the profile it is given, so the name is published only over a profile
        // read here. A read that fails, or finds none on the relays that answered, is no
        // profile: MDK's read says `None` so that a caller does not publish a partial one over
        // what it could not confirm. The agent's first profile is published when its identity
        // is made, so one that has none to read waits until the relays give it.
        let Ok(Some(current)) = current else {
            return Err(NotNow);
        };
        if current.name.as_deref() == Some(name) && current.display_name.as_deref() == Some(name) {
            return Ok(());
        }
        let profile = marmot_app::UserProfileMetadata {
            name: Some(name.to_string()),
            display_name: Some(name.to_string()),
            ..current
        };
        let published = match (self.faults).next(|f| matches!(f, Fault::NameFails)) {
            Some(_) => Err(()),
            None => (self.runtime)
                .publish_user_profile_using_account_relays(&self.label, profile)
                .await
                .map(drop)
                .map_err(drop),
        };
        if published.is_err() {
            eprintln!("marmot-agent: the agent's name could not be published; trying again later");
            return Err(NotNow);
        }
        Ok(())
    }

    fn incoming(
        &self,
        message: Message,
    ) -> impl Future<Output = Result<Option<Incoming>, NotNow>> + Send {
        Marmot::incoming(self, message)
    }

    fn reactions(
        &self,
        group: &GroupKey,
        held: &[HeldReaction],
    ) -> Result<Vec<HeardReaction>, NotNow> {
        Marmot::reactions(self, group, held)
    }

    fn invitations(&self) -> Result<Vec<(GroupKey, Option<PubKey>)>, NotNow> {
        Marmot::invitations(self)
    }

    fn has_sent(&self, group: &GroupKey) -> Result<bool, NotNow> {
        Marmot::has_sent(self, group)
    }

    async fn decide(&self, group: &GroupKey, accept: bool) -> bool {
        Marmot::decide(self, group, accept).await.is_ok()
    }

    fn groups(&self) -> Result<Vec<GroupKey>, NotNow> {
        Marmot::groups(self)
    }

    fn lineage_head(&self, group: &GroupKey) -> Result<Option<GroupKey>, NotNow> {
        Marmot::lineage_head(self, group)
    }

    fn outcome(&self, group: &GroupKey, token: &Token) -> Result<Outcome, NotNow> {
        let Some(id) = group_id(group) else {
            return Ok(Outcome::NotTaken);
        };
        match self.status(&id, &token.mdk) {
            // What MDK posts is the event it named when it took the send (`retained_event`).
            // MDK names the event in every token send it completes; one naming none is not an
            // answer, and is asked again.
            Ok(Some(LocalSendStatus::Completed(summary))) => (summary.message_ids.into_iter())
                .next()
                .map(|event| Outcome::Went(EventKey(event)))
                .ok_or(NotNow),
            // MDK names the event while it holds the send, its engine's or queued (mdk#3712).
            Ok(Some(LocalSendStatus::EngineOwned { message_id_hex })) => {
                Ok(Outcome::Went(EventKey(message_id_hex)))
            }
            Ok(Some(LocalSendStatus::Queued { message_id_hex })) => {
                Ok(Outcome::Queued(EventKey(message_id_hex)))
            }
            Ok(Some(LocalSendStatus::Rejected | LocalSendStatus::RefusedNewMembers)) => {
                Ok(Outcome::Dropped)
            }
            // MDK lets go of a token with the message it made, once its group's messages
            // disappear; before then, it never had it.
            Ok(None) => match token.tried_at {
                Some(tried) => match self.may_have_let_go(group, tried) {
                    Ok(true) => Ok(Outcome::Forgotten),
                    Ok(false) => Ok(Outcome::NotTaken),
                    Err(_) => Err(NotNow),
                },
                None => Ok(Outcome::NotTaken),
            },
            Err(_) => Err(NotNow),
        }
    }

    fn two_people(&self, group: &GroupKey) -> Result<Option<Vec<PubKey>>, NotNow> {
        Marmot::two_people(self, group)
    }

    fn members(
        &self,
        group: &GroupKey,
    ) -> impl Future<Output = Result<Option<Vec<PubKey>>, NotNow>> + Send {
        Marmot::members(self, group)
    }

    fn stored(&self, group: &GroupKey, after: i64, limit: usize) -> Result<Page, NotNow> {
        Marmot::stored(self, group, after, limit)
    }

    async fn send(
        &self,
        group: &GroupKey,
        what: &Sending,
        token: &Token,
    ) -> Result<EventKey, SendFailed> {
        Marmot::send(self, group, what, token).await
    }

    async fn send_file(
        &self,
        group: &GroupKey,
        file: &Outgoing,
        turn: Option<&TurnId>,
    ) -> Result<EventKey, FileFailed> {
        Marmot::send_file(self, group, file, turn)
            .await
            .map_err(|error| match error {
                AppError::AccountWorkerBusy => FileFailed::Busy,
                _ => FileFailed::Failed,
            })
    }

    async fn download_media(
        &self,
        group: &GroupKey,
        file: &IncomingFile,
        allow_loopback: bool,
    ) -> Result<Vec<u8>, MediaDownloadFailed> {
        // Reject files whose `imeta` tag already declares a size over our cap before fetching.
        let declared_size = file.imeta.iter().skip(1).find_map(|field| {
            field
                .strip_prefix("size ")
                .and_then(|v| v.trim().parse::<u64>().ok())
        });
        if declared_size
            .is_some_and(|n| n > (crate::files::MAX_INBOUND_FILE as u64).saturating_add(64 * 1024))
        {
            return Err(MediaDownloadFailed::TooLarge);
        }
        let Some(id) = group_id(group) else {
            return Err(MediaDownloadFailed::Invalid);
        };
        let reference = marmot_app::media_attachment_from_imeta_tag(
            &file.imeta,
            file.source_epoch,
            allow_loopback,
        )
        .map_err(|_| MediaDownloadFailed::Invalid)?;
        let downloaded = self
            .runtime
            .download_media(&self.label, &id, None, reference)
            .await
            .map_err(|_| MediaDownloadFailed::Failed)?;
        Ok(downloaded.plaintext)
    }
}

/// What MDK is asked to upload and send for `file`: the core's private copy, read from its path,
/// which must be exactly the size the core copied. MDK takes a path only as words.
fn upload_request(
    file: &Outgoing,
    turn: Option<&TurnId>,
) -> Result<MediaFileUploadRequest, AppError> {
    let source_path = (file.path().to_str())
        .ok_or_else(|| AppError::InvalidEncryptedMedia("media source unavailable".into()))?
        .to_owned();
    Ok(MediaFileUploadRequest {
        attachments: vec![MediaFileUploadAttachmentRequest {
            source_path,
            expected_size: Some(file.size),
            file_name: file.name.clone(),
            media_type: file.media_type.clone(),
            dim: None,
            thumbhash: None,
        }],
        caption: None,
        send: true,
        blossom_server: None,
        message_tags: carrier::words_tags(turn, false, &[]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cgka_traits::engine::GroupStateChange;
    use cgka_traits::{EpochId, MemberId, MessageId};

    // Contract (D-028, D-247): a message is at least as old as it has been here, whatever its sender's
    // clock says. Regression: one that arrived a while ago is taken for a new one, for as long as that
    // clock is ahead.
    #[test]
    fn a_message_is_at_least_as_old_as_it_has_been_here() {
        let age = |recorded_at, received_at| {
            let message = Message {
                group: GroupKey::from("g"),
                event: EventKey::from("e"),
                sender: PubKey::from("0e"),
                sender_name: None,
                kind: REQUEST_KIND,
                content: String::new(),
                tags: Vec::new(),
                recorded_at,
                received_at,
                order: None,
                source_epoch: None,
            };
            message.age(1_000)
        };
        assert_eq!(age(970, 995), 30, "sent before it arrived");
        assert_eq!(age(1_030, 995), 5, "a clock that is ahead");
    }

    // Contract (#469): MDK announces each message it receives twice, as itself and among its
    // group's events, and the second is no change of the group, which has the core look at every
    // chat again. Every other event of a group is one, and so is a group joined (D-175, D-176).
    // Regression: each message taken for a change of its group, or a change of one missed.
    #[tokio::test]
    async fn a_message_among_a_groups_events_is_no_change_of_the_group() {
        let home = tempfile::tempdir().unwrap();
        let app = MarmotApp::with_relay(home.path(), "wss://relay.invalid");
        let side = Marmot {
            runtime: MarmotAppRuntime::new(app.clone()),
            app,
            label: "agent".into(),
            agent: PubKey::from("a9"),
            faults: Faults::default(),
        };
        let group_id = GroupId::new([0x6c]);
        let member = MemberId::new([0x5e]);
        let of_group = |event| {
            MarmotAppEvent::GroupEvent(marmot_app::RuntimeGroupEvent {
                account_id_hex: "a9".into(),
                account_label: "agent".into(),
                event,
            })
        };
        let changed = |change| {
            of_group(GroupEvent::GroupStateChanged {
                group_id: group_id.clone(),
                epoch: EpochId(2),
                actor: None,
                change,
                origin_commit_id: None,
            })
        };
        let message = of_group(GroupEvent::MessageReceived {
            group_id: group_id.clone(),
            message_id: MessageId::new([1]),
            sender: member.clone(),
            sender_leaf_index: None,
            epoch: EpochId(1),
            payload: Vec::new(),
            retention: None,
            authority: None,
            encrypted_media_secret: None,
        });
        let changes = [
            changed(GroupStateChange::MemberAdded {
                member: member.clone(),
            }),
            changed(GroupStateChange::MemberRemoved {
                member: member.clone(),
            }),
            changed(GroupStateChange::AdminAdded { member }),
            of_group(GroupEvent::EpochChanged {
                group_id: group_id.clone(),
                from: EpochId(1),
                to: EpochId(2),
            }),
            MarmotAppEvent::GroupJoined {
                account_id_hex: "a9".into(),
                account_label: "agent".into(),
                group_id,
            },
        ];
        let (announce, mut events) = tokio::sync::broadcast::channel(1);
        announce.send(message).unwrap();
        assert!(matches!(side.next(&mut events).await, Live::Other));
        for change in changes {
            let what = format!("{change:?}");
            announce.send(change).unwrap();
            assert!(
                matches!(side.next(&mut events).await, Live::Groups),
                "{what}"
            );
        }
    }

    // D-071. An error of MDK's is named by its kind, never by its message, which can hold a path
    // or an id.
    #[test]
    fn an_error_is_named_by_its_kind_alone() {
        let denied = || std::io::Error::new(std::io::ErrorKind::PermissionDenied, "/secret");
        assert_eq!(kind(&AppError::Io(denied())), "permission denied");
        let home = AccountHomeError::Io(denied());
        assert_eq!(kind(&AppError::AccountHome(home)), "permission denied");
        assert_eq!(
            kind(&AppError::UnknownGroup("secret".into())),
            "unknown_group"
        );
    }

    // #429. A file past the old 128 MiB limit goes to MDK as the core's private copy, by its path
    // and exact size, for MDK to read a piece at a time; its bytes are never in the request.
    #[test]
    fn a_file_over_128_mib_is_handed_to_mdk_as_its_private_copy() {
        let size = 128 * 1024 * 1024 + 1;
        let dir = tempfile::tempdir().unwrap();
        let copies = tempfile::tempdir().unwrap();
        let big = std::fs::File::create(dir.path().join("app.apk")).unwrap();
        big.set_len(size).unwrap();
        let file = Folders::new(&[dir.path().to_path_buf()], None)
            .copied_to(copies.path().to_path_buf())
            .read(&dir.path().join("app.apk"))
            .unwrap();
        let turn = TurnId::from("t1");
        let request = upload_request(&file, Some(&turn)).unwrap();
        let [attachment] = request.attachments.as_slice() else {
            panic!("one attachment");
        };
        assert_eq!(Path::new(&attachment.source_path), file.path());
        assert!(
            file.path().starts_with(copies.path()),
            "not the agent's own file"
        );
        assert_eq!(attachment.expected_size, Some(size));
        assert_eq!(attachment.file_name, "app.apk");
        assert_eq!(attachment.media_type, "application/octet-stream");
        assert!(request.send);
        assert_eq!(
            request.message_tags,
            carrier::words_tags(Some(&turn), false, &[])
        );
        const { assert!(crate::files::MAX_FILE + 16 <= marmot_app::MAX_FILE_MEDIA_CIPHERTEXT_BYTES) };
    }

    // #267. A long message is quoted by its first 2,000 characters, cut between characters and
    // marked as cut; one that fits is quoted whole, with no mark.
    #[test]
    fn a_long_quote_is_cut_between_characters_and_says_so() {
        let fits = "é".repeat(QUOTE_MAX_CHARS);
        assert_eq!(quote_of(fits.clone(), []), fits);
        let cut = quote_of(format!("{fits}and more"), []);
        assert_eq!(cut, format!("{fits}…"));
    }

    // #267. A quote's files follow its text, one to a line; sixteen are named and a line says
    // when there were more; and a name too long to be a name is cut like the text, so a file
    // cannot make a quote large again.
    #[test]
    fn a_quote_names_sixteen_files_and_cuts_a_long_name() {
        let file = |n: usize| (format!("{n}.txt"), "text/plain".to_owned());
        let two = quote_of("see these".into(), (1..=2).map(file));
        assert_eq!(
            two,
            "see these\n[file: 1.txt (text/plain)]\n[file: 2.txt (text/plain)]"
        );
        let sixteen = quote_of(String::new(), (1..=16).map(file));
        assert_eq!(sixteen.lines().count(), 16);
        assert!(sixteen.ends_with("[file: 16.txt (text/plain)]"));
        let more = quote_of(String::new(), (1..=17).map(file));
        assert_eq!(more.lines().count(), 17);
        assert!(more.ends_with("[file: 16.txt (text/plain)]\n[and more files]"));
        let long = "n".repeat(QUOTE_MAX_FILE_CHARS);
        let named = quote_of(
            String::new(),
            [(format!("{long}.txt"), "text/plain".into())],
        );
        assert_eq!(named, format!("[file: {long}… (text/plain)]"));
    }

    /// MDK's words, at the revision the core links (`marmot-app`'s `local_submissions.rs`), for a
    /// send under a new token whose event is one MDK already keeps: the same kind, tags, content
    /// and second.
    const COLLISION: &str = "message identity collision: an identical event already exists; \
                             submission was not accepted";

    // The same words in the same second meet the event MDK made of them: MDK took nothing, and in
    // the next second they are another event, so it is tried again, and not refused (S1).
    #[test]
    fn a_send_that_meets_an_event_mdk_keeps_is_busy_and_not_refused() {
        let collision = AppError::InvalidAppMessagePayload(COLLISION.into());
        assert_eq!(send_failed(&collision), SendFailed::Busy);
        let unreadable =
            AppError::InvalidAppMessagePayload("missing local submission payload".into());
        assert_eq!(
            send_failed(&unreadable),
            SendFailed::Refused { gone: false },
            "any other payload MDK will not take is refused"
        );
    }

    // Contract (D-185, D-236): quoted attachments are forwarded only when the quoted message is
    // active (neither deleted nor invalidated nor absent from the timeline).
    #[test]
    fn quoted_content_forwards_attachments_only_when_active() {
        let tags = vec![vec![
            "imeta".into(),
            "locator blossom https://example.org/blob".into(),
            format!("ciphertext_sha256 {}", "11".repeat(32)),
            format!("plaintext_sha256 {}", "22".repeat(32)),
            format!("nonce {}", "33".repeat(12)),
            "m application/pdf".into(),
            "filename spec.pdf".into(),
            format!("v {}", marmot_app::ENCRYPTED_MEDIA_VERSION),
        ]];

        let (text, files) =
            quoted_content(Some((false, false, "see attached".into())), &tags, Some(7));
        assert_eq!(text, "see attached\n[file: spec.pdf (application/pdf)]");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "spec.pdf");
        assert_eq!(files[0].media_type, "application/pdf");
        assert_eq!(files[0].source_epoch, Some(7));

        let (text, files) =
            quoted_content(Some((true, false, "see attached".into())), &tags, Some(7));
        assert_eq!(text, QUOTE_DELETED);
        assert!(files.is_empty());

        let (text, files) =
            quoted_content(Some((false, true, "see attached".into())), &tags, Some(7));
        assert_eq!(text, QUOTE_GONE);
        assert!(files.is_empty());

        let (text, files) = quoted_content(None, &tags, Some(7));
        assert_eq!(text, QUOTE_GONE);
        assert!(files.is_empty());
    }
}
