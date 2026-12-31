//! The quarantine: `.symbolon/quarantine/<run>/files/<original path>` in the backup, with
//! `manifest.jsonl` beside `files`, so that files can be restored without the catalog (ADR-0028).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::action::{failed, unsynced};
use super::apply::Stop;
use super::{ExecError, Place};
use crate::beneath::{self, Dir, Found};
use crate::catalog::Catalog;
use crate::pathkey::{PathEncoding, RelPath, escape_raw, raw_from_escaped};
use crate::plan::FileState;
use crate::plan::PlanId;
use crate::plan::journal::{Effect, Journal};
use crate::scan::lock::LocationLock;
use crate::source::EntryKind;
use crate::source::reserved::{RESERVED_DIR, is_reserved_path};

const QUARANTINE: &str = "quarantine";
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
    [RESERVED_DIR, QUARANTINE, run].iter().collect()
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
    let whole = match beneath::open(root, &run_folder(run).join(MANIFEST)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        manifest => ends_with_newline(&mut manifest?)?,
    };
    if !whole {
        // A crash cut the last line off. Its file was not moved.
        line.insert(0, b'\n');
    }
    let mut manifest = beside.append(OsStr::new(MANIFEST))?;
    manifest.write_all(&line)?;
    manifest.sync_all()?;
    beside.sync()?;
    Ok(to)
}

/// Whether `file` ends with a newline or is empty.
fn ends_with_newline(file: &mut File) -> io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last == *b"\n")
}

/// The quarantined files of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QuarantineRun {
    /// Name of the run; it starts with the date and time in UTC.
    pub run_id: String,
    /// Files that can be restored or deleted.
    pub files: u64,
    /// Their size.
    pub bytes: u64,
}

/// A file or folder that was left where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeftFile {
    /// The path in the manifest, or within the run.
    pub path: String,
    /// Why.
    pub reason: String,
}

/// What [`restore_run`] or [`empty_quarantine`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct QuarantineSummary {
    /// Files restored or deleted.
    pub files: u64,
    /// Their size.
    pub bytes: u64,
    /// Files left in quarantine.
    pub left: Vec<LeftFile>,
}

impl QuarantineSummary {
    fn leave(&mut self, path: impl Into<String>, reason: impl Into<String>) {
        self.left.push(LeftFile {
            path: path.into(),
            reason: reason.into(),
        });
    }
}

/// The names in the quarantine folder.
fn names(root: &Path) -> io::Result<Vec<OsString>> {
    let folder: PathBuf = [RESERVED_DIR, QUARANTINE].iter().collect();
    match Dir::open(root, &folder, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        dir => dir?.names(),
    }
}

/// The runs that have quarantined files in the location at `root`, oldest first.
///
/// # Errors
///
/// [`ExecError::Io`] if the quarantine cannot be read.
pub fn quarantine_runs(root: &Path) -> Result<Vec<QuarantineRun>, ExecError> {
    let list = || -> io::Result<Vec<QuarantineRun>> {
        let mut runs = Vec::new();
        // Names that Symbolon did not make are not runs.
        for run_id in names(root)?
            .into_iter()
            .filter_map(|name| name.into_string().ok())
        {
            let Some(listed) = Listed::read(root, &run_id)? else {
                continue;
            };
            let mut run = QuarantineRun {
                run_id,
                files: 0,
                bytes: 0,
            };
            for path in listed.paths.values().flatten() {
                if let Some((_, _, found)) = find(root, &run.run_id, path)? {
                    run.files += 1;
                    run.bytes += found.size;
                }
            }
            runs.push(run);
        }
        runs.sort_by(|a, b| a.run_id.cmp(&b.run_id));
        Ok(runs)
    };
    list().map_err(|source| ExecError::Io {
        context: format!("cannot read the quarantine in {}", root.display()),
        source,
    })
}

/// A file that a run moved to quarantine.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QuarantinedFile {
    /// Its original path, as the manifest has it.
    pub path: String,
    /// Its size; `None` if it is no longer in quarantine.
    pub size: Option<u64>,
}

