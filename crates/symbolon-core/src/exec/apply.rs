//! Applying a plan's actions, one thread for each backup.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;

use super::copy::check_source;
use super::{Checkpoint, ExecError, ExecEvent, ExecOptions, ExecSummary, Place, StoppedSide};
use crate::beneath::{self, Dir};
use crate::catalog::{Catalog, CatalogError};
use crate::hash::HashAlgo;
use crate::pathkey::RelPath;
use crate::plan::journal::Journal;
use crate::plan::{
    Action, ActionFilter, ActionKind, ActionStatus, FileState, PlanError, PlanId, Plans,
};
use crate::query::Page;
use crate::scan::Control;
use crate::source::reserved::TEMP_PREFIX;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// What the threads of a run share.
pub(super) struct Run {
    pub(super) catalog: Catalog,
    pub(super) plan: PlanId,
    pub(super) id: String,
    pub(super) algo: HashAlgo,
    pub(super) sources: Vec<Place>,
    pub(super) options: ExecOptions,
    pub(super) control: Arc<Control>,
    pub(super) events: Sender<ExecEvent>,
    pub(super) progress: Progress,
}

#[derive(Default)]
pub(super) struct Progress {
    actions: AtomicU64,
    bytes: AtomicU64,
    reported: Mutex<Option<Instant>>,
}

/// Why an action was not done.
pub(super) enum Stop {
    /// A file is not as the plan recorded it.
    Skipped(String),
    Failed {
        context: &'static str,
        source: io::Error,
    },
    Cancelled,
    /// The journal could not be written, so going on would not be safe.
    Journal(PlanError),
    /// A test asked for the program to die here.
    Crashed,
}

impl From<PlanError> for Stop {
    fn from(error: PlanError) -> Self {
        Self::Journal(error)
    }
}

impl Run {
    /// Applies what is left of the plan to `backups`.
    pub(super) fn all(&self, backups: &[Place]) -> Result<ExecSummary, ExecError> {
        let results: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = backups
                .iter()
                .map(|place| scope.spawn(move || Side { run: self, place }.apply()))
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap_or(Err(ExecError::Panicked)))
                .collect()
        });
        let mut total = ExecSummary::default();
        for result in results {
            let side = result?;
            total.done += side.done;
            total.skipped += side.skipped;
            total.failed += side.failed;
            total.bytes += side.bytes;
            total.cancelled |= side.cancelled;
            total.stopped.extend(side.stopped);
        }
        Journal::open(&self.catalog)?.finish(self.plan)?;
        self.report(true);
        Ok(total)
    }

    fn emit(&self, event: ExecEvent) {
        self.events.try_send(event).ok();
    }

    fn report(&self, now: bool) {
        let mut reported = self
            .progress
            .reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if now || reported.is_none_or(|at| at.elapsed() >= PROGRESS_INTERVAL) {
            *reported = Some(Instant::now());
            self.emit(ExecEvent::Progress {
                actions: self.progress.actions.load(Ordering::Relaxed),
                bytes: self.progress.bytes.load(Ordering::Relaxed),
            });
        }
    }
}

/// One backup of a run.
pub(super) struct Side<'a> {
    pub(super) run: &'a Run,
    pub(super) place: &'a Place,
}

