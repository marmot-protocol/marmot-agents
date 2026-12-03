//! The message the agent sends its owner once, in their two-person chat, when it is first there
//! (D-192): what the owner can do with it, written by the installer as `welcome.md` in the agent's
//! folder, the folder its settings file is in, never the account home.
//!
//! The file is read once, as the core starts, and only as an ordinary file of at most
//! [`WELCOME_MAX`] bytes of UTF-8, never through a link; anything else is skipped, and what was
//! wrong is logged without the file's text or path (D-071). Once the welcome is queued, a file
//! `welcomed` beside it says so, made before it is queued: neither a restart nor an upgrade put
//! back (D-134) queues it again, since an older core keeps that file as it is, and sends what is
//! queued as the agent's ordinary words. A welcome still queued in an upgrade's copy of the store
//! may go once more after the upgrade is put back (D-192). The file is made only
//! where nothing is, so of two cores on one folder only one queues the welcome; anything at its
//! name, a link included, counts as made, and is never followed.

use rustix::fs::{Mode, OFlags};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// The most the welcome may be, in bytes.
pub const WELCOME_MAX: u64 = 8 * 1024;

/// The welcome's file, in the agent's folder.
pub const WELCOME_FILE: &str = "welcome.md";

/// The file that says the owner was welcomed, in the agent's folder.
pub const WELCOMED_FILE: &str = "welcomed";

/// The welcome to send, and where to note that it was.
#[derive(Clone)]
pub struct Welcome {
    text: String,
    marker: PathBuf,
}

// Nothing of the text, which is the owner's to write.
impl std::fmt::Debug for Welcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Welcome")
    }
}

/// Why a welcome file was skipped, as logged: never its text or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skipped {
    /// It could not be opened: a link, or not readable.
    Unopened,
    /// It is not an ordinary file.
    NotAFile,
    /// It is longer than [`WELCOME_MAX`].
    TooLong,
    /// It is not UTF-8.
    NotText,
    /// It holds nothing but space.
    Empty,
}

impl Welcome {
    /// The welcome in `folder`, the agent's folder, unless the owner was welcomed already or
    /// there is none. A file that cannot be used is skipped, and why is logged.
    pub fn load(folder: &Path) -> Option<Self> {
        if marked(&folder.join(WELCOMED_FILE)) {
            return None;
        }
        match Self::read(folder) {
            Ok(welcome) => welcome,
            Err(skipped) => {
                eprintln!("marmot-agent: the welcome file is not sent: {skipped:?}");
                None
            }
        }
    }

    /// The welcome in `folder`, `None` when there is no file, whether or not the owner was
    /// welcomed.
    pub fn read(folder: &Path) -> Result<Option<Self>, Skipped> {
        let path = folder.join(WELCOME_FILE);
        // Never through a link, and a pipe does not hold the open up.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match rustix::fs::open(&path, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err(Skipped::Unopened),
        };
        let meta = file.metadata().map_err(|_| Skipped::Unopened)?;
        if !meta.is_file() {
            return Err(Skipped::NotAFile);
        }
        let mut bytes = Vec::new();
        (file.take(WELCOME_MAX + 1))
            .read_to_end(&mut bytes)
            .map_err(|_| Skipped::Unopened)?;
        if bytes.len() as u64 > WELCOME_MAX {
            return Err(Skipped::TooLong);
        }
        let text = String::from_utf8(bytes).map_err(|_| Skipped::NotText)?;
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(Skipped::Empty);
        }
        Ok(Some(Self {
            text,
            marker: folder.join(WELCOMED_FILE),
        }))
    }

    /// The welcome's text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the owner was welcomed: something is at the name of the file that says so.
    pub fn sent(&self) -> bool {
        marked(&self.marker)
    }

    /// Notes, on disk, that the owner is welcomed: before the welcome is queued, so a crash in
    /// between loses it rather than sending it twice. `Ok(false)` when something was there
    /// already, as another core on this folder made it: the welcome is that core's to send. The
    /// file is made only where nothing is, which never follows a link.
    pub fn mark(&self) -> std::io::Result<bool> {
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.marker);
        let mut file = match made {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e),
        };
        file.write_all(b"the agent's owner was sent the welcome\n")?;
        file.sync_all()?;
        // The folder too, so the file is there after a crash.
        let folder = (self.marker.parent())
            .filter(|f| !f.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(folder)?.sync_all()?;
        Ok(true)
    }
}

