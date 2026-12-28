//! An agent's account home, copied and put back whole: `marmot-agent home copy` and `home restore`, made
//! for the install scripts to run around an update of the core (D-159, D-245).
//!
//! Both hold MDK's own lock on the home, so no core has it open meanwhile. A copy gets its name only
//! once it is checked against the home and on disk. As one is put back, what the home holds makes way
//! only once the whole copy is in the home as well, checked and on disk; from there on it takes only
//! renames, and what made way is deleted last. So a disk without room for the copy leaves the home as it was,
//! and so does being stopped before then. Being stopped later leaves it in parts: no core opens it until the next
//! run has put it together, which does not need the copy. Renames take next to no room, but a folder may have to
//! grow for the names, and a disk that has not even that room stops them too. The home itself and its lock never
//! move, so a core that waits for the lock waits for the right one. Outside of the home, nothing is deleted that
//! the same run did not make.

use crate::socket;
use marmot_app::{AppError, MARMOT_ROOT_RUNTIME_LOCK_FILE, MarmotRootRuntimeLease};
use std::fs::{self, DirBuilder, DirEntry, File, FileTimes, Metadata, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long a core that was stopped has to let go of its home.
pub const WAIT: Duration = Duration::from_secs(60);

/// The folder in a home where a copy is made ready to be put back. It is our name, so what a restore that was
/// stopped left there is nobody else's, and may go. What is in it tells how far that got.
const ASIDE: &str = ".marmot-agent-restore";

/// In [`ASIDE`]: the copy, which is whole once [`OLD`] is there.
const NEW: &str = "new";

/// In [`ASIDE`]: what the home held. It is there from before the first of it moves until the home is whole.
const OLD: &str = "old";

/// In [`ASIDE`]: what [`NEW`] is called once all that the home held has moved. So what the home holds then is of
/// the copy, and this is the rest of it.
const REST: &str = "rest";

/// In [`ASIDE`]: what [`OLD`] is called once the home is whole. All that is left to do is to delete it.
const DONE: &str = "done";

/// What is never copied, and is not touched as a copy is put back: MDK's lock, the folder of the
/// socket, which the core makes again as it starts, and [`ASIDE`].
const NO_PART: [&str; 3] = [MARMOT_ROOT_RUNTIME_LOCK_FILE, socket::FOLDER, ASIDE];

/// What is said of a home that is [`in_parts`], by all that refuse it.
pub const IN_PARTS: &str =
    "is in parts, as a `marmot-agent home restore` was stopped: run that again first";

/// Whether the home may hold parts of both, as a restore was stopped or failed. The next one finishes it.
/// A restore makes only folders, so anything else of their names is an error: a link would lead to what is not ours.
pub fn in_parts(home: &Path) -> io::Result<bool> {
    let aside = &home.join(ASIDE);
    let mut there = false;
    // The last one is what tells.
    for folder in [aside, &aside.join(NEW), &aside.join(REST), &aside.join(OLD)] {
        there = match fs::symlink_metadata(folder) {
            Ok(about) if about.is_dir() => true,
            Ok(_) => {
                let why = format!(
                    "{} is not a folder, so no restore made it: move it away, then run this again",
                    folder.display()
                );
                return Err(io::Error::new(io::ErrorKind::NotADirectory, why));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(at(folder)(e)),
        };
    }
    Ok(there)
}

/// Copies the account home `home` to `to`, which must not be there, once no core has the home open,
/// which it waits for as long as `wait`. The copy is made beside that, under a name of its own
/// ([`partial_beside`]), and renamed once it is whole. One that fails leaves nothing, or the whole copy if that
/// cannot lose its name again. What one that was killed left stays, and is not in the way of the next.
pub fn copy(home: &Path, to: &Path, wait: Duration) -> io::Result<()> {
    let refused = |why: String| Err(io::Error::other(why));
    let shown = home.display();
    // Asked first, as taking the lock makes a home that is not there.
    if !home.is_dir() {
        return refused(format!("{shown} is not a folder"));
    }
    if fs::symlink_metadata(to).is_ok() {
        return refused(format!("{} is there already", to.display()));
    }
    let folder = folder_path(to)?;
    outside(home, folder)?;
    let _lock = hold(home, wait)?;
    if in_parts(home)? {
        return refused(format!("{shown} {IN_PARTS}"));
    }
    let new = &partial_beside(to)?;
    copy_folder(home, new, &NO_PART)?;
    let named = same_mode(home, new).and_then(|()| rename_new(new, to, true).map_err(at(to)));
    let done = named.and_then(|()| {
        sync(folder).map_err(|why| match fs::rename(to, new) {
            // Without its name it may go: with it, a part of it would pass for a whole copy if this were stopped.
            Ok(()) => why,
            Err(e) => io::Error::other(format!(
                "{why}; the copy, which is whole, stays as {}: {e}",
                to.display()
            )),
        })
    });
    if done.is_err() {
        let _ = remove(new);
    }
    done
}

/// Puts `copy`, which [`copy()`] made of the account home `home`, in place of what the home holds now, once
/// no core has the home open, which it waits for as long as `wait`. A home that is gone is made, and one that
/// is in parts is first put together from what is in it. One that differs from the copy only in times, or in the
/// set-user-ID, set-group-ID and sticky bits, is left as it is: what reads the times only clears old logs and files
/// that were left behind. If this fails, the home is whole, as it was before or as the copy, unless it is
/// [`in_parts`].
pub fn restore(copy: &Path, home: &Path, wait: Duration) -> io::Result<()> {
    // Looked for first, as a link in the home may lead there, and that goes with the rest.
    let found = outside(home, copy);
    if found.is_err() && !in_parts(home)? {
        return found.map(drop);
    }
    // Nor can the home be in the copy, as it would be copied into itself. If it is gone, what is there of its path
    // says where it would be.
    let path = std::path::absolute(home)?;
    let above = path
        .ancestors()
        .find_map(|folder| folder.canonicalize().ok());
    if let (Ok(copy), Some(above)) = (&found, above)
        && above.starts_with(copy)
    {
        let why = format!("the account home {} is in its own copy", home.display());
        return Err(io::Error::other(why));
    }
    // The lock makes a home that is gone, and the folders above it, but puts none of their names on disk.
    let gone = home
        .ancestors()
        .take_while(|folder| !folder.exists())
        .count();
    let _lock = hold(home, wait)?;
    for above in home.ancestors().skip(1).take(gone) {
        sync(above)?;
    }
    let aside = &home.join(ASIDE);
    // Before anything about the copy: it may be gone, or its link be back only then.
    if in_parts(home)? {
        swap(home)?;
        let _ = remove(aside);
    }
    let copy = &found.or_else(|_| outside(home, copy))?;
    // As it is still, if no core has opened it since: then no room is needed on a disk that may be full.
    if check(home, copy, &NO_PART).is_err() {
        let staged = remove(aside)
            .and_then(|()| private_folder(aside))
            .and_then(|()| sync(home))
            .and_then(|()| copy_folder(copy, &aside.join(NEW), &NO_PART))
            .and_then(|_| sync(aside))
            // The last step, as from then on nothing in there may go before the home is whole.
            .and_then(|()| private_folder(&aside.join(OLD)));
        if staged.is_err() {
            let _ = remove(aside);
        }
        staged?;
        swap(home)?;
    }
    // Both, whatever comes of the first: the home is whole.
    remove(aside).and(same_mode(copy, home))
}

/// Puts the copy in [`ASIDE`] in place of what the home holds, or goes on with that from where it was stopped. Until
/// the home is whole, each step is on disk before the next one begins, as not every file system keeps the renames in
/// different folders in their order when the power goes.
fn swap(home: &Path) -> io::Result<()> {
    let aside = &home.join(ASIDE);
    let [new, old, rest, done] = &[NEW, OLD, REST, DONE].map(|name| aside.join(name));
    if new.try_exists().map_err(at(new))? {
        sync(aside)?;
        move_all(home, old, &NO_PART)?;
        sync(home)?;
        fs::rename(new, rest).map_err(at(new))?;
    }
    sync(aside)?;
    move_all(rest, home, &[])?;
    sync(home)?;
    // In this one step the home becomes whole.
    fs::rename(old, done).map_err(at(old))
}

/// Renames what the folder `from` holds, but for the names in `without`, into the folder `to`. If the name is
/// taken there, something wrote to a home in parts, and what this moves takes its place.
fn move_all(from: &Path, to: &Path, without: &[&str]) -> io::Result<()> {
    for entry in entries(from, without)? {
        let (path, target) = (&entry.path(), &to.join(entry.file_name()));
        let about = entry.metadata().map_err(at(path))?;
        remove(target)?;
        // Only who may write to a folder can move it to another one, so its owner may until it is there. If this
        // is stopped in between, the next restore sees that its mode is not the copy's.
        let shut = about.is_dir() && about.permissions().mode() & 0o200 == 0;
        if shut {
            fs::set_permissions(path, Permissions::from_mode(0o700)).map_err(at(path))?;
        }
        fs::rename(path, target).map_err(at(path))?;
        if shut {
            let folder = File::open(target).and_then(|folder| finish(&folder, &about));
            folder.map_err(at(target))?;
        }
    }
    Ok(())
}

/// Where `path` really is, as it may be named through a link. It must be outside of the home: a copy in there would
/// be copied, or removed, with the rest.
fn outside(home: &Path, path: &Path) -> io::Result<PathBuf> {
    let found = path.canonicalize().map_err(at(path))?;
    match home.canonicalize() {
        // A home that is gone holds nothing.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(found),
        Err(e) => Err(at(home)(e)),
        Ok(home) if found.starts_with(&home) => Err(io::Error::other(format!(
            "a copy cannot be in the account home {} itself",
            home.display()
        ))),
        Ok(_) => Ok(found),
    }
}

/// Takes MDK's lock on `home`, which a core holds for as long as it has the home open, as MDK takes it,
/// within `wait`.
fn hold(home: &Path, wait: Duration) -> io::Result<MarmotRootRuntimeLease> {
    let refused = |why: String| Err(io::Error::other(why));
    let (shown, until) = (home.display(), Instant::now() + wait);
    loop {
        match MarmotRootRuntimeLease::try_acquire(home) {
            Ok(lock) => return Ok(lock),
            Err(AppError::RuntimeBusy) if Instant::now() < until => {
                sleep(Duration::from_millis(100));
            }
            Err(AppError::RuntimeBusy) => {
                return refused(format!(
                    "something still holds the account home {shown} open: stop it, then run this again"
                ));
            }
            Err(why) => return refused(format!("the lock of the account home {shown}: {why}")),
        }
    }
}

/// What a copy holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// Files copied and checked.
    pub files: u64,
    /// Their bytes.
    pub bytes: u64,
    /// Links copied as links.
    pub links: u64,
    /// Sockets and other special files left out, which are a running program's, not state.
    pub left_out: u64,
}

/// Copies what the folder `from` holds, but for the names in `without`, to a new folder `to`, which only its
/// owner can open. Every file and folder in it keeps its mode and times, and a link is copied as a link,
/// never followed. The copy is checked byte for byte, and on disk when this returns; one that fails is
/// removed.
pub(crate) fn copy_folder(from: &Path, to: &Path, without: &[&str]) -> io::Result<Copied> {
    private_folder(to)?;
    let mut copied = Copied::default();
    let made = fill(from, to, without, &mut copied).and_then(|()| {
        sync(to)?;
        if check(from, to, without)? == copied {
            Ok(copied)
        } else {
            Err(differs(from, "what it holds"))
        }
    });
    if made.is_err() {
        let _ = remove(to);
    }
    made
}

fn fill(from: &Path, to: &Path, without: &[&str], copied: &mut Copied) -> io::Result<()> {
    for entry in entries(from, without)? {
        copy_entry(&entry, &to.join(entry.file_name()), copied)?;
    }
    Ok(())
}

fn copy_entry(entry: &DirEntry, target: &Path, copied: &mut Copied) -> io::Result<()> {
    let source = &entry.path();
    let about = entry.metadata().map_err(at(source))?;
    if about.is_symlink() {
        let leads_to = fs::read_link(source).map_err(at(source))?;
        symlink(leads_to, target).map_err(at(target))?;
        copied.links += 1;
    } else if about.is_dir() {
        private_folder(target)?;
        fill(source, target, &[], copied)?;
        let folder = File::open(target).and_then(|folder| finish(&folder, &about));
        folder.map_err(at(target))?;
    } else if about.is_file() {
        let mut from = File::open(source).map_err(at(source))?;
        let mut new = OpenOptions::new();
        let made =
            (new.write(true).create_new(true).mode(0o600).open(target)).and_then(|mut to| {
                let bytes = io::copy(&mut from, &mut to)?;
                finish(&to, &about)?;
                Ok(bytes)
            });
        copied.bytes += made.map_err(at(target))?;
        copied.files += 1;
    } else {
        copied.left_out += 1;
    }
    Ok(())
}

/// Gives a copy the times and the mode of what it was made from, and puts it on disk.
fn finish(copy: &File, from: &Metadata) -> io::Result<()> {
    let times = FileTimes::new().set_accessed(from.accessed()?);
    copy.set_times(times.set_modified(from.modified()?))?;
    copy.set_permissions(from.permissions())?;
    copy.sync_all()
}

/// Walks a folder and a copy of it side by side, and gives what the copy holds when both hold the same:
/// every file, link and folder of one in the other, with the same bytes and the same permission bits.
pub(crate) fn check(from: &Path, copy: &Path, without: &[&str]) -> io::Result<Copied> {
    let mut seen = Copied::default();
    check_folder(from, copy, without, &mut seen)?;
    Ok(seen)
}

fn differs(path: &Path, what: &str) -> io::Error {
    io::Error::other(format!("the copy differs from {}: {what}", path.display()))
}

fn check_folder(from: &Path, copy: &Path, without: &[&str], seen: &mut Copied) -> io::Result<()> {
    // What the copy should hold, everything but special files, against what it holds: both in
    // name order, so one pass finds an entry missing or added.
    let mut kept = Vec::new();
    for entry in entries(from, without)? {
        let about = entry.metadata().map_err(at(&entry.path()))?;
        if about.is_symlink() || about.is_dir() || about.is_file() {
            kept.push((entry, about));
        } else {
            seen.left_out += 1;
        }
    }
    let copies = entries(copy, &[])?;
    let same = |((a, _), b): (&(DirEntry, Metadata), &DirEntry)| a.file_name() == b.file_name();
    if kept.len() != copies.len() || !kept.iter().zip(&copies).all(same) {
        return Err(differs(from, "an entry missing, or one added"));
    }
    for ((entry, about), copied) in kept.iter().zip(&copies) {
        let (source, target) = (&entry.path(), &copied.path());
        let copied = copied.metadata().map_err(at(target))?;
        if about.file_type() != copied.file_type() {
            return Err(differs(source, "what kind it is"));
        }
        if about.is_symlink() {
            if fs::read_link(source)? != fs::read_link(target)? {
                return Err(differs(source, "where it leads"));
            }
            seen.links += 1;
            continue;
        }
        let mode = |about: &Metadata| about.permissions().mode() & 0o777;
        if mode(about) != mode(&copied) {
            return Err(differs(source, "its mode"));
        }
        if about.is_dir() {
            check_folder(source, target, &[], seen)?;
        } else {
            seen.bytes += same_bytes(source, target).map_err(at(source))?;
            seen.files += 1;
        }
    }
    Ok(())
}

/// Compares two files byte for byte, and gives their length.
fn same_bytes(source: &Path, target: &Path) -> io::Result<u64> {
    let mut a = File::open(source)?;
    let mut b = File::open(target)?;
    let mut left = vec![0u8; 64 * 1024];
    let mut right = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = read_full(&mut a, &mut left)?;
        let m = read_full(&mut b, &mut right)?;
        if n != m || left[..n] != right[..m] {
            return Err(differs(source, "its contents"));
        }
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
    }
}