impl Side<'_> {
    pub(super) fn is_cancelled(&self) -> bool {
        self.run.control.is_cancelled()
    }

    pub(super) fn copied_bytes(&self, bytes: u64) {
        self.run.progress.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.run.report(false);
    }

    fn apply(&self) -> Result<ExecSummary, ExecError> {
        let run = self.run;
        let mut journal = Journal::open(&run.catalog)?;
        let plans = Plans::open(&run.catalog)?;
        let filter = ActionFilter::default()
            .side(self.place.side)
            .ticked(true)
            .kinds([ActionKind::Copy])
            .statuses([ActionStatus::Planned]);
        let mut summary = ExecSummary::default();
        let mut page = Page::first(500);
        loop {
            let actions = plans.actions(run.plan, &filter, &page)?;
            for action in &actions.items {
                if self.is_cancelled() {
                    summary.cancelled = true;
                    return Ok(summary);
                }
                if let Some(reason) = self.gone(action) {
                    self.give_up(reason, &mut summary);
                    return Ok(summary);
                }
                let (status, detail) = match self.copy(&mut journal, action) {
                    Ok(bytes) => {
                        summary.done += 1;
                        summary.bytes += bytes;
                        (ActionStatus::Done, None)
                    }
                    Err(Stop::Journal(error)) => return Err(error.into()),
                    Err(Stop::Crashed) => return Err(ExecError::Panicked),
                    Err(Stop::Cancelled) => {
                        journal.unchanged(action.id, ActionStatus::Planned, None)?;
                        summary.cancelled = true;
                        return Ok(summary);
                    }
                    Err(stop) => {
                        if let Some(reason) = self.hopeless(action, &stop) {
                            journal.unchanged(action.id, ActionStatus::Planned, None)?;
                            self.give_up(reason, &mut summary);
                            return Ok(summary);
                        }
                        let (status, detail) = match stop {
                            Stop::Failed { context, source } => {
                                summary.failed += 1;
                                (ActionStatus::Failed, format!("{context}: {source}"))
                            }
                            Stop::Skipped(detail) => {
                                summary.skipped += 1;
                                (ActionStatus::Skipped, detail)
                            }
                            Stop::Cancelled | Stop::Journal(_) | Stop::Crashed => continue,
                        };
                        journal.unchanged(action.id, status, Some(&detail))?;
                        (status, Some(detail))
                    }
                };
                run.progress.actions.fetch_add(1, Ordering::Relaxed);
                run.emit(ExecEvent::Action {
                    id: action.id,
                    status,
                    detail,
                });
                run.report(false);
            }
            match actions.next {
                Some(next) => page.after = Some(next),
                None => return Ok(summary),
            }
        }
    }

    fn give_up(&self, reason: String, summary: &mut ExecSummary) {
        let stopped = StoppedSide {
            label: self.place.location.label.clone(),
            reason,
        };
        self.run.emit(ExecEvent::SideStopped(stopped.clone()));
        summary.stopped.push(stopped);
    }

    fn source_of(&self, action: &Action) -> Option<&Place> {
        let side = action.source.as_ref()?.side;
        self.run.sources.iter().find(|place| place.side == side)
    }

    /// Why the backup, or the source of `action`, is no longer there.
    fn gone(&self, action: &Action) -> Option<String> {
        let catalog = &self.run.catalog;
        self.place
            .gone(catalog)
            .or_else(|| self.source_of(action)?.gone(catalog))
    }

    /// Why the actions after one that ended with `stop` would end the same way.
    fn hopeless(&self, action: &Action, stop: &Stop) -> Option<String> {
        if let Stop::Failed { context, source } = stop
            && matches!(
                source.kind(),
                io::ErrorKind::StorageFull
                    | io::ErrorKind::QuotaExceeded
                    | io::ErrorKind::ReadOnlyFilesystem
            )
        {
            return Some(format!("{context}: {source}"));
        }
        self.gone(action)
    }

    /// Copies one file and returns its size.
    fn copy(&self, journal: &mut Journal, action: &Action) -> Result<u64, Stop> {
        let corrupt = || {
            PlanError::from(CatalogError::Corrupt(format!(
                "source of plan action {}",
                action.id
            )))
        };
        let source = action.source.as_ref().ok_or_else(corrupt)?;
        let expected = source.state.as_ref().ok_or_else(corrupt)?;
        let from = self.source_of(action).ok_or_else(corrupt)?;
        let file =
            beneath::open(&from.root, &native(&source.path)?).map_err(|source| {
                match source.kind() {
                    io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::InvalidInput => {
                        Stop::Skipped("the source file is no longer there".into())
                    }
                    _ => Stop::Failed {
                        context: "cannot open the source file",
                        source,
                    },
                }
            })?;
        check_source(&file, expected)?;

        let target = native(&action.target.path)?;
        let folder = target.parent().unwrap_or(Path::new(""));
        let name = target.file_name().unwrap_or_default();
        self.check_vacant(folder, name)?;

        let temp = format!("{TEMP_PREFIX}{}-{}", self.run.id, action.id);
        journal.started(action.id, &temp)?;
        self.checkpoint(Checkpoint::Started)?;
        let dir = Dir::open(&self.place.root, folder, true).map_err(|source| Stop::Failed {
            context: "cannot open the folder in the backup",
            source,
        })?;
        let temp = OsString::from(temp);
        let result = self
            .copy_verified(&file, expected, &dir, &temp)
            .and_then(|new| self.publish(journal, action, &dir, &temp, name, new));
        let new = match result {
            Ok(new) => new,
            Err(Stop::Crashed) => return Err(Stop::Crashed),
            Err(stop) => {
                // If this fails, the name starts with Symbolon's prefix, so scans leave it out.
                dir.remove_file(&temp).ok();
                return Err(stop);
            }
        };
        journal.written(action.id, self.place.location.id, &action.target.path, &new)?;
        Ok(new.size)
    }

    fn check_vacant(&self, folder: &Path, name: &OsStr) -> Result<(), Stop> {
        let found = match Dir::open(&self.place.root, folder, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            dir => dir.and_then(|dir| dir.stat(name)),
        };
        match found {
            Ok(None) => Ok(()),
            Ok(Some(_)) => Err(taken()),
            Err(source) => Err(Stop::Failed {
                context: "cannot look at the destination",
                source,
            }),
        }
    }

    /// Gives the verified file `temp` its name.
    fn publish(
        &self,
        journal: &Journal,
        action: &Action,
        dir: &Dir,
        temp: &OsStr,
        name: &OsStr,
        mut new: FileState,
    ) -> Result<FileState, Stop> {
        journal.copied(action.id, &new)?;
        self.checkpoint(Checkpoint::Copied)?;
        journal.step(action.id, ActionStatus::Publishing)?;
        self.checkpoint(Checkpoint::Publishing)?;
        dir.rename_new(temp, dir, name).map_err(|source| {
            if source.kind() == io::ErrorKind::AlreadyExists {
                return taken();
            }
            Stop::Failed {
                context: "cannot give the copy its name",
                source,
            }
        })?;
        self.checkpoint(Checkpoint::Published)?;
        dir.sync().map_err(|source| Stop::Failed {
            context: "cannot write the folder to the disk",
            source,
        })?;
        // Some filesystems round the time only when the file is closed.
        if let Ok(Some(found)) = dir.stat(name) {
            new.mtime_ns = found.mtime_ns;
        }
        Ok(new)
    }
}

fn taken() -> Stop {
    Stop::Skipped("there is already something at the destination".into())
}

fn native(path: &RelPath) -> Result<PathBuf, Stop> {
    path.to_native(Path::new(""))
        .map_err(|e| PlanError::from(CatalogError::Corrupt(e.to_string())).into())
}
