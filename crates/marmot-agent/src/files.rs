//! Files the agent sends to a chat (D-090).
//!
//! A driver hands the core a path; the core reads the file only if it is in one of the folders the
//! settings allow, by default the harness's working folder. Each folder is opened once, when the
//! core starts, and a path is followed from that open folder one part at a time, never following
//! a link the system would follow on its own. A link on the way is read and followed by its words,
//! from where it is, by the same rule, so a link may lead elsewhere inside the folder but never
//! out of it, and a `..` never climbs above it. Because each step starts from a folder already
//! open, a folder on the way swapped for a link while the path is followed cannot lead out
//! either. A file that also has a name somewhere else (a hard link), which could be outside, is
//! refused. Only an ordinary file is read, never a folder, a device or a pipe, and only up to
//! [`MAX_FILE`].
//!
//! The file is copied, from the file the core opened and checked, into a private file of the
//! core's own, outside the allowed folders, and MDK reads that copy to encrypt and send it a piece
//! at a time. MDK opens what it sends by its path, and would follow a link on the way, so it is
//! never handed a path in an allowed folder, which the agent could change under it. The copy is
//! removed once the send is over. A whole file is never held in memory.
//!
//! No file inside the account home, which holds the agent's keys, is sent, whichever allowed folder
//! leads to it, unless the owner allows it in the settings (D-099). A file is inside the home when
//! the home is one of the folders on its way, known by its device and inode, or when the allowed
//! folder itself lies inside the home.
//!
//! Nothing here prints a path, a name or a file's contents (D-071). A refusal says why in words
//! the chat can read, and names no path.

use crate::config::Config;
use marmot_agent_driver::{Attachment, ChatId, Reason, Refusal};
use rustix::fs::{Mode, OFlags};
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The largest file the agent may send: 512 MiB, the largest attachment the White Noise Android
/// app opens. MDK encrypts a file it reads from disk a piece at a time, up to 900 MiB.
pub const MAX_FILE: u64 = 512 * 1024 * 1024;

/// The folder in the account home where the core keeps its private copy of each file it sends,
/// while MDK reads it.
pub const OUTGOING_DIR: &str = "outgoing-files";

/// How each private copy's name starts, so one left behind by a crash can be found.
const COPY_PREFIX: &str = ".marmot-agent-send-";

/// How old a copy left behind must be before the core removes it as it starts. A send that is
/// under way keeps its copy far less long than this.
const STALE_COPY_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// The most links one path may pass through, as the system allows.
const MAX_LINKS: usize = 40;

/// The most folders the way up from an allowed folder to the top is walked; a deeper one counts as
/// inside the home.
const MAX_DEPTH: usize = 4096;

/// A file read for sending: a private copy of what it held when it was read, removed when this
/// is dropped.
pub struct Outgoing {
    /// The name people see: the last part of the path the agent gave.
    pub name: String,
    /// Its media type, from the name's extension; `application/octet-stream` when unknown.
    pub media_type: String,
    /// How many bytes it holds.
    pub size: u64,
    copy: Copied,
}

impl Outgoing {
    /// Where the private copy is, for MDK to read it from.
    pub fn path(&self) -> &Path {
        &self.copy.0
    }

    /// What the copy holds.
    #[cfg(test)]
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.path()).unwrap()
    }
}

/// Shows the size, and not the name, the copy's path or what it holds (D-071).
impl std::fmt::Debug for Outgoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outgoing")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// A private copy of a file being sent, removed when this is dropped.
struct Copied(PathBuf);

impl Copied {
    /// Makes a new, empty copy in `dir`, which is made, private, if it is not there. The copy is
    /// only for this process: a name no file has, never through a link, and readable by its
    /// owner alone.
    fn new(dir: &Path) -> std::io::Result<(Self, File)> {
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700).recursive(true);
        builder.create(dir)?;
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).map_err(|_| std::io::Error::other("no randomness"))?;
        let path = dir.join(format!("{COPY_PREFIX}{}", hex::encode(salt)));
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rustix::fs::open(&path, flags, Mode::from_raw_mode(0o600))?;
        Ok((Self(path), File::from(fd)))
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Removes the copies a crash left in `dir` that are older than a day. Anything else there, and
/// a link, is left.
fn remove_stale_copies(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(COPY_PREFIX));
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let stale = (meta.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_COPY_AGE);
        if ours && meta.is_file() && stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// One folder the agent may send files from: the folder itself, held open, and the names a path
/// may reach it by, as the settings give it and as its real path.
struct Root {
    names: Vec<PathBuf>,
    dir: File,
}

/// A folder as the system knows it, whatever its name: its device and inode.
type Id = (u64, u64);

/// The folders the agent may send files from.
#[derive(Clone)]
pub struct Folders {
    allowed: Arc<Vec<Root>>,
    /// The account home, when no file inside it may be sent.
    home: Option<Id>,
    /// Where a file is copied to be sent, outside the allowed folders.
    copies: Arc<PathBuf>,
}

/// No folder, so nothing is sent.
impl Default for Folders {
    fn default() -> Self {
        Self::open(&[], None)
    }
}

/// Shows how many folders there are, and no path (D-071).
impl std::fmt::Debug for Folders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Folders")
            .field("allowed", &self.allowed.len())
            .finish()
    }
}

fn refused(reason: Reason, detail: &str) -> Refusal {
    Refusal {
        reason,
        detail: Some(detail.into()),
        unanswered: false,
        ended: false,
    }
}

fn outside() -> Refusal {
    refused(
        Reason::NotAllowed,
        "The file is outside the folders the agent may send files from.",
    )
}

fn in_home() -> Refusal {
    refused(
        Reason::NotAllowed,
        "The file is in the agent's own home, which holds its keys.",
    )
}

fn unreadable() -> Refusal {
    refused(Reason::Failed, "The file could not be read.")
}

