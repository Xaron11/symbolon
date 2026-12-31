//! Applying plans to local and mounted locations (ADR-0028).
//!
//! [`Executor::start`] applies the ticked actions of a [plan](crate::plan) on background threads,
//! one for each backup, and returns an [`ExecHandle`] that streams [`ExecEvent`]s and can cancel.
//! Files are copied under a temporary name, read back and compared before they get their own
//! name, and nothing is ever replaced: old versions and removed files move to
//! `.symbolon/quarantine/` in the backup. The plan's actions record each step before it is taken.

mod action;
mod apply;
mod copy;
mod marker;
mod quarantine;
mod recover;
mod undo;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::Receiver;

use crate::catalog::{Catalog, CatalogError, Location, LocationId, Whereabouts};
use crate::plan::journal::{Journal, Mode, Pending, Stamp};
use crate::plan::{ActionStatus, PlanError, PlanId, PlanInfo, PlanStatus, PlanTotals, Plans, Role};
use crate::scan::Control;
use crate::scan::lock::LocationLock;

pub(crate) use self::marker::read_marker;
pub use self::quarantine::{
    LeftFile, QuarantineRun, QuarantineSummary, QuarantinedFile, empty_quarantine,
    quarantine_files, quarantine_runs, restore_run, unfinished_run,
};

const EVENT_BUFFER: usize = 1024;

/// Errors from applying plans. Problems with single files are [`ExecEvent::Action`]s instead.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ExecError {
    /// The catalog cannot be read or written, or a location of the plan was removed from it.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// The plan cannot be read, or its progress cannot be recorded.
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// Nothing identifies the backup yet: it has no device fingerprint and was never written to.
    /// Ask whether `root` is the right folder, then pass [`ExecOptions::confirmed`].
    #[error("confirm that {} is really the location {label:?}: nothing on it says so", root.display())]
    NeedsConfirmation {
        /// The backup's label.
        label: String,
        /// Its folder.
        root: PathBuf,
    },
    /// A location is not at its recorded place.
    #[error("location {label:?} is not at its recorded place")]
    NotHere {
        /// The location's label.
        label: String,
        /// What was found instead.
        whereabouts: Whereabouts,
    },
    /// The backup is being scanned or written to, in this process or another one.
    #[error("location {label:?} is already being scanned or written to")]
    Busy {
        /// The backup's label.
        label: String,
    },
    /// The plan has no ticked actions left, or none that could be undone.
    #[error("nothing is left to do for the plan")]
    NothingToDo,
    /// The plan was discarded or undone.
    #[error("plan {0} can no longer be applied")]
    NotDraft(PlanId),
    /// Other changes are ticked than those the user agreed to; see [`ExecOptions::agreed`].
    #[error("plan {0} was changed meanwhile; look at it again")]
    PlanChanged(PlanId),
    /// The location's quarantine has no run of this name.
    #[error("the quarantine of {label:?} has no run {run_id:?}")]
    NoSuchRun {
        /// The location's label.
        label: String,
        /// The name as given.
        run_id: String,
    },
    /// The quarantined files belong to a plan that stopped halfway and may still need them.
    #[error("plan {plan} is not finished; continue or undo it first")]
    Unfinished {
        /// The plan.
        plan: PlanId,
    },
    /// A filesystem error.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        source: io::Error,
    },
    /// A thread died; the plan can be continued.
    #[error("applying the plan stopped unexpectedly")]
    Panicked,
}

/// A step of an action, for tests that interfere with it.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Checkpoint {
    /// The action is recorded as started.
    Started,
    /// The temporary file is written, but not flushed.
    TempWritten,
    /// It was read back and is right.
    TempVerified,
    /// That is recorded.
    Copied,
    /// The old file is about to be quarantined.
    Displacing,
    /// It is in quarantine.
    Displaced,
    /// The new file is about to get its name.
    Publishing,
    /// It has its name, which is not recorded yet.
    Published,
    /// A folder that the plan created is about to be removed if it is empty. The label is that of
    /// the backup.
    RemovingFolder,
    /// What closed plans left halfway in the backup is about to be settled.
    Settling,
    /// Every action was handled, but the plan is not marked as finished. The label is empty.
    Finishing,
}