/// Up to `limit` files of a run in the location at `root`, by path, after skipping `offset`, and
/// how many the run lists in total; `None` if there is no such run. Only the files returned are
/// looked up on the disk.
///
/// # Errors
///
/// [`ExecError::Io`] if the quarantine cannot be read.
pub fn quarantine_files(
    root: &Path,
    run_id: &str,
    offset: u64,
    limit: u32,
) -> Result<Option<(Vec<QuarantinedFile>, u64)>, ExecError> {
    let list = || -> io::Result<Option<(Vec<QuarantinedFile>, u64)>> {
        let Some(listed) = Listed::read(root, run_id)? else {
            return Ok(None);
        };
        let total = listed.paths.len() as u64;
        let files = listed
            .paths
            .into_iter()
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
            .take(limit as usize)
            .map(|(text, path)| {
                let found = path.map(|path| find(root, run_id, &path)).transpose()?;
                Ok(QuarantinedFile {
                    path: text,
                    size: found.flatten().map(|(_, _, found)| found.size),
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Some((files, total)))
    };
    list().map_err(|source| ExecError::Io {
        context: format!("cannot read the quarantine in {}", root.display()),
        source,
    })
}

/// The plan that stopped halfway and may still need the quarantined files of this run. Such a run
/// can be neither restored nor emptied.
///
/// # Errors
///
/// A catalog error.
pub fn unfinished_run(
    catalog: &Catalog,
    label: &str,
    run_id: &str,
) -> Result<Option<PlanId>, ExecError> {
    let location = catalog.location(label)?.id;
    Ok(Journal::open(catalog)?.unfinished_run(location, run_id)?)
}

/// Moves the quarantined files of a run back to their original paths, going only by the manifest
/// in the location. Files whose place is taken are left.
///
/// # Errors
///
/// [`ExecError::NoSuchRun`], [`ExecError::Unfinished`], [`ExecError::NotHere`] or
/// [`ExecError::Busy`] if the location is not ready, or a catalog error.
pub fn restore_run(
    catalog: &Catalog,
    label: &str,
    run_id: &str,
) -> Result<QuarantineSummary, ExecError> {
    let (place, _lock) = ready(catalog, label)?;
    let listed = open_run(catalog, &place, run_id)?;
    let mut journal = Journal::open(catalog)?;
    let mut summary = QuarantineSummary::default();
    for (text, path) in listed.paths {
        let Some(path) = path else {
            summary.leave(text, NOT_A_PATH);
            continue;
        };
        match restore(&place.root, run_id, &path) {
            Ok(None) => {}
            Ok(Some(state)) => {
                summary.files += 1;
                summary.bytes += state.size;
                let effect = Effect {
                    written: Some((&path, &state)),
                    ..Effect::default()
                };
                journal.changed(place.location.id, &effect)?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                summary.leave(text, "there is already something at its path");
            }
            Err(e) => summary.leave(text, e.to_string()),
        }
    }
    Ok(summary)
}

/// Deletes the quarantined files of these runs for good. Only files that the manifests list are
/// deleted; anything else in there is left.
///
/// # Errors
///
/// Like [`restore_run`]; nothing is deleted then.
pub fn empty_quarantine(
    catalog: &Catalog,
    label: &str,
    run_ids: &[String],
) -> Result<QuarantineSummary, ExecError> {
    let (place, _lock) = ready(catalog, label)?;
    let mut summary = QuarantineSummary::default();
    // Every run is checked before anything is deleted.
    let runs = run_ids
        .iter()
        .map(|run_id| Ok((run_id, open_run(catalog, &place, run_id)?)))
        .collect::<Result<Vec<_>, ExecError>>()?;
    for (run_id, listed) in runs {
        let mut folders = BTreeSet::new();
        for (text, path) in listed.paths {
            let Some(path) = path else {
                summary.leave(text, NOT_A_PATH);
                continue;
            };
            let deleted = find(&place.root, run_id, &path).and_then(|found| {
                let Some((dir, name, found)) = found else {
                    return Ok(None);
                };
                dir.remove_file(&name)?;
                Ok(Some(found.size))
            });
            match deleted {
                Ok(None) => {}
                Ok(Some(size)) => {
                    summary.files += 1;
                    summary.bytes += size;
                }
                Err(e) => summary.leave(text, e.to_string()),
            }
            folders.extend(path.ancestors().filter_map(|f| native(&f)));
        }
        if let Err(e) = remove_folders(&place.root, run_id, &folders) {
            let reason = if e.kind() == io::ErrorKind::DirectoryNotEmpty {
                "it holds files that are not in the manifest".to_owned()
            } else {
                e.to_string()
            };
            summary.leave(run_id, reason);
        }
    }
    Ok(summary)
}

const NOT_A_PATH: &str = "this is not a path in the location";

/// Finds the location and keeps scans and plans away from it.
fn ready(catalog: &Catalog, label: &str) -> Result<(Place, LocationLock), ExecError> {
    let place = Place::at(catalog, label, 0)?;
    let lock = super::lock(catalog, &place.location)?;
    Ok((place, lock))
}

fn open_run(catalog: &Catalog, place: &Place, run_id: &str) -> Result<Listed, ExecError> {
    if let Some(plan) = Journal::open(catalog)?.unfinished_run(place.location.id, run_id)? {
        return Err(ExecError::Unfinished { plan });
    }
    Listed::read(&place.root, run_id)
        .map_err(|source| ExecError::Io {
            context: format!("cannot read the manifest of {run_id}"),
            source,
        })?
        .ok_or_else(|| ExecError::NoSuchRun {
            label: place.location.label.clone(),
            run_id: run_id.to_owned(),
        })
}

/// The paths in a manifest as written there, each once, with the path if it is a valid one.
struct Listed {
    paths: BTreeMap<String, Option<RelPath>>,
}

impl Listed {
    /// `None` if there is no such run.
    fn read(root: &Path, run: &str) -> io::Result<Option<Self>> {
        // The name comes from the user, and must not lead out of the quarantine.
        let mut parts = Path::new(run).components();
        let is_name = matches!(parts.next(), Some(Component::Normal(name)) if name == run);
        if !is_name || parts.next().is_some() {
            return Ok(None);
        }
        // A filesystem that ignores case would open the folder under other spellings too.
        if !names(root)?.iter().any(|name| name == run) {
            return Ok(None);
        }
        let mut text = Vec::new();
        match beneath::open(root, &run_folder(run).join(MANIFEST)) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            file => file?.read_to_end(&mut text)?,
        };
        // Lines cut off by a crash are left out: their files were not moved.
        let paths = text
            .split(|&b| b == b'\n')
            .filter_map(|line| serde_json::from_slice::<Line>(line).ok())
            .map(|line| {
                let path = raw_from_escaped(&line.path)
                    .and_then(|raw| RelPath::from_raw(PathEncoding::native(), raw).ok())
                    .filter(|path| !path.is_root() && !is_reserved_path(path.as_bytes()));
                (line.path, path)
            })
            .collect();
        Ok(Some(Self { paths }))
    }
}

fn native(path: &RelPath) -> Option<PathBuf> {
    path.to_native(Path::new("")).ok()
}

/// The quarantined file whose original path is `path`, with its folder and name.
fn find(root: &Path, run: &str, path: &RelPath) -> io::Result<Option<(Dir, OsString, Found)>> {
    let Some(path) = native(path) else {
        return Ok(None);
    };
    let folder = files_folder(run, path.parent().unwrap_or(Path::new("")));
    let name = path.file_name().unwrap_or_default();
    let dir = match Dir::open(root, &folder, false) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        dir => dir?,
    };
    let found = dir.stat(name)?;
    Ok(found
        .filter(|found| found.kind == EntryKind::File)
        .map(|found| (dir, name.to_owned(), found)))
}

fn restore(root: &Path, run: &str, path: &RelPath) -> io::Result<Option<FileState>> {
    let Some((from, name, found)) = find(root, run, path)? else {
        return Ok(None);
    };
    let folder = native(path).and_then(|path| Some(path.parent()?.to_path_buf()));
    let to = Dir::open(root, &folder.unwrap_or_default(), true)?;
    from.rename_new(&name, &to, &name)?;
    to.sync()?;
    from.sync()?;
    Ok(Some(FileState {
        size: found.size,
        mtime_ns: found.mtime_ns,
        // The manifest's digest is not proof: anyone could have changed the file since.
        digest: None,
    }))
}

/// Removes the emptied `folders` of a run, then its manifest and the run itself.
fn remove_folders(root: &Path, run: &str, folders: &BTreeSet<PathBuf>) -> io::Result<()> {
    let gone_or = |result: io::Result<()>| match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    // A folder sorts before the ones in it. What cannot be removed keeps `files` from being empty.
    for folder in folders.iter().rev() {
        let parent = files_folder(run, folder.parent().unwrap_or(Path::new("")));
        if let (Ok(dir), Some(name)) = (Dir::open(root, &parent, false), folder.file_name()) {
            dir.remove_dir(name).ok();
        }
    }
    let dir = Dir::open(root, &run_folder(run), false)?;
    gone_or(dir.remove_dir(OsStr::new("files")))?;
    gone_or(dir.remove_file(OsStr::new(MANIFEST)))?;
    drop(dir);
    let quarantine: PathBuf = [RESERVED_DIR, QUARANTINE].iter().collect();
    Dir::open(root, &quarantine, false)?.remove_dir(OsStr::new(run))
}
