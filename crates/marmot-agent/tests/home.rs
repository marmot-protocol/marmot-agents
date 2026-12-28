//! `marmot-agent home copy` and `home restore`, which are made for the install scripts (D-245): the home as
//! it is afterwards, and what the exit status says of it.

use marmot_agent::config::Config;
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

/// The longest path that the system takes.
const LONGEST: usize = if cfg!(target_os = "linux") {
    4095
} else {
    1023
};

fn marmot_agent(args: &[&str], paths: &[&Path]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .args(args)
        .args(paths)
        .output()
        .unwrap()
}

/// Everything in a folder, by its path there: its kind and mode, when it was changed, and what it holds or
/// where it leads.
fn listing(folder: &Path) -> BTreeMap<PathBuf, (u32, Option<SystemTime>, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let (path, about) = {
                let entry = entry.unwrap();
                (entry.path(), entry.metadata().unwrap())
            };
            let (changed, holds) = if about.is_symlink() {
                let leads_to = fs::read_link(&path).unwrap();
                (None, leads_to.as_os_str().as_bytes().to_vec())
            } else if about.is_dir() {
                folders.push(path.clone());
                (about.modified().ok(), Vec::new())
            } else {
                (about.modified().ok(), fs::read(&path).unwrap())
            };
            let name = path.strip_prefix(folder).unwrap().to_owned();
            found.insert(name, (about.mode(), changed, holds));
        }
    }
    found
}

/// What is no part of a home's copy: MDK's lock and the socket's folder.
fn is_part(path: &Path) -> bool {
    !path.starts_with(".marmot-runtime.lock") && !path.starts_with("socket")
}

/// A folder for one test, which goes with it, and so do the folders in it that nobody may write to.
struct Root(tempfile::TempDir);

impl Root {
    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let mut open_up = Command::new("chmod");
        let _ = open_up.args(["-R", "u+rwX"]).arg(self.path()).status();
    }
}

/// An account home that a core has used, in a folder of its own, with a day-old file of each kind of mode.
/// One of its folders is shut: nobody may write to it, so as it is it can neither be moved to another folder
/// nor be emptied.
fn a_home() -> (Root, PathBuf) {
    // By its own path: a link on the way to it, as on a Mac, makes the longest path too long.
    let temporary = std::env::temp_dir().canonicalize().unwrap();
    let root = Root(tempfile::tempdir_in(temporary).unwrap());
    let home = root.path().join("home");
    let store = home.join("accounts/agent");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(home.join("a shut one/deeper")).unwrap();
    fs::create_dir(home.join("socket")).unwrap();
    fs::create_dir(home.join("empty")).unwrap();
    symlink("accounts/agent", home.join("link")).unwrap();
    let yesterday = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    for (name, mode) in [
        ("accounts/agent/session.sqlite", 0o600),
        ("accounts/agent/session.sqlite-wal", 0o600),
        (".hidden", 0o644),
        ("a name\nof two lines", 0o600),
        ("a shut one/deeper/file", 0o400),
        ("run", 0o755),
        ("socket/marmot-agent.sock", 0o600),
        (".marmot-runtime.lock", 0o600),
    ] {
        let file = fs::File::create(home.join(name)).unwrap();
        fs::write(home.join(name), format!("older {name}")).unwrap();
        file.set_modified(yesterday).unwrap();
        file.set_permissions(Permissions::from_mode(mode)).unwrap();
    }
    for (name, mode) in [
        ("accounts/agent", 0o700),
        ("accounts", 0o700),
        ("a shut one/deeper", 0o500),
        ("a shut one", 0o500),
        ("empty", 0o750),
    ] {
        let folder = fs::File::open(home.join(name)).unwrap();
        folder.set_modified(yesterday).unwrap();
        folder
            .set_permissions(Permissions::from_mode(mode))
            .unwrap();
    }
    fs::set_permissions(&home, Permissions::from_mode(0o700)).unwrap();
    (root, home)
}

/// Whether permissions stop this user. They do not stop root, for whom these failures cannot be made.
fn permissions_hold(folder: &Path) -> bool {
    let locked = folder.join("locked");
    fs::write(&locked, "").unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let hold = fs::File::open(&locked).is_err();
    fs::remove_file(&locked).unwrap();
    hold
}

