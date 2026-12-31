//! Every directory is opened relative to its parent with `O_NOFOLLOW`.

use std::ffi::OsStr;
#[cfg(feature = "exec")]
use std::ffi::OsString;
use std::fs::File;
use std::io;
#[cfg(feature = "exec")]
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path};

use rustix::fs::{CWD, Mode, OFlags, openat};
#[cfg(feature = "exec")]
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, FileType, linkat, mkdirat, renameat, statat, unlinkat},
    io::Errno,
};

use super::not_followed;
#[cfg(feature = "exec")]
use super::{Found, has_two_names, unlinked};
#[cfg(feature = "exec")]
use crate::source::EntryKind;

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

const FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

/// Opens the file `rel` for reading. It is opened non-blocking, so a FIFO swapped in cannot
/// stall the caller.
pub(crate) fn open(root: &Path, rel: &Path) -> io::Result<File> {
    let mut dir = openat(CWD, root, DIR, Mode::empty())?;
    let mut names = rel.components().peekable();
    while let Some(component) = names.next() {
        let name = normal(component)?;
        if names.peek().is_none() {
            return Ok(File::from(openat(&dir, name, FILE, Mode::empty())?));
        }
        dir = openat(&dir, name, DIR | OFlags::NOFOLLOW, Mode::empty())?;
    }
    Err(not_followed())
}

fn normal(component: Component<'_>) -> io::Result<&OsStr> {
    match component {
        Component::Normal(name) => Ok(name),
        _ => Err(not_followed()),
    }
}

/// An open directory beneath a root. Names are resolved in it whatever happens to its path.
#[cfg(feature = "exec")]
#[derive(Debug)]
pub(crate) struct Dir {
    fd: OwnedFd,
}

#[cfg(feature = "exec")]
impl Dir {
    /// Opens the directory `rel`; with `create`, missing directories are created.
    pub(crate) fn open(root: &Path, rel: &Path, create: bool) -> io::Result<Self> {
        Self::open_with(root, rel, create.then_some(&mut Vec::new()))
    }

    /// Opens the directory `rel`. With `created`, missing directories are created, and which
    /// components of `rel` these were is added to it, even if a later step fails.
    pub(crate) fn open_with(
        root: &Path,
        rel: &Path,
        mut created: Option<&mut Vec<usize>>,
    ) -> io::Result<Self> {
        let mut fd = openat(CWD, root, DIR, Mode::empty())?;
        for (index, component) in rel.components().enumerate() {
            let name = normal(component)?;
            let next = openat(&fd, name, DIR | OFlags::NOFOLLOW, Mode::empty());
            fd = match (next, created.as_deref_mut()) {
                (Err(Errno::NOENT), Some(created)) => {
                    match mkdirat(&fd, name, Mode::from_raw_mode(0o777)) {
                        Ok(()) => {
                            created.push(index);
                            sync(&fd)?;
                        }
                        Err(Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    openat(&fd, name, DIR | OFlags::NOFOLLOW, Mode::empty())?
                }
                (next, _) => next?,
            };
        }
        Ok(Self { fd })
    }

    /// Opens the directory `name` in this one; with `create`, it is created if it is missing.
    pub(crate) fn child(&self, name: &OsStr, create: bool) -> io::Result<Self> {
        if create {
            match mkdirat(&self.fd, name, Mode::from_raw_mode(0o777)) {
                Ok(()) => self.sync()?,
                Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let fd = openat(&self.fd, name, DIR | OFlags::NOFOLLOW, Mode::empty())?;
        Ok(Self { fd })
    }

    /// Opens the file `name` for reading, like [`open`].
    pub(crate) fn read(&self, name: &OsStr) -> io::Result<File> {
        Ok(File::from(openat(&self.fd, name, FILE, Mode::empty())?))
    }

    /// Creates the file `name` for writing and reading back; fails if anything has the name. Only
    /// the owner can open a `private` one.
    pub(crate) fn create_new(&self, name: &OsStr, private: bool) -> io::Result<File> {
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(File::from(openat(
            &self.fd,
            name,
            flags,
            Mode::from_raw_mode(if private { 0o600 } else { 0o666 }),
        )?))
    }

    /// Opens the file `name` for adding to its end, creating it if it is missing.
    /// It cannot be read: the network folders of GNOME refuse that for such a file.
    pub(crate) fn append(&self, name: &OsStr) -> io::Result<File> {
        let flags = OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::APPEND
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC;
        Ok(File::from(openat(
            &self.fd,
            name,
            flags,
            Mode::from_raw_mode(0o666),
        )?))
    }

    /// What `name` is, without following it; `None` if there is nothing.
    pub(crate) fn stat(&self, name: &OsStr) -> io::Result<Option<Found>> {
        let stat = match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => return Ok(None),
            stat => stat?,
        };
        let kind = match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => EntryKind::File,
            FileType::Directory => EntryKind::Dir,
            FileType::Symlink => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        let nanos = i128::from(stat.st_mtime) * 1_000_000_000 + i128::from(stat.st_mtime_nsec);
        Ok(Some(Found {
            kind,
            size: u64::try_from(stat.st_size).unwrap_or(0),
            mtime_ns: i64::try_from(nanos).ok(),
        }))
    }

    /// Renames `name` to `to_name` in `to`; `AlreadyExists` if anything has that name.
    pub(crate) fn rename_new(&self, name: &OsStr, to: &Self, to_name: &OsStr) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use rustix::fs::{RenameFlags, renameat_with};
            match renameat_with(&self.fd, name, &to.fd, to_name, RenameFlags::NOREPLACE) {
                // The filesystem (FAT, some network shares) or an old kernel lacks the flag.
                Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {}
                result => return Ok(result?),
            }
        }
        match self.link_new(name, to, to_name) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices || has_two_names(&e) => Err(e),
            Err(_) => self.rename_checked(name, to, to_name),
            Ok(()) => Ok(()),
        }
    }

    /// [`Dir::rename_new`] through a second hard link, which never replaces a name either.
    pub(super) fn link_new(&self, name: &OsStr, to: &Self, to_name: &OsStr) -> io::Result<()> {
        linkat(&self.fd, name, &to.fd, to_name, AtFlags::empty())?;
        unlinked(self.remove_file(name))
    }

    /// [`Dir::rename_new`] for filesystems without hard links. A file created by another
    /// program between the two steps would be replaced (ADR-0028, rule 9).
    pub(super) fn rename_checked(
        &self,
        name: &OsStr,
        to: &Self,
        to_name: &OsStr,
    ) -> io::Result<()> {
        if to.stat(to_name)?.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(renameat(&self.fd, name, &to.fd, to_name)?)
    }

    /// Deletes the file `name`.
    pub(crate) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        Ok(unlinkat(&self.fd, name, AtFlags::empty())?)
    }

    /// Deletes the directory `name` if it is empty.
    pub(crate) fn remove_dir(&self, name: &OsStr) -> io::Result<()> {
        Ok(unlinkat(&self.fd, name, AtFlags::REMOVEDIR)?)
    }

    /// The names in the directory, in no particular order.
    pub(crate) fn names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
        }
        Ok(names)
    }

    /// Writes the directory's names to the disk, where the filesystem supports it.
    pub(crate) fn sync(&self) -> io::Result<()> {
        sync(&self.fd)
    }
}

#[cfg(feature = "exec")]
fn sync(dir: &OwnedFd) -> io::Result<()> {
    match rustix::fs::fsync(dir) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => Ok(()),
        result => Ok(result?),
    }
}