/// Checks the folders the settings list for sending files against the account home, which holds
/// the agent's keys: none may be the home, hold it or lie inside it. Each is compared by its real
/// path, links followed, as [`Folders::new`] opens it; one that is not there allows nothing
/// anyway. The refusal names no path (D-071). Not checked when the owner allows files from the
/// home (D-099).
pub fn apart_from_home(folders: &[PathBuf], home: &Path) -> Result<(), String> {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    for folder in folders {
        let Ok(real) = std::fs::canonicalize(folder) else {
            continue;
        };
        if real.starts_with(&home) || home.starts_with(&real) {
            return Err(
                "a folder in `files_from` is the account home, holds it or lies inside it, and \
                 the home holds the agent's keys; take that folder out of the settings, or, to \
                 let the agent send files from its home, add `send_files_from_agent_home = true`"
                    .into(),
            );
        }
    }
    Ok(())
}

impl Folders {
    /// The folders the settings allow, kept apart from the account home unless the owner allows
    /// files from it (D-099). A folder listed in `files_from` that is, holds or lies inside the
    /// home is refused, as [`apart_from_home`] says.
    pub fn from_config(config: &Config) -> Result<Self, String> {
        let home = (!config.send_files_from_agent_home).then_some(config.home.as_path());
        if let (Some(home), Some(listed)) = (home, &config.files_from) {
            apart_from_home(listed, home)?;
        }
        let copies = config.home.join(OUTGOING_DIR);
        remove_stale_copies(&copies);
        Ok(Self::new(&config.file_folders(), home).copied_to(copies))
    }

    /// The folders, each opened now. One that does not exist, or cannot be opened, allows
    /// nothing. With `home`, no file inside it is sent, whichever folder leads to it.
    pub fn new(folders: &[PathBuf], home: Option<&Path>) -> Self {
        // A home that is not there holds nothing.
        Self::open(folders, home.and_then(id_of_path))
    }

    /// Other folders, each opened now, under the same rule for the account home as these: a
    /// chat's own folder (D-101) keeps files inside the home out as the settings' folders do.
    pub fn others(&self, folders: &[PathBuf]) -> Self {
        Self {
            copies: self.copies.clone(),
            ..Self::open(folders, self.home)
        }
    }

    /// These folders, with each file sent copied first into `dir`, a folder only the core
    /// writes in, outside the allowed folders. Without it, the copies go to the system's
    /// temporary folder.
    pub fn copied_to(self, dir: PathBuf) -> Self {
        Self {
            copies: Arc::new(dir),
            ..self
        }
    }

    fn open(folders: &[PathBuf], home: Option<Id>) -> Self {
        let allowed = folders
            .iter()
            .filter_map(|folder| {
                let real = std::fs::canonicalize(folder).ok()?;
                let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
                let dir = File::from(rustix::fs::open(&real, flags, Mode::empty()).ok()?);
                let mut names = vec![real];
                if let Ok(given) = std::path::absolute(folder)
                    && !names.contains(&given)
                {
                    names.push(given);
                }
                Some(Root { names, dir })
            })
            .collect();
        Self {
            allowed: Arc::new(allowed),
            home,
            copies: Arc::new(std::env::temp_dir()),
        }
    }

    /// Reads the file at `path` for sending, into a private copy, or says why it may not be sent.
    pub fn read(&self, path: &Path) -> Result<Outgoing, Refusal> {
        if self.allowed.is_empty() {
            return Err(refused(
                Reason::NotSupported,
                "No folder is set for the agent to send files from.",
            ));
        }
        if !path.is_absolute() {
            return Err(refused(
                Reason::Invalid,
                "The agent did not give a whole path.",
            ));
        }
        let mut first = None;
        for root in self.allowed.iter() {
            let Some(rest) = root.names.iter().find_map(|n| path.strip_prefix(n).ok()) else {
                continue;
            };
            match root.open(rest, self.home) {
                Ok(file) => return finish(file, path, &self.copies),
                Err(refusal) => {
                    first.get_or_insert(refusal);
                }
            }
        }
        Err(first.unwrap_or_else(outside))
    }
}

impl Root {
    /// Opens `rest`, a path inside this folder, one part at a time from the folder held open. With
    /// `home`, a file with the home on its way is refused.
    fn open(&self, rest: &Path, home: Option<Id>) -> Result<File, Refusal> {
        // The folders opened on the way, below this one; a `..` goes back to the one before.
        let mut opened: Vec<File> = Vec::new();
        let mut parts: VecDeque<OsString> = VecDeque::new();
        push_front(&mut parts, rest);
        let mut links = 0;
        while let Some(part) = parts.pop_front() {
            if part == ".." {
                if opened.pop().is_none() {
                    return Err(outside());
                }
                continue;
            }
            let at: BorrowedFd<'_> = opened.last().map_or(self.dir.as_fd(), |d| d.as_fd());
            let last = parts.is_empty();
            // A link is never followed by the system here, and a pipe is never waited on.
            let flags = if last {
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC
            } else {
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
            };
            let error = match rustix::fs::openat(at, part.as_os_str(), flags, Mode::empty()) {
                Ok(fd) if last => {
                    // The folders still open are the file's own, from this one down, since a
                    // `..` closes the last and a whole link starts again from this one.
                    // One whose identity the system does not give counts as the home. Whether the
                    // allowed folder itself lies in the home is asked again now, of the folder held
                    // open, since it may have been moved there after the start.
                    if let Some(home) = home
                        && (opened.iter().any(|d| id_of(d).is_none_or(|i| i == home))
                            || lies_in(&self.dir, home))
                    {
                        return Err(in_home());
                    }
                    return Ok(File::from(fd));
                }
                Ok(fd) => {
                    opened.push(File::from(fd));
                    continue;
                }
                Err(error) => error,
            };
            // It may be a link: read it, and follow its words from here, one part at a time.
            let Ok(target) = rustix::fs::readlinkat(at, part.as_os_str(), Vec::new()) else {
                return Err(match error {
                    rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR => {
                        refused(Reason::Invalid, "There is no such file.")
                    }
                    _ => unreadable(),
                });
            };
            links += 1;
            if links > MAX_LINKS {
                return Err(refused(Reason::Invalid, "The path passes too many links."));
            }
            let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
            if target.is_absolute() {
                // A whole path counts only if it names this folder; it starts again from there.
                let Some(inside) = self.names.iter().find_map(|n| target.strip_prefix(n).ok())
                else {
                    return Err(outside());
                };
                opened.clear();
                push_front(&mut parts, inside);
            } else {
                push_front(&mut parts, &target);
            }
        }
        // The path ends at a folder.
        Err(refused(
            Reason::Invalid,
            "Only an ordinary file can be sent.",
        ))
    }
}

