//! Writing a verified copy of a file under a temporary name.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek as _, Write as _};

use super::apply::{Side, Stop};
use super::{Checkpoint, Fault};
use crate::beneath::Dir;
use crate::hash::{Digest, HashError, hash_reader};
use crate::plan::FileState;
use crate::source::system_time_to_ns;

/// Reads a file, stopping when the run is cancelled; with `copy`, everything read is written
/// there and counted as progress.
struct Reader<'a> {
    file: &'a File,
    copy: Option<&'a File>,
    side: &'a Side<'a>,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.side.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.file.read(buf)?;
        if let Some(mut copy) = self.copy {
            copy.write_all(&buf[..n])?;
            self.side.copied_bytes(n as u64);
        }
        Ok(n)
    }
}

/// Gives `to` the permissions of `from`; `false` if its filesystem cannot store them.
#[cfg(unix)]
fn copy_permissions(from: &File, to: &File) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt as _;
    // Without the special bits, which would act for whoever owns the copy. The owner can always
    // read it, because the source may only be readable through its group.
    let mode = (from.metadata()?.permissions().mode() & 0o777) | 0o400;
    match to.set_permissions(std::fs::Permissions::from_mode(mode)) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput
            ) =>
        {
            return Ok(false);
        }
        result => result?,
    }
    Ok(to.metadata()?.permissions().mode() & 0o777 == mode)
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as on Unix")]
const fn copy_permissions(_: &File, _: &File) -> io::Result<bool> {
    Ok(false)
}

impl Side<'_> {
    /// Copies `source`, which the plan recorded as `expected`, to the new file `temp` in `dir`, and
    /// reads the copy back. Returns the state of the copy, and `false` if it lacks permissions that
    /// the plan asks for.
    pub(super) fn copy_verified(
        &self,
        source: &File,
        expected: &FileState,
        dir: &Dir,
        temp: &OsStr,
    ) -> Result<(FileState, bool), Stop> {
        let failed = |context| move |source| Stop::Failed { context, source };
        let mut copy = dir
            .create_new(temp, self.run.permissions)
            .map_err(failed("cannot create a file in the backup"))?;
        let written = self.hash(source, Some(&copy), expected.size, "cannot copy the file")?;
        let written = written.ok_or_else(changed)?;
        self.checkpoint(Checkpoint::TempWritten)?;
        if let Some(planned) = &expected.digest
            && *planned != written
        {
            return Err(changed());
        }
        check_source(source, expected)?;

        let modified = source.metadata().and_then(|meta| meta.modified());
        modified
            .and_then(|time| copy.set_modified(time))
            .map_err(failed("cannot set the modification time"))?;
        let permissions = !self.run.permissions
            || copy_permissions(source, &copy).map_err(failed("cannot set the permissions"))?;
        copy.sync_all()
            .map_err(failed("cannot write the file to the disk"))?;
        drop_cached(&copy);
        copy.rewind().map_err(failed("cannot read the copy back"))?;
        let stored = self.hash(&copy, None, expected.size, "cannot read the copy back")?;
        if stored != Some(written) {
            return Err(Stop::Failed {
                context: "the copy is not right",
                source: io::Error::new(
                    io::ErrorKind::InvalidData,
                    "what was read back differs from what was written",
                ),
            });
        }
        drop(copy);
        let found = dir
            .stat(temp)
            .and_then(|found| found.ok_or_else(|| io::ErrorKind::NotFound.into()))
            .map_err(failed("cannot read the copy back"))?;
        self.checkpoint(Checkpoint::TempVerified)?;
        let state = FileState {
            size: found.size,
            mtime_ns: found.mtime_ns,
            digest: stored,
        };
        Ok((state, permissions))
    }

    /// The digest of `file`; `None` if it does not have `size` bytes.
    pub(super) fn hash(
        &self,
        file: &File,
        copy: Option<&File>,
        size: u64,
        context: &'static str,
    ) -> Result<Option<Digest>, Stop> {
        let reader = Reader {
            file,
            copy,
            side: self,
        };
        match hash_reader(self.run.algo, reader, size) {
            Ok(digest) => Ok(Some(digest)),
            Err(HashError::SizeMismatch { .. }) => Ok(None),
            Err(_) if self.is_cancelled() => Err(Stop::Cancelled),
            Err(HashError::Io(source)) => Err(Stop::Failed { context, source }),
            Err(error) => Err(Stop::Failed {
                context,
                source: io::Error::other(error),
            }),
        }
    }

    pub(super) fn checkpoint(&self, step: Checkpoint) -> Result<(), Stop> {
        let Some(checkpoint) = &self.run.options.checkpoint else {
            return Ok(());
        };
        checkpoint(&self.place.location.label, step).map_err(|fault| match fault {
            Fault::Error(source) => Stop::Failed {
                context: "cannot copy the file",
                source,
            },
            Fault::Crash => Stop::Crashed,
        })
    }
}

fn changed() -> Stop {
    Stop::Skipped("the source file changed since the plan was made".into())
}

/// Checks that the open `source` is still what the plan recorded.
pub(super) fn check_source(source: &File, expected: &FileState) -> Result<(), Stop> {
    let meta = source.metadata().map_err(|source| Stop::Failed {
        context: "cannot read the source file",
        source,
    })?;
    let mtime_ns = meta.modified().ok().map(system_time_to_ns);
    if meta.is_file() && meta.len() == expected.size && mtime_ns == expected.mtime_ns {
        Ok(())
    } else {
        Err(changed())
    }
}

/// Asks the system to forget the flushed file, so that reading it back reaches the disk.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn drop_cached(file: &File) {
    // Only a hint: some filesystems ignore it.
    rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed).ok();
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn drop_cached(_file: &File) {}
