//! The backup of an old account home, taken before the core first opens its store (D-089).
//!
//! MDK upgrades its storage forward only, so this copy is the only way back. It is the whole home,
//! copied to a dated folder beside it that only its owner can read, and checked byte for byte
//! after the copy. Links are copied as links, never followed. A socket or other special file is
//! a running program's, not state, and is left out.
//!
//! Nothing half done is ever under a final name: the copy is made in a private folder beside the
//! home, put on disk, checked, and only then renamed into place, never over anything already
//! there; where the file system cannot rename without the risk of replacing, a file is put in
//! place by a link that is made only where nothing is, and a folder by a plain rename, which
//! replaces nothing but an empty folder. The settings file is published the same way.
//!
//! What can be known to stand in the way of either is asked first, with the old agent still
//! running ([`can_take`], [`can_make`]).

use crate::home::{
    Copied, at, copy_folder, entries, folder_path, partial_beside, remove, rename_new,
};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Why a backup or a file could not be put in place.
#[derive(Debug)]
pub enum Failed {
    /// Nothing is under the final name, and what was made on the way is removed.
    NotMade(io::Error),
    /// It is in place under its final name, but whether that reached the disk could not be
    /// confirmed.
    Unconfirmed(io::Error),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMade(e) | Self::Unconfirmed(e) => write!(f, "{e}"),
        }
    }
}

/// Where the backup of `home` goes: beside it, named after it and the time, such as
/// `codex.backup-20261121T093000Z`.
pub fn place_for(home: &Path, at: SystemTime) -> PathBuf {
    let name = home
        .file_name()
        .map_or_else(|| "home".into(), |n| n.to_string_lossy().into_owned());
    let stamp = utc_stamp(at);
    home.with_file_name(format!("{name}.backup-{stamp}"))
}

/// Copies `home` to `to`, which must not exist, owner-only, and checks the copy. The copy is
/// made beside `to` under a name of its own, and removed if anything fails before it is in place.
pub fn take(home: &Path, to: &Path) -> Result<Copied, Failed> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(Failed::NotMade(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "the backup folder is already there",
        )));
    }
    let partial = partial_beside(to).map_err(Failed::NotMade)?;
    // Opened before anything is put in place, so the one step left afterwards is the sync.
    let folder = folder_of(to).map_err(Failed::NotMade)?;
    let copied = copy_folder(home, &partial, &[]).map_err(Failed::NotMade)?;
    let named =
        make_private(&partial).and_then(|()| rename_new(&partial, to, true).map_err(at(to)));
    named.map_err(|e| {
        let _ = remove(&partial);
        Failed::NotMade(e)
    })?;
    folder.sync_all().map_err(Failed::Unconfirmed)?;
    Ok(copied)
}

/// Writes `bytes` to `to`, owner-only, through a file of its own beside it that is put on disk
/// first, and never over a file already there.
pub fn publish_file(to: &Path, bytes: &[u8]) -> Result<(), Failed> {
    let partial = partial_beside(to).map_err(Failed::NotMade)?;
    let folder = folder_of(to).map_err(Failed::NotMade)?;
    let made = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        rename_new(&partial, to, false)
    })();
    made.map_err(|e| {
        let _ = fs::remove_file(&partial);
        Failed::NotMade(e)
    })?;
    folder.sync_all().map_err(Failed::Unconfirmed)
}

/// Checks, making nothing, that [`take`] can be expected to copy `home` to `to`: something can be
/// made there, everything in the home can be read, and the disk has room for the copy.
pub fn can_take(home: &Path, to: &Path) -> Result<(), String> {
    can_make(to)?;
    let folder = folder_path(to).map_err(|e| e.to_string())?;
    let needed = room_for(home).map_err(|e| format!("not all of it can be read: {e}"))?;
    let disk = rustix::fs::statvfs(folder).map_err(|e| at(folder)(e.into()).to_string())?;
    let free = disk.f_bavail.saturating_mul(disk.f_frsize);
    if needed > free {
        return Err(format!(
            "the copy takes {} MB, and {} has {} MB free",
            needed.div_ceil(1_000_000),
            folder.display(),
            free / 1_000_000
        ));
    }
    Ok(())
}

/// Checks, making nothing, that a file or folder can be made at `to`: its folder is there, and can
/// be read and written.
pub fn can_make(to: &Path) -> Result<(), String> {
    use rustix::fs::{Access, access};
    let folder = folder_path(to).map_err(|e| e.to_string())?;
    let shown = folder.display();
    match fs::metadata(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Err(format!("the folder {shown} is not there; make it first"))
        }
        Err(e) => Err(format!("the folder {shown} cannot be used: {e}")),
        Ok(there) if !there.is_dir() => Err(format!("{shown} is not a folder")),
        Ok(_) => {
            let all = Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK;
            access(folder, all).map_err(|e| {
                let e = io::Error::from(e);
                format!("the folder {shown} cannot be read and written: {e}")
            })
        }
    }
}

/// The bytes a copy of `folder` takes on a disk. Each file is opened, so that one that cannot be
/// read is found now. The old agent still runs, so what is gone by then is passed over.
fn room_for(folder: &Path) -> io::Result<u64> {
    let mut room = 0;
    for entry in entries(folder, &[])? {
        let path = entry.path();
        let one = fs::symlink_metadata(&path).and_then(|there| {
            if there.is_dir() {
                room_for(&path)
            } else if there.is_file() {
                fs::File::open(&path)?;
                // A file takes whole blocks, which are 4 KiB nearly everywhere.
                Ok(there.len().next_multiple_of(4096))
            } else {
                Ok(0)
            }
        });
        match one {
            Ok(bytes) => room += bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(at(&path)(e)),
        }
    }
    Ok(room)
}

