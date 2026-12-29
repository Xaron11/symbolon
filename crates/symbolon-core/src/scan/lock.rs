//! One scan or write per location at a time, across threads and processes (ADR-0012).

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension as _, params};

use super::ScanError;
use crate::catalog::{Catalog, Location, ms_to_system_time, private};

/// An exclusive OS lock on the location's lock file, held while it is scanned or
/// written to. The OS releases it when the file is closed or the process dies, so a crash never
/// blocks the next one.
#[derive(Debug)]
pub(crate) struct LocationLock {
    _file: File,
}

impl LocationLock {
    pub(crate) fn acquire(catalog: &Catalog, location: &Location) -> Result<Self, ScanError> {
        match Self::try_acquire(catalog, location).map_err(ScanError::Lock)? {
            Some(lock) => Ok(lock),
            None => Err(ScanError::AlreadyScanning {
                label: location.label.clone(),
                since: running_since(catalog, location)?,
            }),
        }
    }

    /// `None` if someone else holds it.
    pub(crate) fn try_acquire(catalog: &Catalog, location: &Location) -> io::Result<Option<Self>> {
        let file = try_lock(catalog, &location.id.get().to_string())?;
        Ok(file.map(|file| Self { _file: file }))
    }
}

/// Locks the catalog's lock file `name` until the returned file is closed; `None` if someone else
/// holds it.
pub(crate) fn try_lock(catalog: &Catalog, name: &str) -> io::Result<Option<File>> {
    let dir = lock_dir(catalog.path());
    private::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.lock"));
    private::create_file(&path)?;
    let file = File::options().write(true).open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// `<catalog>-locks`, next to the database like SQLite's own `-wal` and `-shm` files.
fn lock_dir(catalog: &Path) -> PathBuf {
    let mut name = OsString::from(catalog.as_os_str());
    name.push("-locks");
    PathBuf::from(name)
}

/// When the scan holding the lock started; `None` if it has not recorded itself yet.
fn running_since(
    catalog: &Catalog,
    location: &Location,
) -> Result<Option<std::time::SystemTime>, ScanError> {
    let conn = catalog.connect_read_only()?;
    let started: Option<i64> = conn
        .query_row(
            "SELECT started_at FROM scans WHERE location_id = ?1 AND status = 'running' \
             ORDER BY id DESC LIMIT 1",
            params![location.id.get()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(started.map(ms_to_system_time))
}
