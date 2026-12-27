//! The quarantine: `.symbolon/quarantine/<run>/files/<original path>` in the backup, with
//! `manifest.jsonl` beside `files`, so that files can be restored without the catalog (ADR-0028).

use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::action::{failed, unsynced};
use super::apply::Stop;
use crate::beneath::Dir;
use crate::pathkey::{RelPath, escape_raw};
use crate::plan::FileState;
use crate::source::reserved::RESERVED_DIR;

const MANIFEST: &str = "manifest.jsonl";

/// Why a file was quarantined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Reason {
    Replaced,
    Removed,
}

/// A line of the manifest. It is written before the file is moved, so the file may be missing.
#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// Escaped by [`escape_raw`].
    path: String,
    size: u64,
    mtime_ns: Option<i64>,
    /// `<algorithm>:<hex>`.
    digest: Option<String>,
    reason: Reason,
}

fn run_folder(run: &str) -> PathBuf {
    [RESERVED_DIR, "quarantine", run].iter().collect()
}

/// The folder holding the quarantined files whose original folder was `folder`.
pub(super) fn files_folder(run: &str, folder: &Path) -> PathBuf {
    run_folder(run).join("files").join(folder)
}

/// Moves the file `name` in `dir`, whose path is `path` and whose folder is `folder`, into the
/// quarantine of `run` and returns the folder it is in now.
pub(super) fn displace(
    root: &Path,
    run: &str,
    (dir, folder, name): (&Dir, &Path, &OsStr),
    path: &RelPath,
    state: &FileState,
    reason: Reason,
) -> Result<Dir, Stop> {
    let to = record(root, run, folder, path, state, reason)
        .and_then(|to| dir.rename_new(name, &to, name).map(|()| to))
        .map_err(failed("cannot move the old file to quarantine"))?;
    to.sync()
        .and_then(|()| dir.sync())
        .map_err(|e| unsynced(&e))?;
    Ok(to)
}

/// Adds a line to the manifest and opens the folder the file goes to.
fn record(
    root: &Path,
    run: &str,
    folder: &Path,
    path: &RelPath,
    state: &FileState,
    reason: Reason,
) -> io::Result<Dir> {
    let to = Dir::open(root, &files_folder(run, folder), true)?;
    let line = Line {
        path: escape_raw(path.as_bytes()),
        size: state.size,
        mtime_ns: state.mtime_ns,
        digest: state
            .digest
            .as_ref()
            .map(|digest| format!("{}:{digest}", digest.algo())),
        reason,
    };
    let mut line = serde_json::to_vec(&line)?;
    line.push(b'\n');
    let beside = Dir::open(root, &run_folder(run), false)?;
    let mut manifest = beside.append(OsStr::new(MANIFEST))?;
    manifest.write_all(&line)?;
    manifest.sync_all()?;
    beside.sync()?;
    Ok(to)
}
