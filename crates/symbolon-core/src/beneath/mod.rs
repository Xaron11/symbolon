//! Reading and changing files beneath a location's root without leaving it (ADR-0015,
//! ADR-0028): no component below the root may be a symlink, and nothing is ever replaced.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::io;

#[cfg(unix)]
use self::unix as platform;
#[cfg(windows)]
use self::windows as platform;

#[cfg(feature = "exec")]
pub(crate) use self::platform::Dir;
pub(crate) use self::platform::open;

pub(crate) fn not_followed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "no longer a regular file under the location root (symlinks are not followed)",
    )
}

/// A file got its new name but may still have the old one as well.
#[cfg(feature = "exec")]
#[derive(Debug, thiserror::Error)]
#[error("the file may have two names now: {0}")]
struct TwoNames(io::Error);

/// Whether a rename failed halfway, so that nobody may clean up either name without looking.
#[cfg(feature = "exec")]
pub(crate) fn has_two_names(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<TwoNames>().is_some())
}

/// The result of removing the old name after linking the new one. The new name is never taken
/// back: a share can lose the connection after it removed the old one.
#[cfg(feature = "exec")]
fn unlinked(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io::Error::other(TwoNames(e))),
        _ => Ok(()),
    }
}

/// What a name in a [`Dir`] stands for.
#[cfg(feature = "exec")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) kind: crate::source::EntryKind,
    pub(crate) size: u64,
    pub(crate) mtime_ns: Option<i64>,
}

#[cfg(all(test, feature = "exec"))]
#[expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;

    use super::*;
    use crate::source::EntryKind;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn name(name: &str) -> &OsStr {
        OsStr::new(name)
    }

    type Rename = fn(&Dir, &OsStr, &Dir, &OsStr) -> io::Result<()>;

    /// The usual way and the one for filesystems without a rename that never replaces.
    const RENAMES: [Rename; 3] = [Dir::rename_new, Dir::link_new, Dir::rename_checked];

    #[test]
    fn rename_new_never_replaces() {
        for rename in RENAMES {
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join("old"), "old").unwrap();
            fs::write(root.path().join("taken"), "taken").unwrap();
            let from = Dir::open(root.path(), Path::new(""), false).unwrap();
            let to = Dir::open(root.path(), Path::new("sub"), true).unwrap();

            let refused = rename(&from, name("old"), &from, name("taken")).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(names(root.path()), ["old", "sub", "taken"]);
            assert_eq!(fs::read(root.path().join("taken")).unwrap(), b"taken");

            rename(&from, name("old"), &to, name("new")).unwrap();
            assert_eq!(names(root.path()), ["sub", "taken"]);
            assert_eq!(fs::read(root.path().join("sub/new")).unwrap(), b"old");
            to.sync().unwrap();
        }
    }

    /// The removal may have failed only for us: a share can lose the connection after doing it.
    #[cfg(unix)]
    #[test]
    fn a_link_whose_old_name_stays_is_not_taken_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("from");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a"), "a").unwrap();
        let from = Dir::open(root.path(), Path::new("from"), false).unwrap();
        let to = Dir::open(root.path(), Path::new("to"), true).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        let error = from.link_new(name("a"), &to, name("a")).unwrap_err();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(has_two_names(&error), "{error}");
        assert_eq!(names(&folder), ["a"]);
        assert_eq!(names(&root.path().join("to")), ["a"]);
    }

    #[test]
    fn files_are_created_found_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let dir = Dir::open(root.path(), Path::new(""), false).unwrap();
        assert_eq!(dir.stat(name("a")).unwrap(), None);
        dir.create_new(name("a"), false)
            .unwrap()
            .write_all(b"abc")
            .unwrap();
        assert_eq!(
            dir.create_new(name("a"), false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let found = dir.stat(name("a")).unwrap().unwrap();
        assert_eq!((found.kind, found.size), (EntryKind::File, 3));
        let modified = fs::metadata(root.path().join("a")).unwrap().modified();
        assert_eq!(
            found.mtime_ns,
            Some(crate::source::system_time_to_ns(modified.unwrap()))
        );
        dir.remove_file(name("a")).unwrap();
        assert_eq!(names(root.path()), Vec::<String>::new());
    }

    #[test]
    fn a_file_is_not_opened_as_a_folder() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), "x").unwrap();
        for rel in ["file", "file/below"] {
            for create in [false, true] {
                let error = Dir::open(root.path(), Path::new(rel), create).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{rel}");
            }
            let error = open(root.path(), &Path::new(rel).join("a")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{rel}");
        }
    }

    #[test]
    fn parents_are_created() {
        let root = tempfile::tempdir().unwrap();
        let missing = Dir::open(root.path(), Path::new("a/b"), false).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        for _ in 0..2 {
            let dir = Dir::open(root.path(), Path::new("a/b"), true).unwrap();
            assert_eq!(dir.stat(name("x")).unwrap(), None);
        }
        assert!(root.path().join("a/b").is_dir());
        assert!(Dir::open(root.path(), Path::new("../a"), true).is_err());
        fs::write(root.path().join("file"), "").unwrap();
        assert!(Dir::open(root.path(), Path::new("file/x"), true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_parent_is_refused() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        symlink(elsewhere.path(), root.path().join("a")).unwrap();
        assert!(Dir::open(root.path(), Path::new("a"), true).is_err());
        assert!(Dir::open(root.path(), Path::new("a/b"), true).is_err());
        // A dangling link is not created through either.
        let target = elsewhere.path().join("new");
        symlink(&target, root.path().join("file")).unwrap();
        let dir = Dir::open(root.path(), Path::new(""), false).unwrap();
        assert!(dir.create_new(name("file"), false).is_err());
        assert_eq!(
            dir.stat(name("file")).unwrap().unwrap().kind,
            EntryKind::Symlink
        );
        assert_eq!(names(elsewhere.path()), Vec::<String>::new());
    }
}