/// What a test makes happen at a [`Checkpoint`].
#[doc(hidden)]
#[derive(Debug)]
pub enum Fault {
    /// The step fails.
    Error(io::Error),
    /// The program dies: nothing is cleaned up or recorded.
    Crash,
}

type CheckpointFn = dyn Fn(&str, Checkpoint) -> Result<(), Fault> + Send + Sync;

/// Options for [`Executor::start`].
#[derive(Clone, Default)]
pub struct ExecOptions {
    confirmed: Vec<String>,
    agreed: Option<Stamp>,
    checkpoint: Option<Arc<CheckpointFn>>,
}

impl fmt::Debug for ExecOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecOptions")
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

impl ExecOptions {
    /// The user confirmed that the backup `label` is at the right folder; see
    /// [`ExecError::NeedsConfirmation`].
    #[must_use]
    pub fn confirmed(mut self, label: impl Into<String>) -> Self {
        self.confirmed.push(label.into());
        self
    }

    /// Only apply the plan if exactly the actions that `remaining` was read from are left.
    /// Otherwise [`Executor::start`] fails with [`ExecError::PlanChanged`].
    #[must_use]
    pub fn agreed(mut self, remaining: &Remaining) -> Self {
        self.agreed = Some(remaining.stamp.clone());
        self
    }

    /// Calls `checkpoint` with the backup's label at each step.
    #[doc(hidden)]
    #[must_use]
    pub fn checkpoint(
        mut self,
        checkpoint: impl Fn(&str, Checkpoint) -> Result<(), Fault> + Send + Sync + 'static,
    ) -> Self {
        self.checkpoint = Some(Arc::new(checkpoint));
        self
    }
}

/// What applying a plan would still do. See [`Executor::remaining`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Remaining {
    /// Ticked actions that are left, per backup and kind.
    pub totals: Vec<PlanTotals>,
    stamp: Stamp,
}

/// A backup that was given up on; its remaining actions stay planned.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoppedSide {
    /// The backup's label.
    pub label: String,
    /// Why, for example that its disk is full.
    pub reason: String,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ExecSummary {
    /// Actions finished.
    pub done: u64,
    /// Actions left alone because a file was not as the plan recorded it.
    pub skipped: u64,
    /// Actions that failed.
    pub failed: u64,
    /// Bytes of the files copied.
    pub bytes: u64,
    /// Files copied without the permissions that the plan asks for, because the backup cannot
    /// store them.
    pub without_permissions: u64,
    /// Whether it was cancelled.
    pub cancelled: bool,
    /// Backups that were given up on.
    pub stopped: Vec<StoppedSide>,
    /// Empty folders that undoing could not remove, as `label:path`.
    pub left_folders: Vec<LeftFile>,
}

/// Something that happened while applying a plan. Delivery is best-effort except for
/// [`ExecEvent::Started`] and [`ExecEvent::Finished`]; the plan's actions hold every result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExecEvent {
    /// The first event: what is to be done.
    Started {
        /// Actions.
        actions: u64,
        /// Bytes to copy.
        bytes: u64,
    },
    /// Periodic progress.
    Progress {
        /// Actions handled so far.
        actions: u64,
        /// Bytes copied so far.
        bytes: u64,
    },
    /// An action was handled.
    Action {
        /// Its [`Action::id`](crate::plan::Action::id).
        id: i64,
        /// How it ended.
        status: ActionStatus,
        /// Why it was skipped or failed.
        detail: Option<String>,
    },
    /// A backup was given up on.
    SideStopped(StoppedSide),
    /// The run ended; always the last event unless it failed with an error.
    Finished(ExecSummary),
}

/// Applies plans. See the module documentation.
#[derive(Debug, Clone, Copy)]
pub struct Executor;

impl Executor {
    /// Applies the ticked actions of `plan`, or continues a run that stopped early.
    ///
    /// Every location is checked before anything is written. A backup written to for the first
    /// time gets an ID file, by which it is recognized later.
    ///
    /// # Errors
    ///
    /// [`ExecError::NothingToDo`] or [`ExecError::NotDraft`] for a plan that cannot be applied,
    /// [`ExecError::NotHere`], [`ExecError::NeedsConfirmation`] or [`ExecError::Busy`] for a
    /// location that is not ready, [`ExecError::Io`] if the ID file cannot be written, or a
    /// catalog error. Errors after that are returned by [`ExecHandle::wait`].
    pub fn start(
        catalog: &Catalog,
        plan: PlanId,
        options: ExecOptions,
    ) -> Result<ExecHandle, ExecError> {
        launch(catalog, plan, options, Mode::Apply)
    }