/// The device and inode of an open file, if the system says.
fn id_of(file: &File) -> Option<Id> {
    let meta = file.metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Whether the folder held open is `home` or lies inside it, found from the folder itself by going
/// up one `..` at a time to the top, so a rename of its name or of a folder above it cannot make
/// the answer describe another folder. When the way up cannot be followed, it counts as inside.
fn lies_in(dir: &File, home: Id) -> bool {
    // Only the folder's identity is needed on the way, so where the system allows, the folders
    // above are opened without needing leave to read them.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let Some(mut id) = id_of(dir) else {
        return true;
    };
    let mut here: Option<File> = None;
    for _ in 0..MAX_DEPTH {
        if id == home {
            return true;
        }
        let at = here.as_ref().unwrap_or(dir).as_fd();
        let Ok(up) = rustix::fs::openat(at, "..", flags, Mode::empty()) else {
            return true;
        };
        let up = File::from(up);
        let Some(above) = id_of(&up) else {
            return true;
        };
        if above == id {
            // The top, which is its own `..`.
            return false;
        }
        id = above;
        here = Some(up);
    }
    true
}

/// The device and inode of the folder at `path`, links followed.
fn id_of_path(path: &Path) -> Option<Id> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Puts the parts of `path` in front of those still to follow.
fn push_front(parts: &mut VecDeque<OsString>, path: &Path) {
    let names: Vec<&OsStr> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name),
            Component::ParentDir => Some(OsStr::new("..")),
            _ => None,
        })
        .collect();
    for name in names.into_iter().rev() {
        parts.push_front(name.to_os_string());
    }
}

/// Copies a file opened inside a folder into a private copy in `copies`, if it is one that may be
/// sent. What is copied is read from the file opened, up to one byte past the limit, whatever its
/// size said.
fn finish(file: File, path: &Path, copies: &Path) -> Result<Outgoing, Refusal> {
    let meta = file.metadata().map_err(|_| unreadable())?;
    if !meta.is_file() {
        return Err(refused(
            Reason::Invalid,
            "Only an ordinary file can be sent.",
        ));
    }
    if meta.nlink() > 1 {
        return Err(refused(
            Reason::NotAllowed,
            "The file has another name, which may be outside the folders the agent may send files from.",
        ));
    }
    let too_big = || {
        refused(
            Reason::NotSupported,
            &format!(
                "The file is larger than the agent may send ({} MiB).",
                MAX_FILE / (1024 * 1024)
            ),
        )
    };
    if meta.len() > MAX_FILE {
        return Err(too_big());
    }
    let uncopied = || {
        refused(
            Reason::Failed,
            "The file could not be copied to be sent; the disk may be full.",
        )
    };
    let (copy, mut out) = Copied::new(copies).map_err(|_| uncopied())?;
    let size = std::io::copy(&mut (&file).take(MAX_FILE + 1), &mut out).map_err(|_| uncopied())?;
    drop(out);
    if size > MAX_FILE {
        return Err(too_big());
    }
    if size == 0 {
        return Err(refused(Reason::Invalid, "The file is empty."));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n.len() <= 255)
        .unwrap_or_else(|| "file".into());
    let media_type = media_type(&name).to_string();
    Ok(Outgoing {
        name,
        media_type,
        size,
        copy,
    })
}

/// The media type for a file name, from its extension.
fn media_type(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "txt" | "log" | "text" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "json" => "application/json",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "tar" => "application/x-tar",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

// ------------------------------------------------------------------------ inbound attachments

/// The largest inbound attachment the core will stage: 64 MiB.
pub const MAX_INBOUND_FILE: usize = 64 * 1024 * 1024;

/// The largest total bytes of inbound attachments staged for one message: 64 MiB.
pub const MAX_INBOUND_MESSAGE: usize = MAX_INBOUND_FILE;

/// The most attachments staged for one message.
pub const MAX_INBOUND_FILES_PER_MESSAGE: usize = 16;

/// The most bytes kept across the core's inbound inbox at once: 256 MiB. Older staged files are
/// evicted before a new one is written.
pub const MAX_INBOUND_STORAGE: u64 = 256 * 1024 * 1024;

/// Why an inbound attachment could not be staged on disk. Prints no path or name (D-071).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageError {
    /// The file exceeds the per-file or total inbox size limit.
    TooLarge,
    /// The inbox directory lies inside the agent's account home, which holds its keys.
    InHome,
    /// Creating the inbox or writing the file failed.
    Io,
}

struct StagedFile {
    chat: ChatId,
    path: PathBuf,
    size: u64,
}

/// Bounded temporary storage for decrypted inbound attachments, kept outside the account home and
/// removed when a chat starts a new session or the core stops. Each chat's files are in a folder of
/// its own, named by [`ChatId::key`], so that a container that serves one chat can be given that
/// chat's alone (`tools/pi/pi.sh`, D-253).
pub struct Inbox {
    root: PathBuf,
    /// The account home, when known, so the inbox never stages files inside it.
    home: Option<Id>,
    /// The account home's owner uid, when known, so an attacker-owned directory is refused.
    home_uid: Option<u32>,
    max_file: usize,
    max_storage: u64,
    dir: Option<File>,
    staged: VecDeque<StagedFile>,
    total_bytes: u64,
    seq: u64,
}

/// Shows only the count and total size of staged files, never a path or name (D-071).
impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("files", &self.staged.len())
            .field("bytes", &self.total_bytes)
            .finish_non_exhaustive()
    }
}

impl Inbox {
    /// A per-account inbox under `$XDG_RUNTIME_DIR` (when set and absolute) or the system
    /// temporary directory, kept apart from `home`. When `home` is given, the folder name is
    /// derived from it so a restart after a crash purges any decrypted files left behind by the
    /// previous run, and container launchers can bind-mount it read-only at the same path.
    pub fn for_home(home: Option<&Path>) -> Self {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(std::env::temp_dir);
        let name = match home {
            Some(path) => {
                let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
                let digest = <sha2::Sha256 as sha2::Digest>::digest(
                    canonical.as_os_str().as_encoded_bytes(),
                );
                format!("marmot-agent-inbox-{}", hex::encode(&digest[..8]))
            }
            None => {
                let mut salt = [0u8; 8];
                let _ = getrandom::fill(&mut salt);
                format!(
                    "marmot-agent-inbox-{}-{}",
                    std::process::id(),
                    hex::encode(salt)
                )
            }
        };
        let inbox = Self::with_limits(base.join(name), home, MAX_INBOUND_FILE, MAX_INBOUND_STORAGE);
        inbox.purge_stale();
        inbox
    }

