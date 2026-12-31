//! Windows has no `openat`: each directory is opened without following reparse points and held
//! without delete sharing, so it cannot be renamed or replaced while a file in it is used.

use std::ffi::OsStr;
#[cfg(feature = "exec")]
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};

use super::not_followed;
#[cfg(feature = "exec")]
use super::{Found, has_two_names, unlinked};
#[cfg(feature = "exec")]
use crate::source::{EntryKind, system_time_to_ns};

const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Opens the file `rel` for reading.
pub(crate) fn open(root: &Path, rel: &Path) -> io::Result<File> {
    let mut held = Vec::new();
    let mut path = root.to_path_buf();
    let mut names = rel.components().peekable();
    while let Some(component) = names.next() {
        path.push(normal(component)?);
        if names.peek().is_none() {
            return open_file(&path);
        }
        held.push(hold(&path)?);
    }
    Err(not_followed())
}

fn open_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(not_followed());
    }
    Ok(file)
}

fn normal(component: Component<'_>) -> io::Result<&OsStr> {
    match component {
        Component::Normal(name) => Ok(name),
        _ => Err(not_followed()),
    }
}

/// Opens the directory `path` so that it stays where it is while the handle lives.
fn hold(path: &PathBuf) -> io::Result<File> {
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = handle.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
        // The kind that Unix has for both, which callers rely on.
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "not a folder under the location root (links are not followed)",
        ));
    }
    Ok(handle)
}

/// A directory beneath a root, held in place with every directory above it up to the root.
#[cfg(feature = "exec")]
#[derive(Debug)]
pub(crate) struct Dir {
    path: PathBuf,
    _held: Vec<File>,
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
        let mut path = root.to_path_buf();
        // The root itself may be reached through a link, as when scanning.
        if !std::fs::metadata(&path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let mut held = Vec::new();
        for (index, component) in rel.components().enumerate() {
            path.push(normal(component)?);
            let handle = match (hold(&path), created.as_deref_mut()) {
                (Err(e), Some(created)) if e.kind() == io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&path) {
                        Ok(()) => created.push(index),
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                    hold(&path)?
                }
                (handle, _) => handle?,
            };
            held.push(handle);
        }
        Ok(Self { path, _held: held })
    }

    /// Opens the directory `name` in this one; with `create`, it is created if it is missing.
    pub(crate) fn child(&self, name: &OsStr, create: bool) -> io::Result<Self> {
        let path = self.path.join(name);
        if create {
            match std::fs::create_dir(&path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        let held = vec![hold(&path)?];
        Ok(Self { path, _held: held })
    }

    /// Opens the file `name` for reading, like [`open`].
    pub(crate) fn read(&self, name: &OsStr) -> io::Result<File> {
        open_file(&self.path.join(name))
    }

    /// Creates the file `name` for writing and reading back; fails if anything has the name.
    pub(crate) fn create_new(&self, name: &OsStr, _private: bool) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
    }

    /// Opens the file `name` for adding to its end, creating it if it is missing.
    /// It cannot be read: the network folders of GNOME refuse that for such a file.
    pub(crate) fn append(&self, name: &OsStr) -> io::Result<File> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(not_followed());
        }
        Ok(file)
    }

    /// What `name` is, without following it; `None` if there is nothing.
    pub(crate) fn stat(&self, name: &OsStr) -> io::Result<Option<Found>> {
        let meta = match std::fs::symlink_metadata(self.path.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            meta => meta?,
        };
        let kind = if meta.is_symlink() {
            EntryKind::Symlink
        } else if meta.is_dir() {
            EntryKind::Dir
        } else if meta.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Ok(Some(Found {
            kind,
            size: if kind == EntryKind::Dir {
                0
            } else {
                meta.len()
            },
            mtime_ns: meta.modified().ok().map(system_time_to_ns),
        }))
    }

    /// Renames `name` to `to_name` in `to`; `AlreadyExists` if anything has that name.
    pub(crate) fn rename_new(&self, name: &OsStr, to: &Self, to_name: &OsStr) -> io::Result<()> {
        match self.link_new(name, to, to_name) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices || has_two_names(&e) => Err(e),
            Err(_) => self.rename_checked(name, to, to_name),
            Ok(()) => Ok(()),
        }
    }

    /// [`Dir::rename_new`] through a second hard link, which never replaces a name either.
    pub(super) fn link_new(&self, name: &OsStr, to: &Self, to_name: &OsStr) -> io::Result<()> {
        std::fs::hard_link(self.path.join(name), to.path.join(to_name))?;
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
        std::fs::rename(self.path.join(name), to.path.join(to_name))
    }

    /// Deletes the file `name`.
    pub(crate) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        std::fs::remove_file(self.path.join(name))
    }

    /// Deletes the directory `name` if it is empty.
    pub(crate) fn remove_dir(&self, name: &OsStr) -> io::Result<()> {
        std::fs::remove_dir(self.path.join(name))
    }

    /// The names in the directory, in no particular order.
    pub(crate) fn names(&self) -> io::Result<Vec<OsString>> {
        std::fs::read_dir(&self.path)?
            .map(|entry| Ok(entry?.file_name()))
            .collect()
    }

    /// Windows cannot flush a directory; NTFS journals names itself.
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the same signature as on Unix"
    )]
    pub(crate) fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}