    /// Takes back what applying `plan` did, or continues an undo that stopped early.
    ///
    /// Old versions, moved and removed files return to their places, and copied files move to
    /// quarantine. Files that changed since then are left alone. Folders that
    /// the plan created are removed if they are empty. A plan that is
    /// being undone cannot be applied again, also if it had stopped before doing anything.
    ///
    /// # Errors
    ///
    /// Like [`Executor::start`]; [`ExecError::NothingToDo`] if the plan was never applied.
    pub fn undo(
        catalog: &Catalog,
        plan: PlanId,
        options: ExecOptions,
    ) -> Result<ExecHandle, ExecError> {
        launch(catalog, plan, options, Mode::Undo)
    }
}

fn launch(
    catalog: &Catalog,
    plan: PlanId,
    options: ExecOptions,
    mode: Mode,
) -> Result<ExecHandle, ExecError> {
    let journal = Journal::open(catalog)?;
    let plans = Plans::open(catalog)?;
    let (info, pending) = startable(&plans, &journal, plan, mode)?;

    let (mut backups, locks) = lock_backups(catalog, &info, &pending, &options)?;
    let sources = match mode {
        Mode::Apply => journal.sources(plan)?,
        Mode::Undo => Vec::new(),
    };
    let sources = sources
        .into_iter()
        .map(|side| Place::find(catalog, &info, side))
        .collect::<Result<Vec<_>, _>>()?;
    // Another process may have dealt with the plan just before the locks were taken.
    let (info, mut pending) = startable(&plans, &journal, plan, mode)?;
    pending.retain(|left| {
        backups
            .iter()
            .flatten()
            .any(|place| place.side == left.side)
    });

    if mode == Mode::Apply {
        for place in backups.iter_mut().flatten() {
            place.location = catalog.location(&place.location.label)?;
            marker::ensure_marker(catalog, &place.location, &place.root)?;
            place.location = catalog.location(&place.location.label)?;
        }
    }
    let id = journal
        .begin(plan, mode, options.agreed.as_ref())?
        .ok_or(ExecError::PlanChanged(plan))?;

    let (sender, events) = crossbeam_channel::bounded(EVENT_BUFFER);
    let control = Arc::new(Control::default());
    let bytes = match mode {
        Mode::Apply => pending.iter().map(|side| side.bytes).sum(),
        Mode::Undo => 0,
    };
    sender
        .send(ExecEvent::Started {
            actions: pending.iter().map(|side| side.actions).sum(),
            bytes,
        })
        .ok();
    let run = apply::Run {
        mode,
        catalog: catalog.clone(),
        id,
        plan,
        algo: info.hash_algo,
        permissions: info.permissions,
        sources,
        options,
        control: Arc::clone(&control),
        events: sender.clone(),
        progress: apply::Progress::default(),
    };
    let thread = std::thread::Builder::new()
        .name(format!("symbolon-apply-{plan}"))
        .spawn(move || {
            let result = run.all(&backups);
            drop(locks);
            if let Ok(summary) = &result {
                // Waits for room: the work is done and the backups are free.
                sender.send(ExecEvent::Finished(summary.clone())).ok();
            }
            result
        })
        .map_err(|source| ExecError::Io {
            context: "cannot start a thread".to_owned(),
            source,
        })?;
    Ok(ExecHandle {
        events,
        control,
        thread,
    })
}