fn read_full(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// What a folder holds, but for the names in `without`, in name order.
pub(crate) fn entries(folder: &Path, without: &[&str]) -> io::Result<Vec<DirEntry>> {
    let mut entries = fs::read_dir(folder)
        .and_then(|all| all.collect::<io::Result<Vec<_>>>())
        .map_err(at(folder))?;
    entries.retain(|entry| !without.iter().any(|name| entry.file_name() == *name));
    entries.sort_by_key(|entry| entry.file_name());
    Ok(entries)
}

/// Makes a folder that only its owner can open.
fn private_folder(folder: &Path) -> io::Result<()> {
    (DirBuilder::new().mode(0o700).create(folder)).map_err(at(folder))
}

/// Gives the folder `to` the mode of the folder `from`, and puts it on disk.
fn same_mode(from: &Path, to: &Path) -> io::Result<()> {
    let about = fs::metadata(from).map_err(at(from))?;
    fs::set_permissions(to, about.permissions()).map_err(at(to))?;
    sync(to)
}

/// Removes a file, a link or a folder with all it holds, if it is there.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let removed = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(about) if about.is_dir() => {
            open_up(path);
            fs::remove_dir_all(path)
        }
        _ => fs::remove_file(path),
    };
    removed.map_err(at(path))
}

