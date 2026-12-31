//! Applying a plan's actions, one thread for each backup.

use std::cell::Cell;
use std::io;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;

use super::recover::Settled;
use super::{
    Checkpoint, ExecError, ExecEvent, ExecOptions, ExecSummary, LeftFile, Place, StoppedSide,
};
use crate::catalog::Catalog;
use crate::hash::HashAlgo;
use crate::plan::journal::{CLOSED, Journal, Mode};
use crate::plan::{Action, ActionFilter, ActionStatus, PlanError, PlanId, PlanStatus, Plans};
use crate::query::Page;
use crate::scan::Control;

/// Actions read from the catalog at once.
const BATCH: u32 = 500;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// What the threads of a run share.
pub(super) struct Run {
    pub(super) mode: Mode,
    pub(super) catalog: Catalog,
    pub(super) plan: PlanId,
    pub(super) id: String,
    pub(super) algo: HashAlgo,
    pub(super) permissions: bool,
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
    /// Nothing was changed, and going on with this backup makes no sense.
    Hopeless(String),
    /// It could be neither finished nor taken back. Its status stays, for recovery to look at.
    Unsettled(String),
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
    /// Applies or undoes what is left of the plan on `backups`, grouped by location.
    pub(super) fn all(&self, backups: &[Vec<Place>]) -> Result<ExecSummary, ExecError> {
        let results: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = backups
                .iter()
                .map(|places| {
                    scope.spawn(move || {
                        // Before anything else is written there.
                        if let Some(place) = places.first()
                            && let Err(error) = self.settle_closed(place)
                        {
                            return vec![Err(error)];
                        }
                        let sides = places.iter().map(|place| Side::new(self, place).work());
                        sides.collect::<Vec<_>>()
                    })
                })
                .collect();
            threads
                .into_iter()
                .flat_map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|_| vec![Err(ExecError::Panicked)])
                })
                .collect()
        });
        let mut total = ExecSummary::default();
        for result in results {
            let side = result?;
            total.done += side.done;
            total.skipped += side.skipped;
            total.failed += side.failed;
            total.bytes += side.bytes;
            total.without_permissions += side.without_permissions;
            total.cancelled |= side.cancelled;
            total.stopped.extend(side.stopped);
            total.left_folders.extend(side.left_folders);
        }
        if let Some(checkpoint) = &self.options.checkpoint
            && checkpoint("", Checkpoint::Finishing).is_err()
        {
            return Err(ExecError::Panicked);
        }
        Journal::open(&self.catalog)?.finish()?;
        self.report(true);
        Ok(total)
    }

    /// Settles what closed plans left halfway in the location of `place`. What cannot be settled
    /// now is left for the next time.
    fn settle_closed(&self, place: &Place) -> Result<(), ExecError> {
        let mut journal = Journal::open(&self.catalog)?;
        let halfway = journal.closed_halfway(place.location.id)?;
        if halfway.is_empty() {
            return Ok(());
        }
        if let Err(Stop::Crashed) = Side::new(self, place).checkpoint(Checkpoint::Settling) {
            return Err(ExecError::Panicked);
        }
        let plans = Plans::open(&self.catalog)?;
        for (plan, side) in halfway.into_iter().filter(|(plan, _)| *plan != self.plan) {
            let info = plans.get(plan)?;
            let run = Self {
                mode: Mode::Apply,
                catalog: self.catalog.clone(),
                plan,
                id: info.run_id.unwrap_or_default(),
                algo: info.hash_algo,
                permissions: info.permissions,
                sources: Vec::new(),
                options: ExecOptions::default(),
                control: Arc::clone(&self.control),
                // Nobody waits for news of that plan.
                events: crossbeam_channel::bounded(0).0,
                progress: Progress::default(),
            };
            let place = Place {
                side,
                location: place.location.clone(),
                root: place.root.clone(),
            };
            let (status, detail) = if info.status == PlanStatus::Undoing {
                (ActionStatus::Planned, None)
            } else {
                (ActionStatus::Skipped, Some(CLOSED))
            };
            Side::new(&run, &place).settle_all(&plans, &mut journal, status, detail)?;
        }
        Ok(journal.finish()?)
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
    /// Files copied without their permissions.
    pub(super) without_permissions: Cell<u64>,
}

impl<'a> Side<'a> {
    const fn new(run: &'a Run, place: &'a Place) -> Self {
        Self {
            run,
            place,
            without_permissions: Cell::new(0),
        }
    }
}