/// Whether anything is at `marker`, not following a link: only a name nothing is at counts as
/// not welcomed, so what cannot be read sends nothing.
fn marked(marker: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(marker), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder_with(bytes: &[u8]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(WELCOME_FILE), bytes).unwrap();
        folder
    }

    #[test]
    fn the_welcome_is_read_trimmed() {
        let folder = folder_with(b"\n# Hello\n\nSay hi.\n\n");
        let welcome = Welcome::load(folder.path()).expect("read");
        assert_eq!(welcome.text(), "# Hello\n\nSay hi.");
        assert!(!welcome.sent());
    }

    #[test]
    fn no_file_is_no_welcome() {
        let folder = tempfile::tempdir().unwrap();
        assert!(matches!(Welcome::read(folder.path()), Ok(None)));
        assert!(Welcome::load(folder.path()).is_none());
    }

    #[test]
    fn a_link_is_never_followed() {
        let folder = tempfile::tempdir().unwrap();
        let real = folder.path().join("elsewhere.md");
        std::fs::write(&real, "hello").unwrap();
        std::os::unix::fs::symlink(&real, folder.path().join(WELCOME_FILE)).unwrap();
        assert_eq!(Welcome::read(folder.path()).unwrap_err(), Skipped::Unopened);
        assert!(Welcome::load(folder.path()).is_none());
    }

    #[test]
    fn a_folder_is_not_a_welcome() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join(WELCOME_FILE)).unwrap();
        assert!(Welcome::read(folder.path()).is_err());
    }

    #[test]
    fn a_welcome_of_the_most_bytes_is_read_and_one_more_is_not() {
        let most = folder_with(&vec![b'a'; WELCOME_MAX as usize]);
        assert!(Welcome::load(most.path()).is_some());
        let over = folder_with(&vec![b'a'; WELCOME_MAX as usize + 1]);
        assert_eq!(Welcome::read(over.path()).unwrap_err(), Skipped::TooLong);
        assert!(Welcome::load(over.path()).is_none());
    }

    #[test]
    fn a_welcome_that_is_not_utf8_or_holds_nothing_is_skipped() {
        let bytes = folder_with(b"hello \xff\xfe");
        assert_eq!(Welcome::read(bytes.path()).unwrap_err(), Skipped::NotText);
        let blank = folder_with(b" \n\t\n");
        assert_eq!(Welcome::read(blank.path()).unwrap_err(), Skipped::Empty);
    }

    #[test]
    fn once_marked_the_welcome_is_not_loaded_again() {
        let folder = folder_with(b"hello");
        let welcome = Welcome::load(folder.path()).unwrap();
        assert!(welcome.mark().unwrap(), "made");
        assert!(welcome.sent());
        assert!(
            !welcome.mark().unwrap(),
            "made once: a second mark finds it"
        );
        assert!(Welcome::load(folder.path()).is_none());
        let mode = std::fs::metadata(folder.path().join(WELCOMED_FILE))
            .map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777)
            .unwrap();
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_welcome_read_by_two_cores_is_marked_by_one() {
        let folder = folder_with(b"hello");
        let first = Welcome::load(folder.path()).unwrap();
        let second = Welcome::load(folder.path()).unwrap();
        assert!(first.mark().unwrap());
        assert!(!second.mark().unwrap(), "the second finds it made");
    }

    #[test]
    fn a_link_at_the_marker_counts_as_marked_and_is_not_followed() {
        let folder = folder_with(b"hello");
        let welcome = Welcome::load(folder.path()).unwrap();
        let target = folder.path().join("target");
        std::os::unix::fs::symlink(&target, folder.path().join(WELCOMED_FILE)).unwrap();
        assert!(welcome.sent(), "a link nothing is at is there all the same");
        assert!(Welcome::load(folder.path()).is_none());
        assert!(!welcome.mark().unwrap());
        assert!(!target.exists(), "nothing is made through the link");
    }
}