/// Lets its owner into a folder and into every folder in it, without which nothing can be removed from them.
/// Where that fails, the removal says why.
fn open_up(folder: &Path) {
    let _ = fs::set_permissions(folder, Permissions::from_mode(0o700));
    for entry in entries(folder, &[]).into_iter().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            open_up(&entry.path());
        }
    }
}

/// What a partial copy of `to` is called: hidden, beside it, and unique to this run, so one an
/// earlier run left never stands in the way.
pub(crate) fn partial_beside(to: &Path) -> io::Result<PathBuf> {
    let name = to
        .file_name()
        .ok_or_else(|| io::Error::other("the path has no name"))?
        .to_string_lossy();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    Ok(to.with_file_name(format!(".{name}.partial-{}-{nanos}", std::process::id())))
}

/// The folder `path` is in; `.` for a bare name.
pub(crate) fn folder_path(path: &Path) -> io::Result<&Path> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        Some(_) => Ok(Path::new(".")),
        None => Err(io::Error::other("the path has no folder")),
    }
}

/// Renames `from`, a folder when `folder` is set and a file otherwise, to `to`, failing if `to`
/// is there.
pub(crate) fn rename_new(from: &Path, to: &Path, folder: bool) -> io::Result<()> {
    // rustix exposes `renameat_with` on Linux, Android, Apple systems and Redox. On other
    // Unix systems use the same fallback as a file system that cannot refuse to replace.
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox"
    ))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(()),
            // A file system, or a system, that cannot refuse to replace. A Mac says NOTSUP.
            Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP].contains(&e) => {
                rename_new_fallback(from, to, folder)
            }
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "redox"
    )))]
    {
        rename_new_fallback(from, to, folder)
    }
}

