//! Where what the core keeps is on disk (D-246): a SQLite database in the agent's home, with a row
//! for each thing kept ([`crate::rows`]). A save is one transaction with the rows that changed, so
//! what it writes does not grow with what is kept. Once it has returned they are on the disk, and
//! a crash leaves the state from before it or from after it. All of it is encrypted, with a key made
//! from the agent's secret key ([`StateKey`], D-249).
//!
//! A core from before 0.3 kept all of it in one JSON file, which each save wrote again. The first
//! start takes that file over, in one transaction, and only then puts a few words in its place
//! that say where the state is. So as long as the file is there, it is the newer of the two, and
//! once the words are, the database is. An older core cannot read the words, and stops there
//! rather than start afresh.

use crate::conversation::Saved;
use hkdf::Hkdf;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior, params};
use sha2::Sha256;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};
use storage_sqlite::SqlCipherKey;
use zeroize::Zeroizing;

/// The form of the database, which it says of itself. Raise it for a new kind of row, a new single
/// value, or whatever else a core from before could not go on from, and move a database in the form
/// before forward as it is opened. `marmot-agent version` prints it, so the installer puts no core
/// on a home whose form is newer than it knows (D-226). Form 1 was not encrypted. No release had it,
/// so there is none to move forward.
pub(crate) const SCHEMA: i64 = 2;

const FILE: &str = "marmot-agent-state.sqlite3";

/// The state file of a core from before 0.3.
const OLD_FILE: &str = "marmot-agent-state.json";

/// What is in its place now. It is known by these first words, so they stay as they are.
const MOVED: &str = "marmot-agent keeps its state in ";
const MOVED_TO: &str = "marmot-agent-state.sqlite3, beside this file, since version 0.3.

An older marmot-agent looks for its state here. It cannot read this, and stops, saying that the
state file is damaged. Do not move this file away then: the older one would start afresh, with
nothing of what it knew of its chats. Install version 0.3 or newer again.
";

/// Or it is encrypted with another key. SQLCipher cannot tell the two apart.
const DAMAGED: &str = "the state file marmot-agent-state.sqlite3 is damaged or another agent's; \
    move it and marmot-agent-state.json away to start afresh";
const MISSING: &str = "the state file marmot-agent-state.sqlite3 is missing; \
    put it back, or move marmot-agent-state.json away to start afresh";
const NEWER: &str = "the state file marmot-agent-state.sqlite3 is a newer marmot-agent's; \
    install that version again";

const TABLE: &str = "CREATE TABLE IF NOT EXISTS state (
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (kind, key)
)";
/// A row that is there already, as it is, is not written again.
const PUT: &str = "INSERT INTO state (kind, key, value) VALUES (?1, ?2, ?3)
    ON CONFLICT DO UPDATE SET value = excluded.value WHERE value <> excluded.value";
const DROP: &str = "DELETE FROM state WHERE kind = ?1 AND key = ?2";

/// Which save fails: one of a state it matches.
type FailWhen = dyn Fn(&Saved) -> bool + Send + Sync;

/// How many times a [`Store`] that counts them wrote, and how many bytes in all, those of the rows
/// it changed, counted once each write is on disk: what a save costs is measured by them (#155).
/// Only the store adds to them.
#[derive(Clone, Debug, Default)]
pub struct Writes(Arc<(AtomicU64, AtomicU64)>);

impl Writes {
    /// The writes so far.
    pub fn count(&self) -> u64 {
        self.0.0.load(SeqCst)
    }

    /// The bytes they wrote.
    pub fn bytes(&self) -> u64 {
        self.0.1.load(SeqCst)
    }

    fn add(&self, bytes: usize) {
        self.0.0.fetch_add(1, SeqCst);
        self.0.1.fetch_add(bytes as u64, SeqCst);
    }
}

/// The key that an agent's state is encrypted with (D-249), wiped from memory with its last copy.
#[derive(Clone)]
pub struct StateKey(Arc<SqlCipherKey>);

impl StateKey {
    /// The key of the agent whose secret key is `secret`. It is made from that one, as MDK makes the
    /// keys of its databases, so there is no other secret to keep, or to lose.
    pub fn of(secret: &[u8; 32]) -> Self {
        // What sets it apart from any other key made from the same secret. With other words here, no
        // agent could open its state any longer.
        const LABEL: &[u8] = b"marmot-agent/state-sqlcipher-key/v1";
        let mut key = Zeroizing::new([0; 32]);
        (Hkdf::<Sha256>::new(None, secret).expand(LABEL, key.as_mut()))
            .expect("HKDF makes 32 bytes");
        Self(Arc::new(SqlCipherKey::raw(*key)))
    }
}