impl Side<'_> {
    pub(super) fn is_cancelled(&self) -> bool {
        self.run.control.is_cancelled()
    }

    pub(super) fn copied_bytes(&self, bytes: u64) {
        self.run.progress.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.run.report(false);
    }

    fn work(&self) -> Result<ExecSummary, ExecError> {
        let mut journal = Journal::open(&self.run.catalog)?;
        let plans = Plans::open(&self.run.catalog)?;
        let mut summary = ExecSummary::default();
        match self.run.mode {
            Mode::Apply => self.apply(&plans, &mut journal, &mut summary)?,
            Mode::Undo => self.undo(&plans, &mut journal, &mut summary)?,
        }
        summary.without_permissions = self.without_permissions.get();
        Ok(summary)
    }

    fn apply(
        &self,
        plans: &Plans,
        journal: &mut Journal,
        summary: &mut ExecSummary,
    ) -> Result<(), ExecError> {
        let filter = ActionFilter::default()
            .side(self.place.side)
            .ticked(true)
            .statuses(ActionStatus::UNFINISHED);
        let mut page = Page::first(BATCH);
        loop {
            let actions = plans.actions(self.run.plan, &filter, &page)?;
            for action in &actions.items {
                if self.turn(journal, action, summary)?.is_break() {
                    return Ok(());
                }
            }
            match actions.next {
                Some(next) => page.after = Some(next),
                None => return Ok(()),
            }
        }
    }

    /// Settles the actions that are halfway; `status` is for those that turn out not to be done.
    fn settle_all(
        &self,
        plans: &Plans,
        journal: &mut Journal,
        status: ActionStatus,
        detail: Option<&str>,
    ) -> Result<(), ExecError> {
        let filter = ActionFilter::default()
            .side(self.place.side)
            .statuses(ActionStatus::HALFWAY);
        let mut page = Page::first(BATCH);
        loop {
            let actions = plans.actions(self.run.plan, &filter, &page)?;
            for action in &actions.items {
                let settled = self.settle(journal, action);
                // Where the drive was, everything looks as if it was never started.
                if matches!(settled, Ok(Settled::Undone) | Err(Stop::Skipped(_)))
                    && self.place.gone(&self.run.catalog).is_some()
                {
                    return Ok(());
                }
                match settled {
                    Ok(Settled::Undone) => journal.unchanged(action.id, status, detail)?,
                    Err(Stop::Skipped(reason)) => {
                        journal.unchanged(action.id, ActionStatus::Skipped, Some(&reason))?;
                    }
                    Err(Stop::Journal(error)) => return Err(error.into()),
                    // Done is recorded already, and anything else is tried again another time.
                    Ok(Settled::Done(_)) | Err(_) => {}
                }
            }
            match actions.next {
                Some(next) => page.after = Some(next),
                None => return Ok(()),
            }
        }
    }

    /// The newest action first, because a later one may use a path that an earlier one freed.
    fn undo(
        &self,
        plans: &Plans,
        journal: &mut Journal,
        summary: &mut ExecSummary,
    ) -> Result<(), ExecError> {
        let mut before = i64::MAX;
        loop {
            let actions = plans.undoable(self.run.plan, self.place.side, before, BATCH)?;
            let Some((last, _)) = actions.last() else {
                return self.remove_folders(journal, summary);
            };
            before = *last;
            for (_, action) in &actions {
                if self.turn(journal, action, summary)?.is_break() {
                    return Ok(());
                }
            }
        }
    }

    /// Removes the folders that the plan created, except those that are in use by now.
    fn remove_folders(
        &self,
        journal: &mut Journal,
        summary: &mut ExecSummary,
    ) -> Result<(), ExecError> {
        let (plan, side) = (self.run.plan, self.place.side);
        let location = &self.place.location;
        for folder in journal.folders(plan, side, location.path_encoding)? {
            if self.is_cancelled() {
                summary.cancelled = true;
                return Ok(());
            }
            if let Some(reason) = self.place.gone(&self.run.catalog) {
                self.stop_side(reason, summary);
                return Ok(());
            }
            if let Err(Stop::Crashed) = self.checkpoint(Checkpoint::RemovingFolder) {
                return Err(ExecError::Panicked);
            }
            let removed = self.remove_folder(&folder);
            // It is also not found, or not removable, when the drive just went away.
            if let Some(reason) = self.place.gone(&self.run.catalog) {
                self.stop_side(reason, summary);
                return Ok(());
            }
            let removed = removed.unwrap_or_else(|error| {
                summary.left_folders.push(LeftFile {
                    path: format!("{}:{}", location.label, folder.key()),
                    reason: error.to_string(),
                });
                false
            });
            journal.folder_settled(plan, side, location.id, &folder, removed)?;
        }
        Ok(())
    }

    /// Deals with one action; breaks if the ones after it must wait for another run.
    fn turn(
        &self,
        journal: &mut Journal,
        action: &Action,
        summary: &mut ExecSummary,
    ) -> Result<ControlFlow<()>, ExecError> {
        let run = self.run;
        if self.is_cancelled() {
            summary.cancelled = true;
            return Ok(ControlFlow::Break(()));
        }
        if let Some(reason) = self.gone(action) {
            return Ok(self.give_up(reason, summary));
        }
        let result = match run.mode {
            Mode::Apply => self.apply_action(journal, action).map(Some),
            Mode::Undo => self.undo_action(journal, action),
        };
        let (status, detail) = match result {
            // It had not been done, so there was nothing to undo.
            Ok(None) => return Ok(ControlFlow::Continue(())),
            Ok(Some(bytes)) => {
                summary.done += 1;
                summary.bytes += bytes;
                let status = match run.mode {
                    Mode::Apply => ActionStatus::Done,
                    Mode::Undo => ActionStatus::Undone,
                };
                (status, None)
            }
            Err(Stop::Failed { context, source }) => {
                summary.failed += 1;
                (ActionStatus::Failed, Some(format!("{context}: {source}")))
            }
            Err(Stop::Skipped(detail)) => {
                summary.skipped += 1;
                (ActionStatus::Skipped, Some(detail))
            }
            Err(Stop::Unsettled(reason) | Stop::Hopeless(reason)) => {
                return Ok(self.give_up(reason, summary));
            }
            Err(Stop::Cancelled) => {
                summary.cancelled = true;
                return Ok(ControlFlow::Break(()));
            }
            Err(Stop::Journal(error)) => return Err(error.into()),
            Err(Stop::Crashed) => return Err(ExecError::Panicked),
        };
        if let Some(detail) = &detail {
            match run.mode {
                Mode::Apply => journal.unchanged(action.id, status, Some(detail))?,
                // What failed is still done, so that it can be tried again.
                Mode::Undo if status == ActionStatus::Failed => {
                    journal.kept(action.id, ActionStatus::Done, detail)?;
                }
                Mode::Undo => journal.kept(action.id, status, detail)?,
            }
        }
        run.progress.actions.fetch_add(1, Ordering::Relaxed);
        run.emit(ExecEvent::Action {
            id: action.id,
            status,
            detail,
        });
        run.report(false);
        Ok(ControlFlow::Continue(()))
    }

    /// Finishes what an earlier run left of `action`, or does it from the start.
    fn apply_action(&self, journal: &mut Journal, action: &Action) -> Result<u64, Stop> {
        if action.status != ActionStatus::Planned {
            match self.settle(journal, action)? {
                Settled::Done(bytes) => return Ok(bytes),
                Settled::Undone => journal.unchanged(action.id, ActionStatus::Planned, None)?,
            }
        }
        let result = self
            .perform(journal, action)
            .map_err(|stop| self.unless_hopeless(action, stop));
        if let Err(Stop::Cancelled | Stop::Hopeless(_)) = &result {
            journal.unchanged(action.id, ActionStatus::Planned, None)?;
        }
        result
    }

    fn give_up(&self, reason: String, summary: &mut ExecSummary) -> ControlFlow<()> {
        self.stop_side(reason, summary);
        ControlFlow::Break(())
    }

    fn stop_side(&self, reason: String, summary: &mut ExecSummary) {
        let stopped = StoppedSide {
            label: self.place.location.label.clone(),
            reason,
        };
        self.run.emit(ExecEvent::SideStopped(stopped.clone()));
        summary.stopped.push(stopped);
    }

    pub(super) fn source_of(&self, action: &Action) -> Option<&Place> {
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

    /// `stop`, or [`Stop::Hopeless`] if the actions after this one would end the same way.
    pub(super) fn unless_hopeless(&self, action: &Action, stop: Stop) -> Stop {
        match &stop {
            Stop::Failed { context, source }
                if matches!(
                    source.kind(),
                    io::ErrorKind::StorageFull
                        | io::ErrorKind::QuotaExceeded
                        | io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                Stop::Hopeless(format!("{context}: {source}"))
            }
            Stop::Failed { .. } | Stop::Skipped(_) => {
                self.gone(action).map_or(stop, Stop::Hopeless)
            }
            _ => stop,
        }
    }
}