/// Where renaming cannot refuse to replace: looking first and then renaming would replace what
/// appeared in between. For a folder that can only be an empty folder, so it is renamed all the
/// same. A file is put in place by a link, which is made only where nothing is.
fn rename_new_fallback(from: &Path, to: &Path, folder: bool) -> io::Result<()> {
    if folder {
        return fs::rename(from, to);
    }
    fs::hard_link(from, to)?;
    // In place already; a partial name left behind is only untidy.
    let _ = fs::remove_file(from);
    Ok(())
}

/// Puts the names in a folder on disk.
fn sync(folder: &Path) -> io::Result<()> {
    (File::open(folder).and_then(|open| open.sync_all())).map_err(at(folder))
}

/// Says what an error of the system was about, as the system does not. One that already says so,
/// from further in, stays as it is.
pub(crate) fn at(path: &Path) -> impl Fn(io::Error) -> io::Error {
    move |e| match e.raw_os_error() {
        Some(_) => io::Error::new(e.kind(), format!("{}: {e}", path.display())),
        None => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy that does not hold what the folder holds is not kept, as when a file changes while it is
    /// copied. Linux has a folder in which one, `uuid`, says something else each time it is read.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_of_a_file_that_changes_meanwhile_is_not_kept() {
        let root = tempfile::tempdir().unwrap();
        let to = root.path().join("copy");
        let why = copy_folder(Path::new("/proc/sys/kernel/random"), &to, &[]).unwrap_err();
        assert!(why.to_string().contains("uuid: its contents"), "{why}");
        assert!(!to.exists());
    }

    /// By this a copy counts, and a home is put back or left alone.
    #[test]
    fn every_difference_between_a_home_and_its_copy_is_seen() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(home.join("folder")).unwrap();
        fs::write(home.join("folder/file"), "a").unwrap();
        symlink("folder", home.join("link")).unwrap();
        let mode = |path: &Path| fs::set_permissions(path, PermissionsExt::from_mode(0o700));
        let again = |path: &Path| fs::remove_file(path).and_then(|()| symlink("another", path));
        type Change<'a> = &'a dyn Fn(&Path) -> io::Result<()>;
        let changes: [(&str, &str, Change<'_>); 6] = [
            ("folder/file", "an entry missing", &|path| {
                fs::remove_file(path)
            }),
            ("folder/new", "or one added", &|path| fs::write(path, "")),
            ("folder/file", "what kind it is", &again),
            ("folder/file", "its mode", &mode),
            ("folder/file", "its contents", &|path| fs::write(path, "b")),
            ("link", "where it leads", &again),
        ];
        for (n, (name, what, change)) in changes.iter().enumerate() {
            let copy = root.path().join(n.to_string());
            copy_folder(&home, &copy, &[]).unwrap();
            change(&copy.join(name)).unwrap();
            let why = check(&home, &copy, &[]).unwrap_err().to_string();
            assert!(why.contains(what), "{why}");
        }
    }

    /// While a core has the home open, it is neither copied nor changed.
    #[test]
    fn a_home_that_is_open_is_neither_copied_nor_put_back() {
        let root = tempfile::tempdir().unwrap();
        let [home, to] = ["home", "copy"].map(|name| root.path().join(name));
        let held = MarmotRootRuntimeLease::try_acquire(&home).unwrap();
        fs::write(home.join("state"), "newer").unwrap();
        let still_held = |refused: io::Error| refused.to_string().contains("still holds");
        assert!(still_held(copy(&home, &to, Duration::ZERO).unwrap_err()));
        assert!(!to.exists());

        fs::create_dir(&to).unwrap();
        fs::write(to.join("state"), "older").unwrap();
        assert!(still_held(restore(&to, &home, Duration::ZERO).unwrap_err()));
        assert_eq!(fs::read(home.join("state")).unwrap(), b"newer");

        // Waited for: the core lets go of its home a moment after it was asked to stop.
        let letting_go = std::thread::spawn(move || {
            sleep(Duration::from_millis(300));
            drop(held);
        });
        restore(&to, &home, WAIT).unwrap();
        letting_go.join().unwrap();
        assert_eq!(fs::read(home.join("state")).unwrap(), b"older");
    }

    /// Where renaming cannot refuse to replace, nothing already there is lost: a file goes in by a
    /// link, which fails on anything there, and a folder by a rename, which fails on anything but
    /// an empty folder.
    #[test]
    fn without_a_safe_rename_nothing_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("partial"), root.path().join("final"));
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"there first").unwrap();
        let err = rename_new_fallback(&from, &to, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"there first");
        fs::remove_file(&to).unwrap();
        rename_new_fallback(&from, &to, false).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
        assert!(!from.exists());

        let (from, to) = (root.path().join("dir.partial"), root.path().join("dir"));
        fs::create_dir(&from).unwrap();
        fs::write(from.join("file"), b"new").unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(to.join("file"), b"there first").unwrap();
        let err = rename_new_fallback(&from, &to, true).unwrap_err();
        // File systems differ in which of the two they say.
        use io::ErrorKind::{AlreadyExists, DirectoryNotEmpty};
        assert!(matches!(err.kind(), AlreadyExists | DirectoryNotEmpty));
        assert_eq!(fs::read(to.join("file")).unwrap(), b"there first");
        fs::remove_dir_all(&to).unwrap();
        rename_new_fallback(&from, &to, true).unwrap();
        assert_eq!(fs::read(to.join("file")).unwrap(), b"new");
        assert!(!from.exists());
    }

    /// Not even of an empty folder, which a plain rename replaces, and which can appear long after the name was
    /// found to be free.
    #[test]
    fn a_copy_takes_the_place_of_nothing_that_appears_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let [home, to] = ["home", "copy"].map(|name| root.path().join(name));
        let held = MarmotRootRuntimeLease::try_acquire(&home).unwrap();
        let appears = to.clone();
        let another = std::thread::spawn(move || {
            sleep(Duration::from_millis(300));
            fs::create_dir(appears).unwrap();
            drop(held);
        });
        copy(&home, &to, WAIT).unwrap_err();
        another.join().unwrap();
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    /// A link in the home may lead to the copy. It goes with the rest as the copy is put back, and here a file of
    /// the same name takes its place.
    #[test]
    fn a_copy_is_put_back_that_a_link_in_the_home_leads_to() {
        let root = tempfile::tempdir().unwrap();
        let [home, to] = ["home", "copy"].map(|name| root.path().join(name));
        let named = home.join("saved");
        fs::create_dir(&home).unwrap();
        fs::write(&named, "older").unwrap();
        let mode = || fs::metadata(&home).unwrap().permissions().mode();
        let before = mode();
        copy(&home, &to, Duration::ZERO).unwrap();
        fs::remove_file(&named).unwrap();
        symlink(&to, &named).unwrap();
        restore(&named, &home, Duration::ZERO).unwrap();
        assert_eq!(mode(), before);
        assert_eq!(fs::read(&named).unwrap(), b"older");
    }

    /// Wherever a restore was stopped after it had begun to move things, the next one goes on from there. It does
    /// not need the copy for that, which is gone here.
    #[test]
    fn a_restore_goes_on_from_where_one_was_stopped() {
        // The home held the files a and b, and the copy A and C.
        for at_first in [
            ("ab", "", NEW, "AC"),
            ("b", "a", NEW, "AC"),
            ("", "ab", NEW, "AC"),
            ("", "ab", REST, "AC"),
            ("A", "ab", REST, "C"),
            ("AC", "ab", REST, ""),
        ] {
            let (in_home, in_old, name, in_it) = at_first;
            let root = tempfile::tempdir().unwrap();
            let [home, copy] = ["home", "copy"].map(|name| root.path().join(name));
            let aside = home.join(ASIDE);
            let folders = [
                (home.clone(), in_home),
                (aside.join(OLD), in_old),
                (aside.join(name), in_it),
            ];
            for (folder, files) in folders {
                fs::create_dir_all(&folder).unwrap();
                for file in files.chars() {
                    fs::write(
                        folder.join(file.to_lowercase().to_string()),
                        file.to_string(),
                    )
                    .unwrap();
                }
            }
            restore(&copy, &home, Duration::ZERO).unwrap_err();
            let found = entries(&home, &NO_PART).unwrap();
            let found = found
                .iter()
                .map(|file| fs::read_to_string(file.path()).unwrap());
            assert_eq!(found.collect::<String>(), "AC", "{at_first:?}");
            assert!(!aside.exists(), "{at_first:?}");
        }
    }

    /// What the copy took the place of is deleted last, and a restore may be stopped before that. It never comes
    /// back: not if the next one takes the home for one in parts, nor if it cannot tell.
    #[test]
    fn what_a_restore_replaced_never_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let [home, copy] = ["home", "copy"].map(|name| root.path().join(name));
        let aside = home.join(ASIDE);
        for (folder, state) in [
            (&home, "newer"),
            (&copy, "older"),
            (&aside.join(NEW), "older"),
        ] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("state"), state).unwrap();
        }
        fs::create_dir(aside.join(OLD)).unwrap();
        swap(&home).unwrap();
        let state = || fs::read_to_string(home.join("state")).unwrap();

        swap(&home).unwrap_err();
        assert_eq!(state(), "older");

        fs::set_permissions(&aside, Permissions::from_mode(0o000)).unwrap();
        // Nothing is hidden from root.
        let hidden = fs::read_dir(&aside).is_err();
        assert_eq!(restore(&copy, &home, Duration::ZERO).is_err(), hidden);
        assert_eq!(state(), "older");

        let _ = fs::set_permissions(&aside, Permissions::from_mode(0o700));
        restore(&copy, &home, Duration::ZERO).unwrap();
        assert_eq!(state(), "older");
        assert!(!aside.exists());
    }

    /// A home that is named by way of what is in it would lose its name as that moves. MDK's lock refuses it before.
    #[test]
    fn a_home_named_by_way_of_itself_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let [home, copy] = ["home", "copy"].map(|name| root.path().join(name));
        fs::create_dir_all(home.join("folder")).unwrap();
        fs::create_dir(&copy).unwrap();
        symlink(&home, home.join("link")).unwrap();
        for named in ["folder/..", "link"].map(|name| home.join(name)) {
            restore(&copy, &named, Duration::ZERO).unwrap_err();
            assert!(home.join("folder").exists());
        }
    }

    /// A copy is of another folder, whatever it is called: one in the home would be copied into itself, or
    /// removed with the rest.
    #[test]
    fn a_copy_in_the_home_itself_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let [home, link] = ["home", "link"].map(|name| root.path().join(name));
        fs::create_dir_all(home.join("copy")).unwrap();
        symlink(&home, &link).unwrap();
        for named in [&home, &link, &link.join("copy/..")] {
            for refused in [
                copy(&home, &named.join("another"), Duration::ZERO),
                restore(&named.join("copy"), &home, Duration::ZERO),
            ] {
                let why = refused.unwrap_err().to_string();
                assert!(why.contains("cannot be in the account home"), "{why}");
            }
        }
        assert!(home.join("copy").exists());

        // Nor is a home made for a copy that is not there.
        let [nowhere, gone] = ["nowhere", "gone"].map(|name| root.path().join(name));
        restore(&nowhere, &gone, Duration::ZERO).unwrap_err();
        assert!(!gone.exists());
    }
}