    /// An inbox rooted at `root` with explicit byte limits.
    pub fn with_limits(
        root: PathBuf,
        home: Option<&Path>,
        max_file: usize,
        max_storage: u64,
    ) -> Self {
        let home_meta = home.and_then(|p| std::fs::metadata(p).ok());
        Self {
            root,
            home: home_meta.as_ref().map(|m| (m.dev(), m.ino())),
            home_uid: home_meta.as_ref().map(MetadataExt::uid),
            max_file,
            max_storage,
            dir: None,
            staged: VecDeque::new(),
            total_bytes: 0,
            seq: 0,
        }
    }

    /// Verifies that an opened inbox directory fd is owned by us, has private `0o700`
    /// permissions, and does not lie inside `self.home`. Fails closed on any mismatch.
    fn verify_private_dir(&self, dir: &File) -> Result<(), StageError> {
        if let Some(home) = self.home
            && lies_in(dir, home)
        {
            return Err(StageError::InHome);
        }
        // `fchmod` on the open fd fails with EPERM if another user pre-created the directory.
        rustix::fs::fchmod(dir.as_fd(), Mode::from_raw_mode(0o700)).map_err(|_| StageError::Io)?;
        let meta = dir.metadata().map_err(|_| StageError::Io)?;
        if !meta.is_dir() || (meta.mode() & 0o777) != 0o700 {
            return Err(StageError::Io);
        }
        if let Some(uid) = self.home_uid
            && meta.uid() != uid
        {
            return Err(StageError::Io);
        }
        Ok(())
    }