/// The home as it was when it was copied, whatever a newer core made of it: each file with its mode and
/// times. The home itself, MDK's lock and the socket's folder are the very same all the time, so what
/// waits for that lock waits for the right file.
#[test]
fn a_home_is_put_back_as_it_was_when_it_was_copied() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    let before = listing(&home);
    let same = [
        ".",
        ".marmot-runtime.lock",
        "socket",
        "socket/marmot-agent.sock",
    ];
    let inodes = || same.map(|name| fs::metadata(home.join(name)).unwrap().ino());
    let inodes_before = inodes();

    // As a shell completes the name of a folder, with a slash after it.
    let copied = marmot_agent(&["home", "copy"], &[&home, &copy.join("")]);
    assert!(copied.status.success(), "{copied:?}");
    let mut expected = before.clone();
    expected.retain(|path, _| is_part(path));
    assert_eq!(listing(&copy), expected);
    assert_eq!(listing(&home), before);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);

    // A newer core: files changed, gone and new, a folder that is a file now, another that is shut, and other
    // modes.
    let store = home.join("accounts/agent");
    fs::write(store.join("session.sqlite"), "newer").unwrap();
    fs::remove_file(store.join("session.sqlite-wal")).unwrap();
    fs::write(store.join("session.sqlite-shm"), "newer").unwrap();
    fs::remove_dir(home.join("empty")).unwrap();
    fs::write(home.join("empty"), "newer").unwrap();
    fs::create_dir_all(home.join("another/one")).unwrap();
    fs::set_permissions(home.join("another"), Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(home.join("run"), Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&home, Permissions::from_mode(0o750)).unwrap();

    let restored = marmot_agent(&["home", "restore"], &[&copy, &home]);
    assert!(restored.status.success(), "{restored:?}");
    let ours = |mut all: BTreeMap<PathBuf, _>| {
        all.retain(|path, _| is_part(path));
        all
    };
    assert_eq!(ours(listing(&home)), expected);
    assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, 0o700);
    assert_eq!(inodes(), inodes_before);
    assert_eq!(listing(&copy), expected, "the copy is there still");

    fs::rename(&home, root.path().join("gone")).unwrap();
    let made_again = marmot_agent(&["home", "restore"], &[&copy, &home]);
    assert!(made_again.status.success(), "{made_again:?}");
    assert_eq!(ours(listing(&home)), expected);
}

/// A home that no core has opened since is left alone, which a full disk does not stop: the files are the
/// same ones, not copies of them. Another time on one of them does not count as a change.
#[test]
fn a_home_that_is_as_it_was_copied_is_not_written_again() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    assert!(
        marmot_agent(&["home", "copy"], &[&home, &copy])
            .status
            .success()
    );
    let store = home.join("accounts/agent/session.sqlite");
    let touched = fs::File::open(&store).unwrap();
    touched.set_modified(SystemTime::now()).unwrap();
    let (before, inode) = (listing(&home), fs::metadata(&store).unwrap().ino());
    assert!(
        marmot_agent(&["home", "restore"], &[&copy, &home])
            .status
            .success()
    );
    assert_eq!(fs::metadata(&store).unwrap().ino(), inode);
    assert_eq!(listing(&home), before);
}