/// Finished backups of `home` that earlier imports made, oldest first.
pub fn backups_of(home: &Path) -> Vec<PathBuf> {
    // The time, as `utc_stamp` writes it.
    left_beside(home, "", |rest| {
        rest.replace(|c: char| c.is_ascii_digit(), "0") == "00000000T000000Z"
    })
}

/// Partial backups of `home` an earlier import left behind, for the person to remove.
pub fn partials_of(home: &Path) -> Vec<PathBuf> {
    left_beside(home, ".", |rest| rest.contains(".partial-"))
}

/// What is beside `home` and named as a backup of it: `before`, the home's name, `.backup-`, and
/// something that `fits`.
fn left_beside(home: &Path, before: &str, fits: fn(&str) -> bool) -> Vec<PathBuf> {
    let (Some(parent), Some(name)) = (home.parent(), home.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{before}{}.backup-", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix(&prefix).is_some_and(fits)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// The folder `path` is in, open.
fn folder_of(path: &Path) -> io::Result<fs::File> {
    let folder = folder_path(path)?;
    fs::File::open(folder).map_err(at(folder))
}

/// Makes a copy, and all it holds, readable and writable by its owner alone.
fn make_private(copy: &Path) -> io::Result<()> {
    let set = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    set(copy, 0o700).map_err(at(copy))?;
    for entry in entries(copy, &[])? {
        let path = entry.path();
        let about = entry.metadata().map_err(at(&path))?;
        if about.is_dir() {
            make_private(&path)?;
        } else if about.is_file() {
            let mode = about.permissions().mode() & 0o700 | 0o600;
            set(&path, mode).map_err(at(&path))?;
        }
    }
    Ok(())
}

/// The time as `YYYYMMDDTHHMMSSZ`, in UTC.
pub fn utc_stamp(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The date of a day counted from 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_stamp_is_the_utc_time() {
        let at = UNIX_EPOCH + Duration::from_secs(1_795_253_400);
        assert_eq!(utc_stamp(at), "20261121T093000Z");
        assert_eq!(utc_stamp(UNIX_EPOCH), "19700101T000000Z");
        // A leap day.
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc_stamp(leap), "20000229T000000Z");
    }

    #[test]
    fn a_backup_is_a_checked_private_copy_that_leaves_sockets_out() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex");
        fs::create_dir_all(home.join("accounts/a")).unwrap();
        fs::write(home.join("accounts/a/account.json"), b"{}").unwrap();
        fs::write(home.join("store.sqlite"), vec![7u8; 200_000]).unwrap();
        fs::set_permissions(home.join("store.sqlite"), fs::Permissions::from_mode(0o644)).unwrap();
        let store = fs::File::open(home.join("store.sqlite")).unwrap();
        store.set_modified(UNIX_EPOCH).unwrap();
        std::os::unix::fs::symlink("store.sqlite", home.join("link")).unwrap();
        fs::create_dir(home.join("dev")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(home.join("dev/s.sock")).unwrap();

        let to = place_for(&home, UNIX_EPOCH);
        assert_eq!(to, root.path().join("codex.backup-19700101T000000Z"));
        let copied = take(&home, &to).unwrap();
        assert_eq!(
            copied,
            Copied {
                files: 2,
                bytes: 200_002,
                links: 1,
                left_out: 1
            }
        );
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&to), 0o700);
        assert_eq!(mode(&to.join("store.sqlite")), 0o600);
        let store = fs::metadata(to.join("store.sqlite")).unwrap();
        assert_eq!(store.modified().unwrap(), UNIX_EPOCH, "it keeps its time");
        assert_eq!(
            fs::read_link(to.join("link")).unwrap(),
            Path::new("store.sqlite")
        );
        assert!(!to.join("dev/s.sock").exists());

        // A second backup to the same place is refused.
        assert!(take(&home, &to).is_err());
    }

    #[test]
    fn a_failed_backup_leaves_nothing_and_a_crashed_one_does_not_block_the_next() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("readable"), b"a").unwrap();
        fs::write(home.join("unreadable"), b"b").unwrap();
        fs::set_permissions(home.join("unreadable"), fs::Permissions::from_mode(0o000)).unwrap();
        let to = place_for(&home, UNIX_EPOCH);
        if fs::File::open(home.join("unreadable")).is_ok() {
            return; // Run with powers that read anything, the failure cannot be made.
        }
        assert!(take(&home, &to).is_err());
        assert!(!to.exists());
        assert!(partials_of(&home).is_empty(), "the partial copy is removed");

        // What a crash would leave: a partial copy. It does not stand in the way, and is listed.
        fs::set_permissions(home.join("unreadable"), fs::Permissions::from_mode(0o600)).unwrap();
        let crashed = partial_beside(&to).unwrap();
        fs::create_dir(&crashed).unwrap();
        take(&home, &to).unwrap();
        assert_eq!(partials_of(&home), [crashed]);
    }

    #[test]
    fn a_published_file_never_replaces_one() {
        let root = tempfile::tempdir().unwrap();
        let to = root.path().join("marmot-agent.toml");
        publish_file(&to, b"one").unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"one");
        assert_eq!(
            fs::metadata(&to).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let Failed::NotMade(again) = publish_file(&to, b"two").unwrap_err() else {
            panic!("published over the file");
        };
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"one");
        let left: Vec<_> = fs::read_dir(root.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no partial file is left");
    }

    /// A bare file name is in the working folder, which is what is put on disk after it.
    #[test]
    fn a_bare_name_is_in_the_working_folder() {
        assert!(folder_of(Path::new("imported.toml")).is_ok());
        assert!(folder_of(Path::new("/")).is_err());
    }
}