    /// Removes any leftover files and chats' folders of a previous run from `self.root`, only after
    /// verifying ownership, `0o700` permissions, and that it lies outside `self.home`.
    fn purge_stale(&self) {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let Ok(fd) = rustix::fs::open(&self.root, flags, Mode::empty()) else {
            return;
        };
        let dir = File::from(fd);
        if self.verify_private_dir(&dir).is_err() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                // A link is no folder here: it is removed, and what it leads to is left alone.
                let _ = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    std::fs::remove_dir_all(entry.path())
                } else {
                    std::fs::remove_file(entry.path())
                };
            }
        }
    }

    /// Opens the folder of `chat`'s files, and makes it first if need be: the chat's container can
    /// have made it already. A link in its place is refused.
    fn chat_dir(&self, key: &str) -> Result<File, StageError> {
        let root = self.dir.as_ref().ok_or(StageError::Io)?;
        match rustix::fs::mkdirat(root.as_fd(), key, Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(_) => return Err(StageError::Io),
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rustix::fs::openat(root.as_fd(), key, flags, Mode::empty())
            .map_err(|_| StageError::Io)?;
        let dir = File::from(fd);
        self.verify_private_dir(&dir)?;
        Ok(dir)
    }

    /// Writes `bytes` into the inbox for `chat`, evicting the oldest staged files first if needed
    /// to stay within `max_storage`.
    pub fn stage(
        &mut self,
        chat: &ChatId,
        name: &str,
        media_type: &str,
        bytes: &[u8],
    ) -> Result<Attachment, StageError> {
        let size = bytes.len() as u64;
        if bytes.len() > self.max_file || size > self.max_storage {
            return Err(StageError::TooLarge);
        }
        self.ensure_dir()?;
        while self.total_bytes.saturating_add(size) > self.max_storage {
            let Some(old) = self.staged.pop_front() else {
                break;
            };
            let _ = std::fs::remove_file(&old.path);
            self.total_bytes = self.total_bytes.saturating_sub(old.size);
        }
        let key = chat.key();
        let dir = self.chat_dir(&key)?;
        self.seq += 1;
        let file_name = format!("{:06}-{}", self.seq, safe_file_name(name));
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(0o600);
        let fd =
            rustix::fs::openat(dir.as_fd(), &file_name, flags, mode).map_err(|_| StageError::Io)?;
        let mut file = File::from(fd);
        let full_path = self.root.join(key).join(&file_name);
        if file.write_all(bytes).is_err() {
            drop(file);
            let _ = std::fs::remove_file(&full_path);
            return Err(StageError::Io);
        }
        self.staged.push_back(StagedFile {
            chat: chat.clone(),
            path: full_path.clone(),
            size,
        });
        self.total_bytes = self.total_bytes.saturating_add(size);
        Ok(Attachment {
            path: full_path,
            name: name.to_string(),
            media_type: media_type.to_string(),
        })
    }

    /// Removes every staged file belonging to `chat`. Its folder stays: the chat's container, which
    /// goes on with the new session, has it mounted.
    pub fn clear_chat(&mut self, chat: &ChatId) {
        let mut kept = VecDeque::with_capacity(self.staged.len());
        while let Some(item) = self.staged.pop_front() {
            if &item.chat == chat {
                let _ = std::fs::remove_file(&item.path);
                self.total_bytes = self.total_bytes.saturating_sub(item.size);
            } else {
                kept.push_back(item);
            }
        }
        self.staged = kept;
    }

    fn ensure_dir(&mut self) -> Result<(), StageError> {
        if self.dir.is_some() {
            return Ok(());
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        let created = match builder.create(&self.root) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(StageError::Io),
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match rustix::fs::open(&self.root, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(_) => {
                if created {
                    let _ = std::fs::remove_dir(&self.root);
                }
                return Err(StageError::Io);
            }
        };
        let dir = File::from(fd);
        if let Err(err) = self.verify_private_dir(&dir) {
            drop(dir);
            if created {
                let _ = std::fs::remove_dir(&self.root);
            }
            return Err(err);
        }
        self.dir = Some(dir);
        Ok(())
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        for item in self.staged.drain(..) {
            let _ = std::fs::remove_file(&item.path);
        }
        // Keep a per-account inbox directory intact across core reconnects and restarts so
        // read-only container bind-mounts (`packages/openclaw/run.sh`, `python/hermes/run.sh`)
        // never point at a deleted inode; `purge_stale` cleans any leftovers on startup.
        if self.dir.take().is_some() && self.home.is_none() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A safe single path component derived from an untrusted attachment filename.
fn safe_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let mut out = String::new();
    for ch in base.chars() {
        if ch == '\0' || ch.is_control() || ch == '/' || ch == '\\' {
            continue;
        }
        if out.len() + ch.len_utf8() > 120 {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(dir: &Path) -> Folders {
        Folders::new(&[dir.to_path_buf()], None)
    }

    fn reason(result: Result<Outgoing, Refusal>) -> Reason {
        result.expect_err("refused").reason
    }

    #[test]
    fn a_file_in_the_folder_is_read_with_its_name_and_type() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
        let file = folders(dir.path())
            .read(&dir.path().join("notes.txt"))
            .unwrap();
        assert_eq!(file.name, "notes.txt");
        assert_eq!(file.media_type, "text/plain");
        assert_eq!(file.bytes(), b"hello");
    }

    #[test]
    fn a_file_in_a_folder_inside_is_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("out")).unwrap();
        std::fs::write(dir.path().join("out/report.pdf"), "%PDF-").unwrap();
        let path = dir.path().join("out/../out/report.pdf");
        let file = folders(dir.path()).read(&path).unwrap();
        assert_eq!(file.media_type, "application/pdf");
    }

    #[test]
    fn a_file_outside_the_folders_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "key").unwrap();
        let out = folders(dir.path()).read(&other.path().join("secret.txt"));
        assert_eq!(reason(out), Reason::NotAllowed);
        // The same through `..`.
        let name = other.path().file_name().unwrap();
        let sneaky = dir.path().join("..").join(name).join("secret.txt");
        assert_eq!(
            reason(folders(dir.path()).read(&sneaky)),
            Reason::NotAllowed
        );
    }

    #[test]
    fn a_link_out_of_the_folder_is_refused_and_one_inside_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "key").unwrap();
        std::os::unix::fs::symlink(other.path().join("secret.txt"), dir.path().join("link.txt"))
            .unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("away")).unwrap();
        let f = folders(dir.path());
        assert_eq!(
            reason(f.read(&dir.path().join("link.txt"))),
            Reason::NotAllowed
        );
        assert_eq!(
            reason(f.read(&dir.path().join("away/secret.txt"))),
            Reason::NotAllowed
        );
        std::fs::write(dir.path().join("real.txt"), "fine").unwrap();
        std::os::unix::fs::symlink(dir.path().join("real.txt"), dir.path().join("alias.md"))
            .unwrap();
        let file = f.read(&dir.path().join("alias.md")).unwrap();
        assert_eq!(file.name, "alias.md", "the name the agent gave");
        assert_eq!(file.bytes(), b"fine");
    }

    #[test]
    fn a_relative_link_is_followed_inside_and_refused_when_it_climbs_out() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "key").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("real.txt"), "fine").unwrap();
        std::os::unix::fs::symlink("../real.txt", dir.path().join("sub/up.txt")).unwrap();
        let away = Path::new("../..")
            .join(other.path().strip_prefix("/").unwrap())
            .join("secret.txt");
        std::os::unix::fs::symlink(&away, dir.path().join("sub/out.txt")).unwrap();
        let f = folders(dir.path());
        assert_eq!(
            f.read(&dir.path().join("sub/up.txt")).unwrap().bytes(),
            b"fine"
        );
        assert_eq!(
            reason(f.read(&dir.path().join("sub/out.txt"))),
            Reason::NotAllowed
        );
    }

    // The folder is named in the settings through a link: a path may name it either way.
    #[test]
    fn a_folder_reached_through_a_link_is_known_by_both_names() {
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("real")).unwrap();
        std::fs::write(base.path().join("real/notes.txt"), "hello").unwrap();
        std::os::unix::fs::symlink(base.path().join("real"), base.path().join("named")).unwrap();
        let f = folders(&base.path().join("named"));
        assert!(f.read(&base.path().join("named/notes.txt")).is_ok());
        assert!(f.read(&base.path().join("real/notes.txt")).is_ok());
    }

    // A folder on the way that is swapped for a link to somewhere else while paths are followed
    // never leads out: each step starts from a folder already open, and a link is followed only
    // by its words, which here lead out and are refused.
    #[test]
    fn a_folder_on_the_way_swapped_for_a_link_never_leads_out() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("file.txt"), "secret").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/file.txt"), "inside").unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let swapper = {
            let (dir, other, stop) = (
                dir.path().to_path_buf(),
                other.path().to_path_buf(),
                stop.clone(),
            );
            std::thread::spawn(move || {
                let mut swaps = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::fs::rename(dir.join("sub"), dir.join("parked")).unwrap();
                    std::os::unix::fs::symlink(&other, dir.join("sub")).unwrap();
                    std::thread::yield_now();
                    std::fs::remove_file(dir.join("sub")).unwrap();
                    std::fs::rename(dir.join("parked"), dir.join("sub")).unwrap();
                    swaps += 1;
                }
                swaps
            })
        };
        let f = folders(dir.path());
        let (mut sent, mut refused) = (0, 0);
        for _ in 0..20_000 {
            match f.read(&dir.path().join("sub/file.txt")) {
                Ok(file) => {
                    assert_eq!(file.bytes(), b"inside", "a file from outside was read");
                    sent += 1;
                }
                Err(_) => refused += 1,
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let swaps = swapper.join().unwrap();
        assert!(swaps > 0 && sent + refused == 20_000);
    }

    // A folder on the way that cannot be opened is refused, never gone around.
    #[test]
    fn a_folder_on_the_way_that_cannot_be_opened_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("locked")).unwrap();
        std::fs::write(dir.path().join("locked/notes.txt"), "hello").unwrap();
        let locked = dir.path().join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&locked).is_ok(); // as root, nothing is locked
        let out = folders(dir.path()).read(&locked.join("notes.txt"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        if !readable {
            assert_eq!(reason(out), Reason::Failed);
        }
    }

    // A folder the core opened stays the one it reads from: put back with a link in its place,
    // the link is not followed.
    #[test]
    fn the_folder_itself_swapped_for_a_link_is_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("file.txt"), "secret").unwrap();
        std::fs::create_dir(base.path().join("work")).unwrap();
        let f = folders(&base.path().join("work"));
        std::fs::rename(base.path().join("work"), base.path().join("gone")).unwrap();
        std::os::unix::fs::symlink(other.path(), base.path().join("work")).unwrap();
        let out = f.read(&base.path().join("work/file.txt"));
        assert_eq!(
            reason(out),
            Reason::Invalid,
            "read from the folder held open"
        );
    }

    #[test]
    fn a_file_with_another_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "key").unwrap();
        if std::fs::hard_link(other.path().join("secret.txt"), dir.path().join("x.txt")).is_err() {
            return; // two folders on different file systems: nothing to test
        }
        let out = folders(dir.path()).read(&dir.path().join("x.txt"));
        assert_eq!(reason(out), Reason::NotAllowed);
    }

    #[test]
    fn what_is_not_an_ordinary_file_with_something_in_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let f = folders(dir.path());
        assert_eq!(reason(f.read(dir.path())), Reason::Invalid, "a folder");
        assert_eq!(reason(f.read(&dir.path().join("gone"))), Reason::Invalid);
        std::fs::write(dir.path().join("empty"), "").unwrap();
        assert_eq!(reason(f.read(&dir.path().join("empty"))), Reason::Invalid);
        assert_eq!(reason(f.read(Path::new("notes.txt"))), Reason::Invalid);
    }

    #[test]
    fn a_pipe_is_refused_without_waiting_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        if !made.is_ok_and(|s| s.success()) {
            return;
        }
        assert_eq!(reason(folders(dir.path()).read(&pipe)), Reason::Invalid);
    }

    #[test]
    fn a_file_over_128_mib_is_copied_to_be_sent_and_the_copy_removed_after() {
        // 128 MiB was the old limit, when the file was held in memory to be sent. A file past it
        // is copied into the core's own folder, readable by the core alone, for MDK to read.
        let size = 128 * 1024 * 1024 + 1;
        let dir = tempfile::tempdir().unwrap();
        let copies = tempfile::tempdir().unwrap();
        let big = std::fs::File::create(dir.path().join("app.apk")).unwrap();
        big.set_len(size).unwrap();
        let out = folders(dir.path())
            .copied_to(copies.path().join("outgoing"))
            .read(&dir.path().join("app.apk"))
            .unwrap();
        assert_eq!(out.size, size);
        assert_eq!(
            out.path().parent(),
            Some(copies.path().join("outgoing").as_path())
        );
        let meta = std::fs::symlink_metadata(out.path()).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.len(), size);
        assert_eq!(meta.mode() & 0o777, 0o600, "the copy is the core's alone");
        let folder = std::fs::metadata(copies.path().join("outgoing")).unwrap();
        assert_eq!(folder.mode() & 0o777, 0o700);
        assert!(!format!("{out:?}").contains("outgoing"), "no path is shown");
        let copy = out.path().to_path_buf();
        drop(out);
        assert!(!copy.exists(), "the copy is removed once the send is over");
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let copies = tempfile::tempdir().unwrap();
        let big = std::fs::File::create(dir.path().join("big.bin")).unwrap();
        big.set_len(MAX_FILE + 1).unwrap();
        let out = folders(dir.path())
            .copied_to(copies.path().to_path_buf())
            .read(&dir.path().join("big.bin"));
        let refusal = out.expect_err("refused");
        assert_eq!(refusal.reason, Reason::NotSupported);
        assert_eq!(
            refusal.detail.as_deref(),
            Some("The file is larger than the agent may send (512 MiB).")
        );
        assert_eq!(std::fs::read_dir(copies.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_empty_file_is_refused_and_leaves_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let copies = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty.txt"), "").unwrap();
        let out = folders(dir.path())
            .copied_to(copies.path().to_path_buf())
            .read(&dir.path().join("empty.txt"));
        assert_eq!(reason(out), Reason::Invalid);
        assert_eq!(std::fs::read_dir(copies.path()).unwrap().count(), 0);
    }

    #[test]
    fn copies_a_crash_left_behind_are_removed_and_nothing_else() {
        let copies = tempfile::tempdir().unwrap();
        let day_ago = std::time::SystemTime::now() - STALE_COPY_AGE;
        let make = |name: &str, old: bool| {
            let path = copies.path().join(name);
            let file = std::fs::File::create(&path).unwrap();
            if old {
                file.set_modified(day_ago).unwrap();
            }
            path
        };
        let stale = make(&format!("{COPY_PREFIX}old"), true);
        let current = make(&format!("{COPY_PREFIX}new"), false);
        let other = make("notes.txt", true);
        remove_stale_copies(copies.path());
        assert!(!stale.exists());
        assert!(current.exists(), "a send under way keeps its copy");
        assert!(other.exists());
    }

    #[test]
    fn no_listed_folder_is_holds_or_lies_inside_the_home() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let out = root.path().join("out");
        std::fs::create_dir_all(home.join("dev")).unwrap();
        std::fs::create_dir(&out).unwrap();
        std::os::unix::fs::symlink(&home, root.path().join("link")).unwrap();
        for bad in [
            home.clone(),
            home.join("dev"),
            root.path().to_path_buf(),
            root.path().join("link/dev"),
        ] {
            let why = apart_from_home(&[out.clone(), bad], &home).unwrap_err();
            assert!(!why.contains('/'), "{why}");
        }
        apart_from_home(&[out, root.path().join("missing")], &home).unwrap();
    }

    /// A working folder that holds the account home, as `~` holds an installed agent's: the home
    /// with its keys, and a file of the agent's work beside it.
    fn holding_the_home() -> (tempfile::TempDir, PathBuf) {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("agent");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("keys.json"), "keys").unwrap();
        std::fs::write(work.path().join("notes.txt"), "work").unwrap();
        (work, home)
    }

    // The home holds the agent's keys: no file inside it is sent, wherever the allowed folder
    // is, and by whatever path or link the agent names it (D-099). The rest of the folder is.
    #[test]
    fn no_file_inside_the_account_home_is_sent_from_a_folder_that_holds_it() {
        let (work, home) = holding_the_home();
        let w = work.path();
        std::os::unix::fs::symlink(home.join("keys.json"), w.join("whole.json")).unwrap();
        std::os::unix::fs::symlink("agent/keys.json", w.join("relative.json")).unwrap();
        std::os::unix::fs::symlink(&home, w.join("home-link")).unwrap();
        std::fs::create_dir(w.join("out")).unwrap();
        std::os::unix::fs::symlink("../agent", w.join("out/up")).unwrap();
        let f = Folders::new(&[w.to_path_buf()], Some(&home));
        for path in [
            home.join("keys.json"),
            w.join("whole.json"),
            w.join("relative.json"),
            w.join("home-link/keys.json"),
            w.join("out/up/keys.json"),
            w.join("out/../agent/./keys.json"),
        ] {
            let refusal = f.read(&path).unwrap_err();
            assert_eq!(refusal.reason, Reason::NotAllowed, "{}", path.display());
            let detail = refusal.detail.unwrap();
            assert!(
                !detail.contains('/') && !detail.contains("agent/"),
                "{detail}"
            );
        }
        assert_eq!(f.read(&w.join("notes.txt")).unwrap().bytes(), b"work");
        // A path that passes through the home and leaves it ends outside it.
        let back = f.read(&home.join("../notes.txt")).unwrap();
        assert_eq!(back.bytes(), b"work");
    }

    // A chat's own folder (D-101) keeps the home's files out as the settings' folders do, and
    // lets them through only when the owner allows it (D-099).
    #[test]
    fn a_chats_folder_that_holds_the_home_keeps_its_files_out() {
        let (work, home) = holding_the_home();
        let w = work.path().to_path_buf();
        let kept = Folders::new(&[], Some(&home)).others(std::slice::from_ref(&w));
        assert_eq!(
            reason(kept.read(&home.join("keys.json"))),
            Reason::NotAllowed
        );
        assert_eq!(kept.read(&w.join("notes.txt")).unwrap().bytes(), b"work");
        let allowed = Folders::new(&[], None).others(std::slice::from_ref(&w));
        assert_eq!(
            allowed.read(&home.join("keys.json")).unwrap().bytes(),
            b"keys"
        );
    }

    // An allowed folder inside the home sends nothing from it, nor does the home itself.
    #[test]
    fn a_folder_inside_the_account_home_sends_nothing() {
        let (_work, home) = holding_the_home();
        std::fs::create_dir(home.join("out")).unwrap();
        std::fs::write(home.join("out/report.txt"), "report").unwrap();
        for folder in [home.clone(), home.join("out")] {
            let f = Folders::new(&[folder], Some(&home));
            let out = f.read(&home.join("out/report.txt"));
            assert_eq!(reason(out), Reason::NotAllowed);
        }
    }

    // An allowed folder moved into the home after the start sends nothing more, even by the name
    // it was allowed under, since the question is asked again of the folder held open each time.
    #[test]
    fn a_folder_moved_into_the_account_home_sends_nothing_more() {
        let (work, home) = holding_the_home();
        let out = work.path().join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("report.txt"), "report").unwrap();
        let f = Folders::new(std::slice::from_ref(&out), Some(&home));
        assert_eq!(f.read(&out.join("report.txt")).unwrap().bytes(), b"report");
        std::fs::rename(&out, home.join("out")).unwrap();
        assert_eq!(reason(f.read(&out.join("report.txt"))), Reason::NotAllowed);
    }

    // Whether an allowed folder is in the home is asked of the folder held open, not of its name:
    // moved after it was opened, the folder keeps its own answer, whatever now has its name.
    #[test]
    fn whether_a_folder_is_in_the_home_follows_the_folder_held_open() {
        let (work, home) = holding_the_home();
        let home_id = id_of_path(&home).unwrap();
        let open = |path: &Path| File::open(path).unwrap();
        let inside = home.join("inside");
        let outside = work.path().join("outside");
        std::fs::create_dir(&inside).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let (was_inside, was_outside) = (open(&inside), open(&outside));
        assert!(lies_in(&open(&home), home_id));
        assert!(lies_in(&was_inside, home_id));
        assert!(!lies_in(&was_outside, home_id));

        // The two swap places: each keeps the answer of where it now is.
        let swap = work.path().join("swap");
        std::fs::rename(&inside, &swap).unwrap();
        std::fs::rename(&outside, &inside).unwrap();
        std::fs::rename(&swap, &outside).unwrap();
        assert!(!lies_in(&was_inside, home_id));
        assert!(lies_in(&was_outside, home_id));
    }

    fn settings(home: &Path, lines: &str) -> Config {
        let owner = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
        Config::parse(&format!(
            "home = {home:?}\nrelays = []\nowner = \"{owner}\"\n{lines}"
        ))
        .unwrap()
    }

    // The settings decide: by default the home is kept apart, from the harness's working folder
    // and from a listed folder alike, and one explicit line lets the owner allow it (D-099).
    #[test]
    fn the_owner_may_allow_files_from_the_account_home_with_one_line() {
        let (work, home) = holding_the_home();
        let keys = home.join("keys.json");
        let pi = format!("[pi]\ncwd = {:?}\n", work.path());
        let listed = format!("files_from = [{home:?}]\n[pi]\ncwd = \"/unused\"\n");
        let allow = "send_files_from_agent_home = true\n";

        let by_default = Folders::from_config(&settings(&home, &pi)).unwrap();
        assert_eq!(reason(by_default.read(&keys)), Reason::NotAllowed);
        assert!(by_default.read(&work.path().join("notes.txt")).is_ok());
        assert!(Folders::from_config(&settings(&home, &listed)).is_err());

        for lines in [format!("{allow}{pi}"), format!("{allow}{listed}")] {
            let allowed = Folders::from_config(&settings(&home, &lines)).unwrap();
            assert_eq!(allowed.read(&keys).unwrap().bytes(), b"keys", "{lines}");
        }
    }

    #[test]
    fn with_no_folder_nothing_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
        let none = Folders::new(&[dir.path().join("missing")], None);
        let out = none.read(&dir.path().join("notes.txt"));
        assert_eq!(reason(out), Reason::NotSupported);
    }

    // No refusal names the path, which may be logged or shown (D-071).
    #[test]
    fn a_refusal_names_no_path() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "key").unwrap();
        let refusal = folders(dir.path())
            .read(&other.path().join("secret.txt"))
            .unwrap_err();
        let detail = refusal.detail.unwrap();
        assert!(
            !detail.contains("secret") && !detail.contains('/'),
            "{detail}"
        );
    }

    #[test]
    fn inbox_stages_with_private_permissions_sanitizes_names_and_cleans_up_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("inbox");
        let staged_path;
        {
            let mut inbox = Inbox::with_limits(root.clone(), None, 1024, 2048);
            let att = inbox
                .stage(
                    &ChatId::from("c-1"),
                    "../../evil/shot.png",
                    "image/png",
                    b"PNGDATA",
                )
                .unwrap();
            assert_eq!(att.name, "../../evil/shot.png");
            assert_eq!(att.media_type, "image/png");
            let folder = root.join(ChatId::from("c-1").key());
            assert_eq!(att.path.parent(), Some(folder.as_path()));
            assert_eq!(std::fs::metadata(&folder).unwrap().mode() & 0o777, 0o700);
            assert!(
                att.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with("-shot.png")
            );
            assert_eq!(std::fs::read(&att.path).unwrap(), b"PNGDATA");
            assert_eq!(std::fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&att.path).unwrap().mode() & 0o777, 0o600);
            staged_path = att.path;
        }
        assert!(!staged_path.exists());
        assert!(!root.exists());
    }

    #[test]
    fn inbox_enforces_size_cap_evicts_oldest_and_clears_per_chat() {
        let dir = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::with_limits(dir.path().join("inbox"), None, 10, 15);
        assert_eq!(
            inbox.stage(
                &ChatId::from("c-1"),
                "big.bin",
                "application/octet-stream",
                &[0u8; 11]
            ),
            Err(StageError::TooLarge)
        );
        let a = inbox
            .stage(&ChatId::from("c-1"), "a.txt", "text/plain", b"12345678")
            .unwrap();
        let b = inbox
            .stage(&ChatId::from("c-2"), "b.txt", "text/plain", b"1234567")
            .unwrap();
        assert!(a.path.exists());
        assert!(b.path.exists());
        // Adding 6 more bytes exceeds 15, so oldest (`a`) is evicted.
        let c = inbox
            .stage(&ChatId::from("c-2"), "c.txt", "text/plain", b"123456")
            .unwrap();
        assert!(!a.path.exists());
        assert!(b.path.exists());
        assert!(c.path.exists());
        // Clearing chat c-2 removes b and c.
        inbox.clear_chat(&ChatId::from("c-2"));
        assert!(!b.path.exists());
        assert!(!c.path.exists());
        // The chats' files were never in one folder, and a chat's folder outlives its files: the
        // same one, as its container has it mounted.
        assert_ne!(a.path.parent(), b.path.parent());
        assert_eq!(b.path.parent(), c.path.parent());
        let folder = b.path.parent().unwrap();
        let before = std::fs::metadata(folder).unwrap().ino();
        inbox
            .stage(&ChatId::from("c-2"), "d.txt", "text/plain", b"1")
            .unwrap();
        assert_eq!(std::fs::metadata(folder).unwrap().ino(), before);
    }

    // A harness that runs as the person could put a link where a chat's folder goes.
    #[test]
    fn inbox_follows_no_link_in_place_of_a_chats_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (root, home) = (dir.path().join("inbox"), dir.path().join("home"));
        let target = dir.path().join("target");
        for folder in [&home, &target] {
            std::fs::create_dir(folder).unwrap();
        }
        let mut inbox = Inbox::with_limits(root.clone(), Some(&home), 1024, 2048);
        let chat = ChatId::from("c-1");
        inbox
            .stage(&ChatId::from("c-2"), "a.txt", "text/plain", b"a")
            .unwrap();
        let link = root.join(chat.key());
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            inbox.stage(&chat, "b.txt", "text/plain", b"b"),
            Err(StageError::Io)
        );
        // The next start takes the link away, and nothing of what it leads to.
        std::fs::write(target.join("kept"), "x").unwrap();
        inbox.purge_stale();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.join("kept").exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn inbox_refuses_to_stage_inside_account_home() {
        let home = tempfile::tempdir().unwrap();
        let mut inbox =
            Inbox::with_limits(home.path().join("inbox"), Some(home.path()), 1024, 2048);
        assert_eq!(
            inbox.stage(&ChatId::from("c-1"), "a.png", "image/png", b"x"),
            Err(StageError::InHome)
        );
        assert!(!home.path().join("inbox").exists());
    }

    #[test]
    fn inbox_for_home_purges_stale_files_from_previous_run() {
        let home = tempfile::tempdir().unwrap();
        let mut first = Inbox::for_home(Some(home.path()));
        let att = first
            .stage(&ChatId::from("c-1"), "leftover.png", "image/png", b"old")
            .unwrap();
        let stale_path = att.path.clone();
        // Simulate a crash by forgetting `first` without running Drop.
        std::mem::forget(first);
        assert!(stale_path.exists());

        let second = Inbox::for_home(Some(home.path()));
        assert!(!stale_path.exists(), "startup must purge stale inbox files");
        let folder = stale_path.parent().unwrap();
        assert!(!folder.exists(), "and the folders they were in");
        let root = folder.parent().unwrap().to_path_buf();
        let ino_before = std::fs::metadata(&root).unwrap().ino();
        drop(second);
        assert!(
            root.exists(),
            "per-account inbox directory stays for container mounts"
        );
        assert_eq!(std::fs::metadata(&root).unwrap().ino(), ino_before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn inbox_refuses_preexisting_symlink_and_tightens_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("inbox-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut inbox = Inbox::with_limits(link, None, 1024, 2048);
        assert_eq!(
            inbox.stage(&ChatId::from("c-1"), "a.png", "image/png", b"x"),
            Err(StageError::Io)
        );

        let loose = dir.path().join("inbox-loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::os::unix::fs::PermissionsExt::from_mode(0o777))
            .unwrap();
        let mut owned = Inbox::with_limits(loose.clone(), None, 1024, 2048);
        owned
            .stage(&ChatId::from("c-1"), "b.png", "image/png", b"y")
            .unwrap();
        assert_eq!(std::fs::metadata(&loose).unwrap().mode() & 0o777, 0o700);
    }
}