/// Where the kept state lives.
pub struct Store {
    dir: PathBuf,
    key: StateKey,
    /// The database, once it was used.
    database: Mutex<Option<Connection>>,
    /// What it wrote, if it counts it.
    writes: Option<Writes>,
    /// A fault for the tests of a failed save and for the simulator
    /// (`docs/design/verification.md`): none in use.
    fault: Option<(Arc<FailWhen>, Arc<AtomicBool>)>,
}

impl Store {
    /// The state in `dir`, the agent's home, encrypted with `key`.
    pub fn new(dir: &Path, key: &StateKey) -> Self {
        Self {
            dir: dir.into(),
            key: key.clone(),
            database: Mutex::new(None),
            writes: None,
            fault: None,
        }
    }

    /// This store, counting how many times it writes and how many bytes, which the count given back
    /// shows.
    pub fn counting_writes(mut self) -> (Self, Writes) {
        let writes = Writes::default();
        self.writes = Some(writes.clone());
        (self, writes)
    }

    /// This store, where the first save of a state `when` matches fails, as on a full disk, and so
    /// does every save after it. The flag given back says whether it has.
    pub fn failing_when(
        mut self,
        when: impl Fn(&Saved) -> bool + Send + Sync + 'static,
    ) -> (Self, Arc<AtomicBool>) {
        let failed = Arc::new(AtomicBool::new(false));
        self.fault = Some((Arc::new(when), failed.clone()));
        (self, failed)
    }

    /// What was kept: nothing on a first start. A file that is there and cannot be read is an
    /// error, not a first start, since starting afresh would leave the chat's open items open.
    pub fn load(&self) -> Result<Saved, String> {
        let rows = self.with("read", |database| all_rows(database))?;
        Saved::from_rows(rows).ok_or_else(|| DAMAGED.into())
    }

    /// Saves `since`, the second this start subscribed to MDK in, unless an earlier start's is
    /// still kept. The program does this before it waits for MDK or its harness: a start can end
    /// there, and what arrived meanwhile is no history for the next one (D-231).
    pub fn note_start(&self, since: u64) -> Result<(), String> {
        let mut saved = self.load()?;
        if saved.first_start().is_some() {
            return Ok(());
        }
        saved.set_first_start(Some(since));
        self.save(&mut saved)
    }

    /// Writes what changed of `saved` since it was loaded from here or last saved here, or since it
    /// was made if nothing is here yet. Nothing else of it is looked at. Tests and the simulator run
    /// with debug checks, which compare all of it with what is on disk, and stop on a change that
    /// was not noted.
    pub fn save(&self, saved: &mut Saved) -> Result<(), String> {
        // A fault meets every save, written or not, so a crash can be put at any of them.
        if let Some((when, failed)) = &self.fault
            && (failed.load(SeqCst) || when(saved))
        {
            failed.store(true, SeqCst);
            return Err("a save made to fail".into());
        }
        let rows = saved.changed().map_err(|_| NOT_JSON)?;
        if !rows.is_empty() {
            let bytes = self.with("written", |database| {
                let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let rows = rows
                    .iter()
                    .map(|(kind, (key, value))| (*kind, &**key, value.as_deref()));
                let bytes = write(&change, rows)?;
                change.commit()?;
                Ok(bytes)
            })?;
            if let Some(writes) = self.writes.as_ref().filter(|_| bytes > 0) {
                writes.add(bytes);
            }
        }
        saved.kept();
        #[cfg(debug_assertions)]
        self.check(saved);
        Ok(())
    }

    /// Stops if `saved` is not what is on disk.
    #[cfg(debug_assertions)]
    fn check(&self, saved: &Saved) {
        use std::collections::BTreeSet;
        let on_disk = self.with("read", |database| all_rows(database)).unwrap();
        let on_disk: BTreeSet<_> = on_disk.into_iter().collect();
        let now = saved.rows().unwrap().into_iter();
        let now: BTreeSet<_> = now
            .map(|(kind, key, value)| (kind.into(), key, value))
            .collect();
        // Their kinds only: nothing that is kept is printed (D-071).
        let differ: BTreeSet<_> = now
            .symmetric_difference(&on_disk)
            .map(|row| &row.0)
            .collect();
        assert!(
            differ.is_empty(),
            "the state changed without a note: {differ:?}"
        );
    }