/// A copy that cannot be made leaves nothing of it behind, and never takes the place of another folder, not
/// even of an empty one.
#[test]
fn a_copy_that_fails_leaves_nothing() {
    let (root, home) = a_home();
    let [there, empty] = ["there", "empty"].map(|name| root.path().join(name));
    fs::create_dir(&there).unwrap();
    fs::write(there.join("a file"), "of another").unwrap();
    fs::create_dir(&empty).unwrap();
    for taken in [&there, &empty] {
        let refused = marmot_agent(&["home", "copy"], &[&home, taken]);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        // Before it copies anything.
        assert!(String::from_utf8_lossy(&refused.stderr).contains("is there already"));
    }
    assert_eq!(fs::read(there.join("a file")).unwrap(), b"of another");
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);

    if permissions_hold(root.path()) {
        fs::set_permissions(home.join("run"), Permissions::from_mode(0o000)).unwrap();
        let failed = marmot_agent(&["home", "copy"], &[&home, &root.path().join("copy")]);
        assert_eq!(failed.status.code(), Some(1), "{failed:?}");
        assert!(String::from_utf8_lossy(&failed.stderr).contains("home/run: Permission denied"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
    }
}

/// Nor does one stay whose name cannot be put on disk, here as its folder cannot be opened for that. It loses that
/// name before any of it goes, as it would pass for a whole one if this were stopped in between.
#[test]
fn a_copy_loses_its_name_before_it_is_deleted() {
    let (root, home) = a_home();
    if !permissions_hold(root.path()) {
        return;
    }
    // So many that a part of them can be seen, unless the core is faster.
    for n in 0..2000 {
        symlink("run", home.join(n.to_string())).unwrap();
    }
    let whole = fs::read_dir(&home).unwrap().count() - [".marmot-runtime.lock", "socket"].len();
    let folder = root.path().join("folder");
    let copy = folder.join("copy");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, Permissions::from_mode(0o300)).unwrap();
    let mut copying = Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .args(["home", "copy"])
        .args([&home, &copy])
        .spawn()
        .unwrap();
    let mut a_part_had_it = false;
    while copying.try_wait().unwrap().is_none() {
        let a_part = fs::read_dir(&copy).is_ok_and(|held| held.count() < whole);
        a_part_had_it |= a_part && copy.exists();
    }
    assert!(!a_part_had_it);
    assert_eq!(copying.wait().unwrap().code(), Some(1));
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// A copy deletes nothing that it did not make, whatever that is called: here the home, and a folder of
/// somebody else's, have names like those of a copy that is not whole yet.
#[test]
fn a_copy_leaves_what_is_beside_it_alone() {
    let (root, was) = a_home();
    let copies = ["copy", "another"].map(|name| root.path().join(name));
    let [home, theirs] =
        ["copy", "another"].map(|name| root.path().join(format!("{name}.marmot-agent-partial")));
    fs::rename(was, &home).unwrap();
    fs::create_dir(&theirs).unwrap();
    fs::write(theirs.join("a file"), "of another").unwrap();
    let before = [&home, &theirs].map(|folder| listing(folder));
    for copy in &copies {
        let copied = marmot_agent(&["home", "copy"], &[&home, copy]);
        assert!(copied.status.success(), "{copied:?}");
        assert_eq!([&home, &theirs].map(|folder| listing(folder)), before);
        assert!(copy.join("accounts/agent/session.sqlite").exists());
    }
}

/// What a copy left that was killed does not stop the next, which leaves it alone.
#[test]
fn a_copy_that_was_killed_does_not_stop_the_next() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    // Copied last, and slowly enough to be killed meanwhile, unless the core is faster.
    let last = fs::File::create(home.join("z")).unwrap();
    last.set_len(64 << 20).unwrap();
    let part = || {
        let mut beside = fs::read_dir(root.path()).unwrap().map(|one| one.unwrap());
        beside.find(|one| ![&home, &copy].contains(&&one.path()))
    };
    let begun = || copy.exists() || part().is_some_and(|part| part.path().join("z").exists());
    let mut copying = Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
        .args(["home", "copy"])
        .args([&home, &copy])
        .spawn()
        .unwrap();
    while !begun() && copying.try_wait().unwrap().is_none() {}
    copying.kill().unwrap();
    copying.wait().unwrap();
    if let Some(left) = part() {
        let before = listing(&left.path());
        let next = marmot_agent(&["home", "copy"], &[&home, &copy]);
        assert!(next.status.success(), "{next:?}");
        assert!(listing(&left.path()) == before);
    }
    let mut expected = listing(&home);
    expected.retain(|path, _| is_part(path));
    assert!(listing(&copy) == expected);
}