/// The backups with something left, grouped by location, and the lock of each location.
fn lock_backups(
    catalog: &Catalog,
    info: &PlanInfo,
    pending: &[Pending],
    options: &ExecOptions,
) -> Result<(Vec<Vec<Place>>, Vec<LocationLock>), ExecError> {
    // Several folders of one location share its lock and take turns.
    let mut backups: Vec<Vec<Place>> = Vec::new();
    let mut locks = Vec::new();
    let mut missing = None;
    for side in pending {
        let place = match Place::find(catalog, info, side.side) {
            // A closed plan goes on where it can, because the rest may never come back.
            Err(error @ ExecError::NotHere { .. }) if info.closed => {
                missing = Some(error);
                continue;
            }
            place => place?,
        };
        if let Some(places) = backups
            .iter_mut()
            .find(|places| places.iter().any(|p| p.location.id == place.location.id))
        {
            places.push(place);
            continue;
        }
        let label = &place.location.label;
        if needs_confirmation(&place.location) && !options.confirmed.contains(label) {
            return Err(ExecError::NeedsConfirmation {
                label: label.clone(),
                root: place.root,
            });
        }
        locks.push(lock(catalog, &place.location)?);
        backups.push(vec![place]);
    }
    if backups.is_empty()
        && let Some(error) = missing
    {
        return Err(error);
    }
    Ok((backups, locks))
}

impl Executor {
    /// What [`Executor::start`] would still do for `plan`: nothing for a plan that cannot be applied,
    /// and nothing on backups that were removed from the catalog.
    ///
    /// # Errors
    ///
    /// A catalog error.
    pub fn remaining(catalog: &Catalog, plan: PlanId) -> Result<Remaining, ExecError> {
        let journal = Journal::open(catalog)?;
        journal.finish()?;
        // The stamp comes first: if the plan changes in between, it is not the one that was shown.
        let stamp = journal.stamp(plan)?;
        let totals = match Plans::open(catalog)?.get(plan)?.status {
            PlanStatus::Draft | PlanStatus::Applying => journal.left(plan, Mode::Apply)?,
            _ => Vec::new(),
        };
        Ok(Remaining { totals, stamp })
    }

    /// The actions that [`Executor::undo`] would still take back, per backup and kind.
    ///
    /// # Errors
    ///
    /// A catalog error.
    pub fn undoable(catalog: &Catalog, plan: PlanId) -> Result<Vec<PlanTotals>, ExecError> {
        Ok(Journal::open(catalog)?.left(plan, Mode::Undo)?)
    }

    /// Gives up on finishing a plan that stopped early, for example because a drive is lost. What
    /// was done stays and what was not started is skipped, so the plan no longer keeps others from
    /// being made. It can still be undone, on the backups that are there.
    ///
    /// A file that was being written is dealt with before the next plan writes to its backup. A
    /// plan that was being undone stays so, and undoing it can be continued.
    ///
    /// # Errors
    ///
    /// [`ExecError::NothingToDo`] for a plan that did not stop halfway or is closed already,
    /// [`ExecError::Busy`] while it runs, [`ExecError::Io`] if a backup's lock file cannot be
    /// used, or a catalog error.
    pub fn close(catalog: &Catalog, plan: PlanId) -> Result<(), ExecError> {
        let journal = Journal::open(catalog)?;
        let plans = Plans::open(catalog)?;
        let stopped = || -> Result<PlanInfo, ExecError> {
            journal.finish()?;
            let info = plans.get(plan)?;
            let halfway = matches!(info.status, PlanStatus::Applying | PlanStatus::Undoing);
            if halfway && !info.closed {
                Ok(info)
            } else {
                Err(ExecError::NothingToDo)
            }
        };
        let info = stopped()?;
        let mut locked: Vec<(LocationId, LocationLock)> = Vec::new();
        for side in info.sides.iter().filter(|side| side.role == Role::Backup) {
            let Some(id) = side.location else { continue };
            if locked.iter().all(|(other, _)| *other != id) {
                let location = catalog.location(&side.label)?;
                locked.push((id, lock(catalog, &location)?));
            }
        }
        // It may have been finished just before the locks were taken.
        stopped()?;
        Ok(journal.close(plan)?)
    }

    /// Plans that were started and have actions left, newest first: they stopped early, or are
    /// being applied right now. [`Executor::start`] continues them. Closed ones are left out.
    ///
    /// # Errors
    ///
    /// A catalog error.
    pub fn unfinished(catalog: &Catalog) -> Result<Vec<PlanId>, ExecError> {
        Ok(Journal::open(catalog)?.unfinished()?)
    }
}

/// Whether nothing identifies `location` yet, so that applying a plan to it for the first time
/// needs [`ExecOptions::confirmed`].
pub fn needs_confirmation(location: &Location) -> bool {
    location.fingerprint.is_none() && location.marker.is_none()
}