    /// Does `what` with the database, which `done` says for the error, once it is open.
    fn with<T>(
        &self,
        done: &str,
        what: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let mut database = self.database.lock().unwrap_or_else(PoisonError::into_inner);
        if database.is_none() {
            *database = Some(open(&self.dir, &self.key)?);
        }
        let database = database.as_mut().expect("opened");
        what(database).map_err(|error| failed(done, error))
    }
}

const NOT_JSON: &str = "the state could not be written as JSON";

/// Why the state file could not be `done`. By its kind only: neither where it is nor anything that
/// it holds is printed (D-071).
fn failed(done: &str, error: rusqlite::Error) -> String {
    use ErrorCode::{DatabaseCorrupt, NotADatabase};
    match error {
        rusqlite::Error::SqliteFailure(error, _)
            if ![DatabaseCorrupt, NotADatabase].contains(&error.code) =>
        {
            format!("the state file could not be {done} ({error})")
        }
        // Or a row that this core could not have written.
        _ => DAMAGED.into(),
    }
}

/// Opens the database in `dir`, and takes over the state file of a core from before 0.3 if there is
/// one. Until the words are in its place nobody goes by the database, so after a crash on the way
/// the next start takes the file over again.
fn open(dir: &Path, key: &StateKey) -> Result<Connection, String> {
    crate::marmot::start_sqlite();
    let old = match std::fs::read(dir.join(OLD_FILE)) {
        Ok(file) => Some(file),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            let kind = error.kind();
            return Err(format!("the state file could not be read ({kind})"));
        }
    };
    if old
        .as_ref()
        .is_some_and(|file| file.starts_with(MOVED.as_bytes()))
    {
        return database(dir, key, true);
    }
    let old = old.map(|file| Saved::from_state_file(&file)).transpose()?;
    let mut database = database(dir, key, false)?;
    if let Some(old) = old {
        let rows = old.rows().map_err(|_| NOT_JSON)?;
        put_all(&mut database, &rows).map_err(|error| failed("written", error))?;
    }
    say_where(dir).map_err(|error| not_written(&error))?;
    Ok(database)
}