/// Until the whole copy is in the home, nothing the home holds goes: a restore that cannot read all of it
/// ends with 1, by which an installer knows that the agent may be started.
#[test]
fn a_restore_that_cannot_have_the_whole_copy_changes_nothing() {
    let (root, home) = a_home();
    if !permissions_hold(root.path()) {
        return;
    }
    let copy = root.path().join("copy");
    assert!(
        marmot_agent(&["home", "copy"], &[&home, &copy])
            .status
            .success()
    );
    fs::write(home.join("accounts/agent/session.sqlite"), "newer").unwrap();
    let newer = listing(&home);
    fs::set_permissions(copy.join("run"), Permissions::from_mode(0o000)).unwrap();
    let failed = marmot_agent(&["home", "restore"], &[&copy, &home]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert_eq!(listing(&home), newer);
}

/// A home in its own copy would be copied into itself, over and over: that is refused, also for one that is not
/// there yet, and the copy stays as it is.
#[test]
fn a_restore_into_the_copy_itself_is_refused() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    let copied = marmot_agent(&["home", "copy"], &[&home, &copy]);
    assert!(copied.status.success(), "{copied:?}");
    let before = listing(&copy);
    for inside in ["accounts", "gone/too"] {
        let refused = marmot_agent(&["home", "restore"], &[&copy, &copy.join(inside)]);
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("is in its own copy"));
    }
    assert_eq!(listing(&copy), before);
}

/// Nor does anything go before there is a place for it: a restore that cannot make one ends with 1 too. Here
/// something else takes the name of that place as soon as it can, unless the core is faster.
#[test]
fn a_restore_that_cannot_make_way_for_the_copy_changes_nothing() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    assert!(
        marmot_agent(&["home", "copy"], &[&home, &copy])
            .status
            .success()
    );
    fs::write(home.join("accounts/agent/session.sqlite"), "newer").unwrap();
    let newer = listing(&home);
    let mut restore = Command::new(env!("CARGO_BIN_EXE_marmot-agent"));
    restore.args(["home", "restore"]).args([&copy, &home]);
    let mut restoring = restore.stderr(Stdio::piped()).spawn().unwrap();
    let place = home.join(".marmot-agent-restore/old");
    let mut taken = None;
    while taken.is_none() && restoring.try_wait().unwrap().is_none() {
        taken = match fs::File::create_new(&place) {
            Ok(_) => Some(true),
            Err(e) => (e.kind() == ErrorKind::AlreadyExists).then_some(false),
        };
    }
    let ended = restoring.wait_with_output().unwrap();
    if taken == Some(true) {
        assert_eq!(ended.status.code(), Some(1), "{ended:?}");
        assert_eq!(listing(&home), newer);
    } else {
        assert!(ended.status.success(), "{ended:?}");
    }
}