/// Free space for new files on the filesystem of `root`, in bytes; `None` if unknown.
pub fn free_space(root: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let stat = rustix::fs::statvfs(root).ok()?;
        Some(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
}

/// The plan and what is left to do, if it can be applied or undone.
fn startable(
    plans: &Plans,
    journal: &Journal,
    plan: PlanId,
    mode: Mode,
) -> Result<(PlanInfo, Vec<Pending>), ExecError> {
    journal.finish()?;
    let info = plans.get(plan)?;
    match (mode, info.status) {
        (Mode::Apply, PlanStatus::Draft | PlanStatus::Applying)
        | (Mode::Undo, PlanStatus::Applying | PlanStatus::Applied | PlanStatus::Undoing) => {}
        (Mode::Apply, PlanStatus::Applied) | (Mode::Undo, _) => {
            return Err(ExecError::NothingToDo);
        }
        (Mode::Apply, PlanStatus::Undoing | PlanStatus::Undone | PlanStatus::Discarded) => {
            return Err(ExecError::NotDraft(plan));
        }
    }
    let pending = journal.pending(plan, mode)?;
    // Undoing a plan that did nothing yet is how to drop it.
    if pending.is_empty() && !(mode == Mode::Undo && info.status == PlanStatus::Applying) {
        return Err(ExecError::NothingToDo);
    }
    Ok((info, pending))
}

fn lock(catalog: &Catalog, location: &Location) -> Result<LocationLock, ExecError> {
    let label = &location.label;
    LocationLock::try_acquire(catalog, location)
        .map_err(|source| ExecError::Io {
            context: format!("cannot lock location {label:?}"),
            source,
        })?
        .ok_or_else(|| ExecError::Busy {
            label: label.clone(),
        })
}

/// A side of the plan and where its files are.
#[derive(Debug)]
struct Place {
    side: usize,
    location: Location,
    root: PathBuf,
}

impl Place {
    fn find(catalog: &Catalog, info: &PlanInfo, side: usize) -> Result<Self, ExecError> {
        let corrupt = || CatalogError::Corrupt(format!("side {side} of plan {}", info.id));
        let planned = info.sides.get(side).ok_or_else(corrupt)?;
        if planned.location.is_none() {
            return Err(CatalogError::LocationNotFound(planned.label.clone()).into());
        }
        Self::at(catalog, &planned.label, side)
    }

    fn at(catalog: &Catalog, label: &str, side: usize) -> Result<Self, ExecError> {
        let location = catalog.location(label)?;
        match catalog.locate_location(&location)? {
            Whereabouts::Here(root) => Ok(Self {
                side,
                location,
                root,
            }),
            whereabouts => Err(ExecError::NotHere {
                label: location.label,
                whereabouts,
            }),
        }
    }

    /// Why the files are no longer where they were found; `None` if they are.
    fn gone(&self, catalog: &Catalog) -> Option<String> {
        match catalog.locate_location(&self.location) {
            Ok(Whereabouts::Here(root)) if root == self.root => None,
            Ok(_) => Some(format!(
                "location {:?} is no longer at {}",
                self.location.label,
                self.root.display()
            )),
            Err(error) => Some(error.to_string()),
        }
    }
}

/// A plan being applied.
///
/// A client that stops reading never slows the run down: events that do not fit in the buffer are
/// dropped, except [`ExecEvent::Finished`], which waits for the client to read or drop the
/// receiver.
#[derive(Debug)]
pub struct ExecHandle {
    events: Receiver<ExecEvent>,
    control: Arc<Control>,
    thread: JoinHandle<Result<ExecSummary, ExecError>>,
}

impl ExecHandle {
    /// Events from the run, ending with [`ExecEvent::Finished`].
    pub fn events(&self) -> &Receiver<ExecEvent> {
        &self.events
    }

    /// Asks the run to stop. The files being copied are cleaned up, and the remaining actions stay
    /// planned, so [`Executor::start`] can continue.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Waits for the run to end, discarding events not yet read.
    ///
    /// # Errors
    ///
    /// The error that stopped the run; see [`ExecError`].
    pub fn wait(self) -> Result<ExecSummary, ExecError> {
        let Self { events, thread, .. } = self;
        drop(events);
        thread.join().map_err(|_| ExecError::Panicked)?
    }
}
