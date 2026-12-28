//! `marmot-agent version` (D-226): which core it is, for people, and the numbers the installer
//! compares two cores by, as the program prints them.

use cgka_traits::storage::StorageError;
use marmot_agent::run::{StateKey, Store};
use nostr_directory::{DirectoryCache, error::DirectoryError};
use std::path::Path;
use storage_sqlite::{
    SqlCipherHardening, SqlCipherKey, SqliteAccountStorage, SqliteSharedStorage,
    open_hardened_sqlcipher,
};

/// Each number is the newest schema of one of an account home's databases that this core opens,
/// whatever MDK is pinned: it refuses one a step newer. MDK names the same number then, and the
/// last is the one of the core's own state.
#[test]
fn it_names_its_mdk_and_the_newest_stores_that_mdk_opens() {
    let said = std::process::Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .arg("version")
        .output()
        .unwrap();
    assert!(said.status.success(), "{said:?}");
    let said = String::from_utf8(said.stdout).unwrap();
    let (name, stores) = said.trim_end().split_once('\n').unwrap();
    let mdk = name.strip_prefix("marmot-agent ").unwrap();
    let mdk = mdk.split_once("MDK ").unwrap().1.trim_end_matches(')');
    assert_eq!(mdk.len(), 8, "{name}");
    let pinned = format!("mdk.git?rev={mdk}");
    assert!(
        include_str!("../../../Cargo.lock").contains(&pinned),
        "{name}"
    );
    let stores: Vec<i64> = stores
        .strip_prefix("stores ")
        .unwrap()
        .split(' ')
        .map(|number| number.parse().unwrap())
        .collect();

    let dir = tempfile::tempdir().unwrap();
    let key = SqlCipherKey::raw([7; 32]);
    let account = |path: &Path| SqliteAccountStorage::open_encrypted(path, &key).map(drop);
    let shared = |path: &Path| SqliteSharedStorage::open(path).map(drop);
    let cache = |path: &Path| match DirectoryCache::open(path.into(), &key) {
        Ok(_) => Ok(()),
        Err(DirectoryError::Storage(error)) => Err(error),
        Err(error) => panic!("{error}"),
    };
    type Open<'a> = &'a dyn Fn(&Path) -> Result<(), StorageError>;
    let databases: [(&str, Option<&SqlCipherKey>, Open); 3] = [
        ("cgka_schema_migrations", Some(&key), &account),
        ("shared_schema_migrations", None, &shared),
        ("app_cache_schema_migrations", Some(&key), &cache),
    ];
    let (state, stores) = stores.split_last().unwrap();
    assert_eq!(stores.len(), databases.len());
    for (&newest, (ledger, key, open)) in stores.iter().zip(databases) {
        let path = dir.path().join(ledger);
        open(&path).unwrap();
        let database = rusqlite::Connection::open(&path).unwrap();
        if let Some(key) = key {
            open_hardened_sqlcipher(&database, key, SqlCipherHardening::cipher_only()).unwrap();
        }
        let add = format!("INSERT INTO {ledger} VALUES (?1, 'a step newer', 0)");
        database.execute(&add, [newest + 1]).unwrap();
        drop(database);
        let refused = open(&path).unwrap_err();
        assert!(
            matches!(refused, StorageError::UnsupportedSchemaVersion { found, latest_supported }
                if (found, latest_supported) == (newest + 1, newest)),
            "{ledger}: {refused:?}"
        );
    }

    let open = || Store::new(dir.path(), &StateKey::of(&[7; 32])).load();
    open().unwrap();
    let database = dir.path().join("marmot-agent-state.sqlite3");
    let database = rusqlite::Connection::open(database).unwrap();
    // The state's key, made from 32 sevens by HKDF (RFC 5869) alone. An agent's state opens with no
    // other, so the way it is made must never change.
    let key = "ed8cc01ceb832f81ead8108be74f89b5d45bc31f315911af1e830ebdd5a2c542";
    let key = SqlCipherKey::raw(hex::decode(key).unwrap().try_into().unwrap());
    open_hardened_sqlcipher(&database, &key, SqlCipherHardening::cipher_only()).unwrap();
    let schema: i64 =
        (database.pragma_query_value(None, "user_version", |row| row.get(0))).unwrap();
    assert_eq!(schema, *state);
    (database.pragma_update(None, "user_version", schema + 1)).unwrap();
    let refused = open().unwrap_err();
    assert!(refused.contains("a newer marmot-agent's"), "{refused}");
}
