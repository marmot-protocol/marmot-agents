//! What `marmot-agent version` prints (D-226): which core this is, for people, and how new the
//! stores are that it opens, by which the installer tells an older core from a newer one.

use nostr_directory::DirectoryCache;
use std::error::Error;
use std::path::Path;
use storage_sqlite::{
    SqlCipherHardening, SqlCipherKey, SqliteAccountStorage, SqliteSharedStorage,
    open_hardened_sqlcipher,
};

/// Which core this is, such as `0.2.0-rc.12 (commit 3f7a1c85, MDK 4523478c)`. The crates give every
/// release candidate the version of the release to come, so whoever builds the core says which it
/// is: the release workflow its version and commit, an install from source its commit.
pub fn name() -> String {
    let given = |value: Option<&'static str>| value.filter(|value| !value.is_empty());
    let release = given(option_env!("MARMOT_AGENT_BUILD_VERSION"));
    let mut about = String::new();
    if release.is_none() {
        about += "built from source, ";
    }
    if let Some(commit) = given(option_env!("MARMOT_AGENT_BUILD_COMMIT")) {
        about += &format!("commit {commit:.8}, ");
    }
    // The revision every MDK crate is pinned at, where the daily bump moves it (D-202).
    let pinned = include_str!("../Cargo.toml").split_once("rev = \"");
    let mdk = pinned.map_or("", |(_, revision)| revision);
    let version = release.unwrap_or(env!("CARGO_PKG_VERSION"));
    format!("{version} ({about}MDK {mdk:.8})")
}

/// The newest schema this core opens of each database in an account home: MDK's three, which are
/// the account's store, the store its accounts share and the directory cache, and then the core's
/// own state. Each has its own number, moves forward only, and is refused when it is newer than the
/// core knows, so a core with any number lower than another's cannot open a home that one has used.
/// The installer compares them place by place, and takes a missing one for lower: each keeps its
/// place, and a new one goes at the end.
pub fn stores() -> Result<[i64; 4], &'static str> {
    newest().map_err(|_| {
        "how new the stores are that it opens could not be read; can it write to the temporary folder?"
    })
}

/// MDK says the numbers only in the databases it makes, so they are read from empty ones.
fn newest() -> Result<[i64; 4], Box<dyn Error>> {
    crate::marmot::start_sqlite();
    let folder = tempfile::tempdir()?;
    // MDK opens nothing through a link it does not trust, and macOS's temporary folder is behind one.
    let folder_path = folder.path().canonicalize()?;
    let [account, shared, cache] =
        ["account", "shared", "cache"].map(|name| folder_path.join(name));
    let key = SqlCipherKey::raw([0; 32]);
    SqliteAccountStorage::open_encrypted(&account, &key)?;
    SqliteSharedStorage::open(&shared)?;
    DirectoryCache::open(cache.clone(), &key)?;
    let newest = |path: &Path, key: Option<&SqlCipherKey>, ledger: &str| {
        let database = rusqlite::Connection::open(path)?;
        if let Some(key) = key {
            open_hardened_sqlcipher(&database, key, SqlCipherHardening::cipher_only())?;
        }
        let query = format!("SELECT max(version) FROM {ledger}");
        Ok::<i64, Box<dyn Error>>(database.query_row(&query, [], |row| row.get(0))?)
    };
    Ok([
        newest(&account, Some(&key), "cgka_schema_migrations")?,
        newest(&shared, None, "shared_schema_migrations")?,
        newest(&cache, Some(&key), "app_cache_schema_migrations")?,
        crate::store::SCHEMA,
    ])
}