/// Puts `rows` in the database, in place of what is there: that is from a take-over that a crash
/// cut short, or older than the file taken over.
fn put_all(
    database: &mut Connection,
    rows: &[(&'static str, String, String)],
) -> rusqlite::Result<()> {
    let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    change.execute("DELETE FROM state", [])?;
    let rows = rows.iter();
    write(
        &change,
        rows.map(|(kind, key, value)| (*kind, &**key, Some(&**value))),
    )?;
    change.commit()
}

/// The database in `dir`, made if there is none. If it `was_there` already, one that is missing or
/// has nothing in it was lost. That is an error, and no first start.
fn database(dir: &Path, key: &StateKey, was_there: bool) -> Result<Connection, String> {
    let path = dir.join(FILE);
    if was_there && !path.exists() {
        return Err(MISSING.into());
    }
    // SQLite would make one that others can read, and a copy that was put back can be one. What
    // SQLite puts beside it gets its mode.
    fs_private::ensure_private_db_files(&path).map_err(|error| not_written(&error))?;
    let opening = || {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let database = Connection::open_with_flags(&path, flags)?;
        // First of all, as it changes how the file is read: both it and the log hold only encrypted
        // pages. The version is what MDK's databases have, whichever one SQLCipher would take.
        database.pragma_update(None, "key", key.0.as_secret_str())?;
        database.pragma_update(None, "cipher_compatibility", 4)?;
        // A commit is one write and one sync, of the log beside the file.
        database.pragma_update(None, "journal_mode", "WAL")?;
        database.pragma_update(None, "synchronous", "FULL")?;
        // On macOS any other sync leaves what was written in the drive's cache.
        database.pragma_update(None, "fullfsync", true)?;
        // What is kept no longer, as a message that went out, does not stay behind in the file.
        database.pragma_update(None, "secure_delete", true)?;
        let schema: i64 = database.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if schema == 0 && !was_there {
            let made = format!("BEGIN IMMEDIATE; {TABLE}; PRAGMA user_version = {SCHEMA}; COMMIT");
            database.execute_batch(&made)?;
        }
        Ok((database, schema))
    };
    let (database, schema) = opening().map_err(|error| failed("opened", error))?;
    match schema {
        0 if was_there => Err(DAMAGED.into()),
        newer if newer > SCHEMA => Err(NEWER.into()),
        _ => Ok(database),
    }
}

/// Puts the words that say where the state is in the place of the old state file, in one step.
fn say_where(dir: &Path) -> std::io::Result<()> {
    let temporary = dir.join(OLD_FILE).with_extension("json.new");
    // One may be left from a crash.
    match std::fs::remove_file(&temporary) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = fs_private::create_new_private(&temporary)?;
    file.write_all(format!("{MOVED}{MOVED_TO}").as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temporary, dir.join(OLD_FILE))?;
    File::open(dir)?.sync_all()
}

fn not_written(error: &std::io::Error) -> String {
    format!("the state file could not be written ({})", error.kind())
}

/// Puts the rows given in their place, each with its kind and key, and drops those with no value.
/// The bytes of those that this changed.
fn write<'a>(
    change: &Transaction<'_>,
    rows: impl Iterator<Item = (&'a str, &'a str, Option<&'a str>)>,
) -> rusqlite::Result<usize> {
    let (mut put, mut drop) = (change.prepare(PUT)?, change.prepare(DROP)?);
    let mut bytes = 0;
    for (kind, key, value) in rows {
        let changed = match value {
            Some(value) => put.execute(params![kind, key, value])?,
            None => drop.execute(params![kind, key])?,
        };
        if changed > 0 {
            bytes += kind.len() + key.len() + value.map_or(0, str::len);
        }
    }
    Ok(bytes)
}

/// Every row: its kind, its key and its value.
fn all_rows(database: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut read = database.prepare("SELECT kind, key, value FROM state")?;
    let rows = read.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state file of version 0.2.0 with a value for each thing kept.
    const OLD: &str = include_str!("../tests/state_file.json");

    fn key() -> StateKey {
        StateKey::of(&[7; 32])
    }

    /// The store in `dir`, with that key.
    fn store_in(dir: &Path) -> Store {
        Store::new(dir, &key())
    }

    /// The state in it. No store has it yet, so all of it is a change.
    fn old() -> Saved {
        Saved::from_state_file(OLD.as_bytes()).unwrap()
    }

    /// The state in `dir` as the next start finds it.
    fn next_start(dir: &Path) -> Saved {
        store_in(dir).load().unwrap()
    }

    // A save writes what changed, and nothing when that is on disk already, so a step that changed
    // nothing costs no write and no sync (#155, #461).
    #[test]
    fn a_save_writes_only_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (store, writes) = store_in(dir.path()).counting_writes();
        let mut saved = Saved::default();
        store.save(&mut saved).unwrap();
        assert_eq!(writes.count(), 0, "nothing is kept yet");
        saved.set_first_start(Some(7));
        store.save(&mut saved).unwrap();
        let row = "value\"first_start\"7".len() as u64;
        assert_eq!((writes.count(), writes.bytes()), (1, row));
        store.save(&mut saved).unwrap();
        saved.set_first_start(Some(8));
        saved.set_first_start(Some(7));
        store.save(&mut saved).unwrap();
        assert_eq!(writes.count(), 1, "the state on disk is not written again");
        assert!(next_start(dir.path()) == saved);
        saved.set_first_start(None);
        store.save(&mut saved).unwrap();
        assert_eq!(writes.count(), 2, "what is kept no longer is dropped");
        assert!(next_start(dir.path()) == Saved::default());
    }

    // The checks that tests and the simulator run with stop on a state that has more than was noted,
    // so no change can pass them unsaved (#494). Here what is noted as saved was saved elsewhere.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "the state changed without a note")]
    fn a_change_without_a_note_stops_the_tests() {
        let [here, elsewhere] = [(), ()].map(|()| tempfile::tempdir().unwrap());
        let mut saved = old();
        store_in(elsewhere.path()).save(&mut saved).unwrap();
        let _ = store_in(here.path()).save(&mut saved);
    }

    // On a full disk a save says so, and nothing of it stays, though part of it was written. Once
    // there is room, the next one writes all of it.
    #[test]
    fn a_save_with_no_room_is_as_if_it_had_not_been() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let mut saved = store.load().unwrap();
        assert!(saved == Saved::default());
        let room = |pages: i64| {
            let set =
                |database: &mut Connection| database.pragma_update(None, "max_page_count", pages);
            store.with("written", set).unwrap();
        };
        saved = old();
        room(5);
        let error = store.save(&mut saved).unwrap_err();
        assert!(error.contains("could not be written"), "{error}");
        assert!(next_start(dir.path()) == Saved::default());
        room(1000);
        store.save(&mut saved).unwrap();
        assert!(next_start(dir.path()) == saved);
    }

    // A fault meets a save whose state is the one on disk too, so the simulator can put a crash
    // at any save, the end of a step that changed nothing included.
    #[test]
    fn a_fault_fails_a_save_that_would_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let armed = Arc::new(AtomicBool::new(false));
        let when = armed.clone();
        let (store, failed) = store_in(dir.path()).failing_when(move |_| when.load(SeqCst));
        let mut saved = Saved::default();
        store.save(&mut saved).unwrap();
        armed.store(true, SeqCst);
        assert!(
            store.save(&mut saved).is_err(),
            "the same state again still fails"
        );
        assert!(failed.load(SeqCst));
    }

    // The state file of a core from before is taken over whole, wherever a crash cut that short
    // before, and once: what is saved then is what the next start finds. Catches a start that goes
    // by a database that has only part of the state, and one that goes back to the old file.
    #[test]
    fn a_take_over_that_was_cut_short_is_done_again() {
        type Cut = fn(&Path);
        let all_rows: Cut = |dir| {
            let mut database = database(dir, &key(), false).unwrap();
            put_all(&mut database, &old().rows().unwrap()).unwrap();
        };
        let cuts: [(&str, Cut); 5] = [
            ("before it began", |_| ()),
            ("a database with nothing in it", |dir| {
                std::fs::write(dir.join(FILE), "").unwrap();
            }),
            ("one with no rows", |dir| {
                drop(database(dir, &key(), false).unwrap())
            }),
            ("one with every row", all_rows),
            ("half of the words, not in their place", |dir| {
                std::fs::write(dir.join("marmot-agent-state.json.new"), &MOVED[..9]).unwrap();
            }),
        ];
        for (cut, happened) in cuts {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(OLD_FILE), OLD).unwrap();
            happened(dir.path());
            let store = store_in(dir.path());
            let mut saved = store.load().unwrap();
            assert!(saved == old(), "{cut}");
            saved.set_first_start(Some(7));
            store.save(&mut saved).unwrap();
            assert!(next_start(dir.path()) == saved, "{cut}");
        }
    }

    // A state file that is there again is newer than the database: someone moved the words away,
    // and an older core started afresh. Nothing that the database has from before stays beside it.
    #[test]
    fn a_state_file_that_is_there_again_is_taken_over_in_place_of_all() {
        let dir = tempfile::tempdir().unwrap();
        store_in(dir.path()).save(&mut old()).unwrap();
        let afresh = br#"{"conversation": {"chats": {"g": "c-1"}, "sessions": {}, "people": {},
            "items": {}, "finished": [], "pending": {}, "next": 2}, "read": {"g": 5}}"#;
        std::fs::write(dir.path().join(OLD_FILE), afresh).unwrap();
        assert!(next_start(dir.path()) == Saved::from_state_file(afresh).unwrap());
    }

    // An older core reads its state as JSON, from a file it starts afresh without. In any home that
    // this core has used, it finds words there instead, which it cannot read, and stops.
    #[test]
    fn an_older_core_finds_no_state_and_no_first_start() {
        let dir = tempfile::tempdir().unwrap();
        store_in(dir.path()).load().unwrap();
        let words = std::fs::read_to_string(dir.path().join(OLD_FILE)).unwrap();
        assert!(words.contains(FILE), "{words}");
        assert!(serde_json::from_str::<serde_json::Value>(&words).is_err());
    }

    // Once the words are there, a database is, with the state in it. One that is missing, was
    // copied without its log or was cut short was lost, and a start says so. It does not go on as a
    // first one, which knows nothing of the chats. A person who wants that moves the two files
    // away, and it does not matter that the log is still there.
    #[test]
    fn a_state_that_was_lost_is_no_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let [database, log, words] =
            [FILE, &format!("{FILE}-wal"), OLD_FILE].map(|name| dir.path().join(name));
        let store = store_in(dir.path());
        store.save(&mut old()).unwrap();
        let [without_its_log, its_log] = [&database, &log].map(|file| std::fs::read(file).unwrap());
        drop(store);
        let start = || store_in(dir.path()).load();
        for lost in [&without_its_log[..], b""] {
            std::fs::write(&database, lost).unwrap();
            assert_eq!(start().unwrap_err(), DAMAGED);
        }
        std::fs::remove_file(&database).unwrap();
        for _ in 0..2 {
            assert_eq!(start().unwrap_err(), MISSING);
        }
        std::fs::remove_file(words).unwrap();
        std::fs::write(log, its_log).unwrap();
        assert!(start().unwrap() == Saved::default());
    }

    // A database that is damaged, if only in one byte, or has a row that no core of its form wrote, is
    // refused, and never taken for a first start.
    #[test]
    fn a_damaged_database_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, "no database".repeat(1000)).unwrap();
        assert_eq!(store_in(dir.path()).load().unwrap_err(), DAMAGED);
        std::fs::write(&path, "").unwrap();
        store_in(dir.path()).save(&mut old()).unwrap();
        let mut database = std::fs::read(&path).unwrap();
        *database.last_mut().unwrap() ^= 1;
        std::fs::write(&path, database).unwrap();
        assert_eq!(store_in(dir.path()).load().unwrap_err(), DAMAGED);
        for row in [
            "'a new kind', '1', '1'",
            "'value', '\"a new one\"', '1'",
            "'person', '1', '1'",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = store_in(dir.path());
            let add = format!("INSERT INTO state VALUES ({row})");
            (store.with("written", |database| database.execute(&add, []))).unwrap();
            assert_eq!(store.load().unwrap_err(), DAMAGED, "{row}");
        }
    }

    // Whoever has a copy of the state's files, and not the agent's secret key, can read nothing of
    // what is kept: neither while the core runs nor once it has stopped, when all of the log is in the
    // database. The old file, which was not encrypted, is gone too.
    #[test]
    fn nothing_that_is_kept_can_be_read_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(OLD_FILE), OLD).unwrap();
        let store = store_in(dir.path());
        assert!(store.load().unwrap() == old());
        let rows = old().rows().unwrap().into_iter();
        let mut kept: Vec<_> = rows
            .flat_map(|(kind, key, value)| [kind.into(), key, value])
            .collect();
        // Fewer bytes could be there by chance.
        kept.retain(|part| part.len() > 5);
        let assert_unreadable = |when| {
            for file in std::fs::read_dir(dir.path()).unwrap() {
                let file = std::fs::read(file.unwrap().path()).unwrap();
                for part in &kept {
                    let mut places = file.windows(part.len());
                    let found = places.any(|bytes| bytes == part.as_bytes());
                    assert!(!found, "{when}: {part}");
                }
            }
        };
        assert_unreadable("while the core runs");
        drop(store);
        assert_unreadable("once it has stopped");
    }

    // The state of another agent, as from a backup put into the wrong home, is refused. It stays as
    // it is, and its own agent goes on with it.
    #[test]
    fn another_agents_state_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        store_in(dir.path()).save(&mut old()).unwrap();
        let another = Store::new(dir.path(), &StateKey::of(&[8; 32]));
        assert_eq!(another.load().unwrap_err(), DAMAGED);
        assert!(next_start(dir.path()) == old());
    }

    // What is kept names chats and people, and holds what was said there. If a copy was put back
    // that others can read, they cannot any longer once a core has started on it.
    #[test]
    #[cfg(unix)]
    fn only_the_owner_can_read_what_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        store.save(&mut old()).unwrap();
        let files = || {
            let mut files = Vec::new();
            for entry in std::fs::read_dir(dir.path()).unwrap() {
                let entry = entry.unwrap();
                let mode = entry.metadata().unwrap().permissions().mode();
                files.push((entry.file_name().into_string().unwrap(), mode & 0o777));
            }
            files.sort();
            files
        };
        let database = ["", "-shm", "-wal"].map(|of| format!("{FILE}{of}"));
        let all = [OLD_FILE.to_string()].into_iter().chain(database.clone());
        let private: Vec<_> = all.map(|name| (name, 0o600)).collect();
        assert_eq!(files(), private);
        for file in database {
            let anyone = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(dir.path().join(file), anyone).unwrap();
        }
        next_start(dir.path());
        assert_eq!(files(), private);
    }
}