/// One that fails while it changes the home ends with 3, by which an installer knows that no core may
/// start on it. The next one finishes that, also if something wrote to the home meanwhile, and for that it does
/// not need the copy.
#[test]
fn a_restore_that_fails_part_way_says_so_and_the_next_finishes_it() {
    let (root, home) = a_home();
    let copy = root.path().join("copy");
    assert!(
        marmot_agent(&["home", "copy"], &[&home, &copy])
            .status
            .success()
    );
    // So deep down that the last of its files has the longest path there is. In the folder of a restore, which is
    // deeper, it would have one that is too long.
    let mut deep = root.path().to_owned();
    while deep.as_os_str().len() < LONGEST - 250 {
        deep.push("d".repeat(100));
    }
    fs::create_dir_all(&deep).unwrap();
    let deep = deep.join("home");
    fs::rename(&home, &deep).unwrap();
    let last = deep.join("z".repeat(LONGEST - deep.as_os_str().len() - 1));
    fs::write(&last, "newer").unwrap();
    let failed = marmot_agent(&["home", "restore"], &[&copy, &deep]);
    assert_eq!(failed.status.code(), Some(3), "{failed:?}");
    assert!(!deep.join(".hidden").exists(), "it had begun");
    let refused = marmot_agent(&["home", "copy"], &[&deep, &root.path().join("another")]);
    assert_eq!(refused.status.code(), Some(1), "of a part: {refused:?}");

    fs::rename(&last, deep.join("newer")).unwrap();
    fs::create_dir_all(deep.join("accounts/another")).unwrap();
    fs::write(deep.join(".hidden"), "newer").unwrap();
    let expected = listing(&copy);
    let found = || {
        let mut found = listing(&deep);
        found.retain(|path, _| is_part(path));
        found
    };
    let too_long = copy.join(last.file_name().unwrap());
    fs::write(&too_long, "").unwrap();
    if permissions_hold(root.path()) {
        // Where it cannot be told how far that got, nothing goes.
        let mode = |mode| {
            let folder = deep.join(".marmot-agent-restore");
            fs::set_permissions(folder, Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        let hidden = marmot_agent(&["home", "restore"], &[&copy, &deep]);
        assert_eq!(hidden.status.code(), Some(3), "{hidden:?}");
        mode(0o700);
    }
    let whole = marmot_agent(&["home", "restore"], &[&copy, &deep]);
    assert_eq!(whole.status.code(), Some(1), "{whole:?}");
    assert_eq!(found(), expected);

    fs::remove_file(&too_long).unwrap();
    let finished = marmot_agent(&["home", "restore"], &[&copy, &deep]);
    assert!(finished.status.success(), "{finished:?}");
    assert_eq!(found(), expected);
}

/// One that is killed as it moves things leaves the rest to the next, which for that does not need the copy. Here
/// that is named through a link in the home, which has moved by then. If the copy holds the link too, the same
/// command leads there again in the end, and else it says that there is no such copy.
#[test]
fn a_restore_that_was_killed_is_finished_by_the_next() {
    for (moving_in, holds_the_link) in [(false, true), (true, false)] {
        let (root, home) = a_home();
        let copy = root.path().join("copy");
        // It moves before all others.
        let link = home.join(" to the copy");
        if holds_the_link {
            symlink(&copy, &link).unwrap();
        } else {
            fs::write(&link, "").unwrap();
        }
        // So many that it can be killed before all have moved, unless the core is faster.
        for n in 0..1000 {
            symlink("run", home.join(n.to_string())).unwrap();
        }
        // Killed just as it moves a shut folder, it would leave that one open.
        fs::set_permissions(home.join("a shut one"), Permissions::from_mode(0o700)).unwrap();
        assert!(
            marmot_agent(&["home", "copy"], &[&home, &copy])
                .status
                .success()
        );
        let expected = listing(&copy);
        fs::write(home.join("accounts/agent/session.sqlite"), "newer").unwrap();
        if !holds_the_link {
            fs::remove_file(&link).unwrap();
            symlink(&copy, &link).unwrap();
        }
        let mut restoring = Command::new(env!("CARGO_BIN_EXE_marmot-agent"))
            .args(["home", "restore"])
            .args([&link, &home])
            .spawn()
            .unwrap();
        // The first that moves out, and in again.
        let first = home.join(".hidden");
        while first.exists() && restoring.try_wait().unwrap().is_none() {}
        while moving_in && !first.exists() && restoring.try_wait().unwrap().is_none() {}
        restoring.kill().unwrap();
        restoring.wait().unwrap();

        let next = marmot_agent(&["home", "restore"], &[&link, &home]);
        let whole = if holds_the_link { 0 } else { 1 };
        assert_eq!(next.status.code(), Some(whole), "{next:?}");
        let mut found = listing(&home);
        found.retain(|path, _| is_part(path));
        assert!(found == expected, "moving in: {moving_in}");
    }
}

/// No core opens a home in parts, or `init` would make another identity here, beside the one that has moved aside. The
/// home stays as it is, and opens once the next restore has finished it.
#[test]
fn no_core_opens_a_home_in_parts() {
    let (root, home) = a_home();
    let [copy, another, settings] =
        ["copy", "another", "settings.toml"].map(|name| root.path().join(name));
    for to in [&copy, &another] {
        let copied = marmot_agent(&["home", "copy"], &[&home, to]);
        assert!(copied.status.success(), "{copied:?}");
    }
    // As a restore leaves it that is stopped once the first of it has moved.
    let aside = home.join(".marmot-agent-restore");
    fs::create_dir_all(aside.join("old")).unwrap();
    fs::rename(&another, aside.join("new")).unwrap();
    fs::rename(home.join("accounts"), aside.join("old/accounts")).unwrap();
    // The owner is NIP-19's own example.
    let text = format!(
        "home = {home:?}\nrelays = []\n\
         owner = \"npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg\"\n[connector]\n"
    );
    fs::write(&settings, &text).unwrap();
    let before = listing(&home);
    for command in ["init", "run", "groups"] {
        let refused = marmot_agent(&[command], &[&settings]);
        assert_eq!(refused.status.code(), Some(1), "{command}: {refused:?}");
        // Without its path, as this goes to the log.
        assert_eq!(
            String::from_utf8_lossy(&refused.stderr),
            "marmot-agent: the account home is in parts, as a `marmot-agent home restore` was stopped: \
             run that again first\n"
        );
    }
    assert!(listing(&home) == before);

    let finished = marmot_agent(&["home", "restore"], &[&copy, &home]);
    assert!(finished.status.success(), "{finished:?}");
    let open = || marmot_agent::marmot::open(&Config::parse(&text).unwrap()).map(drop);
    assert_eq!(open(), Ok(()));
    // Nor one of which that cannot be told.
    fs::write(&aside, "").unwrap();
    let why = "the account home could not be opened (not a directory)";
    assert_eq!(open(), Err(why.into()));
}

/// A restore makes nothing but folders for itself. A link there may lead to what is somebody else's, so both
/// commands say so and end before anything moves or goes, in the home and where it leads.
#[test]
fn a_link_among_the_folders_of_a_restore_is_not_followed() {
    let aside = Path::new(".marmot-agent-restore");
    // A folder as a restore that was stopped leaves it, and beside that a link.
    for (folder, link) in [
        (PathBuf::new(), aside.to_owned()),
        (aside.join("new"), aside.join("old")),
        (aside.join("old"), aside.join("new")),
        (aside.join("old"), aside.join("rest")),
    ] {
        let (root, home) = a_home();
        let [copy, another, theirs] =
            ["copy", "another", "theirs"].map(|name| root.path().join(name));
        let copied = marmot_agent(&["home", "copy"], &[&home, &copy]);
        assert!(copied.status.success(), "{copied:?}");
        for at in ["", "old", "new", "rest"].map(|name| theirs.join(name)) {
            fs::create_dir_all(&at).unwrap();
            fs::write(at.join("run"), "of another").unwrap();
        }
        fs::create_dir_all(home.join(folder)).unwrap();
        symlink(&theirs, home.join(&link)).unwrap();
        let before = listing(root.path());
        for (command, from, to, status) in
            [("restore", &copy, &home, 3), ("copy", &home, &another, 1)]
        {
            let refused = marmot_agent(&["home", command], &[from, to]);
            assert_eq!(refused.status.code(), Some(status), "{link:?}: {refused:?}");
            let why = String::from_utf8_lossy(&refused.stderr);
            assert!(
                why.contains(&format!("{} is not a folder", home.join(&link).display())),
                "{why}"
            );
        }
        assert!(listing(root.path()) == before, "{link:?}");
    }
}

/// One that has put the copy back and only cannot clear up ends with 1, as the home is whole, with the mode of its own
/// folder. Here it held a shut folder so deep down that nobody can open it up by its path once that has moved aside.
#[test]
fn a_restore_that_cannot_clear_up_leaves_the_home_whole() {
    let (root, home) = a_home();
    if !permissions_hold(root.path()) {
        return;
    }
    let [copy, another] = ["copy", "another"].map(|name| root.path().join(name));
    assert!(
        marmot_agent(&["home", "copy"], &[&home, &copy])
            .status
            .success()
    );
    let mut deep = home.join("newer");
    while deep.as_os_str().len() < LONGEST - 250 {
        deep.push("d".repeat(100));
    }
    deep.push("d".repeat(LONGEST - deep.as_os_str().len() - "//file".len()));
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("file"), "newer").unwrap();
    fs::set_permissions(&deep, Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(&home, Permissions::from_mode(0o750)).unwrap();
    let ended = marmot_agent(&["home", "restore"], &[&copy, &home]);
    assert_eq!(ended.status.code(), Some(1), "{ended:?}");
    assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, 0o700);
    let copied = marmot_agent(&["home", "copy"], &[&home, &another]);
    assert!(copied.status.success(), "{copied:?}");
    assert_eq!(listing(&another), listing(&copy));
}

/// By this the install scripts are to tell a core that has these commands from one that has not (D-245).
#[test]
fn the_usage_names_the_commands() {
    let said = marmot_agent(&[], &[]);
    let said = String::from_utf8(said.stderr).unwrap();
    for command in ["home copy", "home restore", "key npub"] {
        assert!(said.contains(&format!("marmot-agent {command} ")), "{said}");
    }
}
