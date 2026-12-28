//! Plans being applied or undone: started from the UI and streamed to it through sinks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta_typescript::Number;
use symbolon_core::exec::{
    ExecEvent, ExecHandle, ExecOptions, ExecSummary, Executor, LeftFile, Remaining, StoppedSide,
};
use symbolon_core::plan::{PlanId, Plans, Role};

use crate::error::{ApiError, ErrorKind};
use crate::plans::GroupView;
use crate::scans::{BrowseChange, PROGRESS_INTERVAL, Throttle, millis};
use crate::sink::{Feed, Sink, lock};
use crate::state::AppState;

/// What is done with a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub(crate) enum RunMode {
    /// Applies its ticked changes, or goes on with a run that stopped early.
    Apply,
    Undo,
}

/// What is left to apply or undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanLeft {
    /// Names these numbers when the plan is applied, so nothing else is applied than was shown.
    pub(crate) token: u32,
    pub(crate) groups: Vec<GroupView>,
}

/// A backup that was given up on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoppedView {
    pub(crate) label: String,
    pub(crate) reason: String,
}

impl From<&StoppedSide> for StoppedView {
    fn from(side: &StoppedSide) -> Self {
        Self {
            label: side.label.clone(),
            reason: side.reason.clone(),
        }
    }
}

/// An empty folder that undoing could not remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LeftFolderView {
    pub(crate) path: String,
    pub(crate) reason: String,
}

impl From<&LeftFile> for LeftFolderView {
    fn from(left: &LeftFile) -> Self {
        Self {
            path: left.path.clone(),
            reason: left.reason.clone(),
        }
    }
}

/// One message about a running plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub(crate) enum PlanUpdate {
    Started {
        #[specta(type = Number)]
        plan: i64,
        mode: RunMode,
        /// Changes to handle.
        #[specta(type = Number)]
        actions: u64,
        /// Bytes to copy.
        #[specta(type = Number)]
        bytes: u64,
    },
    Progress {
        #[specta(type = Number)]
        plan: i64,
        mode: RunMode,
        #[specta(type = Number)]
        actions: u64,
        #[specta(type = Number)]
        bytes: u64,
        #[specta(type = Number)]
        total_actions: u64,
        #[specta(type = Number)]
        total_bytes: u64,
        #[specta(type = Number)]
        elapsed_ms: u64,
    },
    Finished {
        #[specta(type = Number)]
        plan: i64,
        mode: RunMode,
        #[specta(type = Number)]
        done: u64,
        /// Changes left alone because a file was not as the plan recorded it.
        #[specta(type = Number)]
        skipped: u64,
        #[specta(type = Number)]
        failed: u64,
        #[specta(type = Number)]
        bytes: u64,
        /// Files copied without the permissions the plan asks for.
        #[specta(type = Number)]
        without_permissions: u64,
        cancelled: bool,
        stopped: Vec<StoppedView>,
        left_folders: Vec<LeftFolderView>,
    },
    Failed {
        #[specta(type = Number)]
        plan: i64,
        mode: RunMode,
        error: ApiError,
    },
}

struct Run {
    /// Taken by the forwarding thread when the run ends.
    handle: Mutex<Option<ExecHandle>>,
    feed: Feed<PlanUpdate>,
}

/// A plan in the registry.
struct Slot {
    /// The locations it reads or writes.
    labels: Vec<String>,
    /// Unset while core starts it.
    run: Option<Arc<Run>>,
}

/// Plans run from the UI, by id.
#[derive(Default)]
pub(crate) struct PlanRegistry {
    running: Mutex<HashMap<i64, Slot>>,
    /// The numbers last shown for each plan, with the token that names them.
    shown: Mutex<HashMap<i64, (u32, Remaining)>>,
    next_token: AtomicU32,
}

impl PlanRegistry {
    /// Keeps the locations that `labels` returns in use by `plan`, unless it already runs.
    /// Nobody can rename or remove a location in between.
    fn reserve(
        &self,
        plan: i64,
        labels: impl FnOnce() -> Result<Vec<String>, ApiError>,
    ) -> Result<(), ApiError> {
        let mut running = lock(&self.running);
        if running.contains_key(&plan) {
            return Err(ApiError::new(
                ErrorKind::AlreadyScanning,
                format!("plan {plan} is already running"),
            ));
        }
        let labels = labels()?;
        running.insert(plan, Slot { labels, run: None });
        Ok(())
    }

    fn release(&self, plan: i64) {
        lock(&self.running).remove(&plan);
    }

    fn get(&self, plan: i64) -> Result<Arc<Run>, ApiError> {
        lock(&self.running)
            .get(&plan)
            .and_then(|slot| slot.run.clone())
            .ok_or_else(|| {
                ApiError::new(ErrorKind::NotFound, format!("plan {plan} is not running"))
            })
    }

    /// Runs `work` while no plan uses `label`, holding the registry so none can start meanwhile;
    /// refuses with "Stop plan 7 first." otherwise.
    pub(crate) fn while_unused<T>(
        &self,
        label: &str,
        work: impl FnOnce() -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let running = lock(&self.running);
        let user = running
            .iter()
            .find(|(_, slot)| slot.labels.iter().any(|each| each == label));
        if let Some((plan, _)) = user {
            return Err(ApiError::new(
                ErrorKind::AlreadyScanning,
                format!("Stop plan {plan} first."),
            ));
        }
        let result = work();
        drop(running);
        result
    }

    /// Adds `sink` to a running plan and sends it the latest update at once.
    pub(crate) fn attach(
        &self,
        plan: i64,
        sink: Box<dyn Sink<PlanUpdate>>,
    ) -> Result<(), ApiError> {
        self.get(plan)?.feed.attach(sink);
        Ok(())
    }

    /// Asks a running plan to stop; what is left can be continued.
    pub(crate) fn cancel(&self, plan: i64) -> Result<(), ApiError> {
        if let Some(handle) = lock(&self.get(plan)?.handle).as_ref() {
            handle.cancel();
        }
        Ok(())
    }

    fn runs(&self) -> Vec<Arc<Run>> {
        lock(&self.running)
            .values()
            .filter_map(|slot| slot.run.clone())
            .collect()
    }

    pub(crate) fn cancel_all(&self) {
        for run in self.runs() {
            if let Some(handle) = lock(&run.handle).as_ref() {
                handle.cancel();
            }
        }
    }

    /// Waits until no plan runs, at most until `deadline`; cancels those that started meanwhile.
    pub(crate) fn wait_idle(&self, deadline: Instant) {
        while !lock(&self.running).is_empty() && Instant::now() < deadline {
            self.cancel_all();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn finished_update(plan: i64, mode: RunMode, summary: &ExecSummary) -> PlanUpdate {
    PlanUpdate::Finished {
        plan,
        mode,
        done: summary.done,
        skipped: summary.skipped,
        failed: summary.failed,
        bytes: summary.bytes,
        without_permissions: summary.without_permissions,
        cancelled: summary.cancelled,
        stopped: summary.stopped.iter().map(Into::into).collect(),
        left_folders: summary.left_folders.iter().map(Into::into).collect(),
    }
}

impl AppState {
    /// What applying or undoing plan `id` would do now.
    pub(crate) fn plan_left(&self, id: i64, mode: RunMode) -> Result<PlanLeft, ApiError> {
        let plan = PlanId::from_i64(id);
        let token = self.runs.next_token.fetch_add(1, Ordering::Relaxed);
        let totals = match mode {
            RunMode::Apply => {
                let remaining = Executor::remaining(&self.catalog, plan)?;
                let totals = remaining.totals.clone();
                lock(&self.runs.shown).insert(id, (token, remaining));
                totals
            }
            RunMode::Undo => Executor::undoable(&self.catalog, plan)?,
        };
        Ok(PlanLeft {
            token,
            groups: totals.iter().map(Into::into).collect(),
        })
    }

    /// Applies plan `id`, or continues it, if what is left is still what `token` named.
    /// `confirmed` are the new backups whose folder is right.
    pub(crate) fn plan_start(
        &self,
        id: i64,
        token: u32,
        confirmed: Vec<String>,
        sink: Box<dyn Sink<PlanUpdate>>,
    ) -> Result<(), ApiError> {
        let options = match lock(&self.runs.shown).get(&id) {
            Some((shown, remaining)) if *shown == token => ExecOptions::default().agreed(remaining),
            _ => {
                return Err(ApiError::new(
                    ErrorKind::PlanChanged,
                    format!("plan {id} changed since it was shown"),
                ));
            }
        };
        let options = confirmed.into_iter().fold(options, ExecOptions::confirmed);
        self.run_plan(id, RunMode::Apply, options, sink)?;
        lock(&self.runs.shown).remove(&id);
        Ok(())
    }

    /// Takes back what applying plan `id` did.
    pub(crate) fn plan_undo(
        &self,
        id: i64,
        confirmed: Vec<String>,
        sink: Box<dyn Sink<PlanUpdate>>,
    ) -> Result<(), ApiError> {
        let options = confirmed
            .into_iter()
            .fold(ExecOptions::default(), ExecOptions::confirmed);
        self.run_plan(id, RunMode::Undo, options, sink)
    }

    fn run_plan(
        &self,
        id: i64,
        mode: RunMode,
        options: ExecOptions,
        sink: Box<dyn Sink<PlanUpdate>>,
    ) -> Result<(), ApiError> {
        let plan = PlanId::from_i64(id);
        let mut backups = Vec::new();
        self.runs.reserve(id, || {
            let sides = Plans::open(&self.catalog)?.get(plan)?.sides;
            let used = sides.into_iter().filter(|s| s.role != Role::CompareOnly);
            Ok(used
                .map(|side| {
                    if side.role == Role::Backup {
                        backups.push(side.label.clone());
                    }
                    side.label
                })
                .collect())
        })?;
        // Checking the backups can wait for a sleeping drive, so the registry is not held.
        let started = match mode {
            RunMode::Apply => Executor::start(&self.catalog, plan, options),
            RunMode::Undo => Executor::undo(&self.catalog, plan, options),
        };
        let handle = match started {
            Ok(handle) => handle,
            Err(error) => {
                self.runs.release(id);
                return Err(error.into());
            }
        };
        let events = handle.events().clone();
        let run = Arc::new(Run {
            handle: Mutex::new(Some(handle)),
            feed: Feed::new(sink),
        });
        if let Some(slot) = lock(&self.runs.running).get_mut(&id) {
            slot.run = Some(Arc::clone(&run));
        }

        let runs = Arc::clone(&self.runs);
        let scans = Arc::clone(&self.scans);
        let comparisons = Arc::clone(&self.comparisons);
        std::thread::spawn(move || {
            let started = Instant::now();
            let mut throttle = Throttle::new(PROGRESS_INTERVAL);
            let (mut total_actions, mut total_bytes) = (0, 0);
            for event in &events {
                match event {
                    ExecEvent::Started { actions, bytes } => {
                        (total_actions, total_bytes) = (actions, bytes);
                        run.feed.publish(PlanUpdate::Started {
                            plan: id,
                            mode,
                            actions,
                            bytes,
                        });
                    }
                    ExecEvent::Progress { actions, bytes }
                        if throttle.admit(Instant::now(), ()) =>
                    {
                        run.feed.publish(PlanUpdate::Progress {
                            plan: id,
                            mode,
                            actions,
                            bytes,
                            total_actions,
                            total_bytes,
                            elapsed_ms: millis(started.elapsed()),
                        });
                    }
                    _ => {}
                }
            }
            let handle = lock(&run.handle).take();
            // Whoever hears the end may start the plan again at once.
            runs.release(id);
            match handle.map(ExecHandle::wait) {
                Some(Ok(summary)) => run.feed.publish(finished_update(id, mode, &summary)),
                Some(Err(error)) => run.feed.publish(PlanUpdate::Failed {
                    plan: id,
                    mode,
                    error: error.into(),
                }),
                None => {}
            }
            for label in &backups {
                scans.notify_browsers(label, BrowseChange::Changed);
            }
            comparisons.refresh_with(&backups);
        });
        Ok(())
    }

    /// The latest update of every running plan.
    pub(crate) fn plans_running(&self) -> Vec<PlanUpdate> {
        let runs = self.runs.runs();
        runs.iter().filter_map(|run| run.feed.latest()).collect()
    }

    /// Plans that stopped early, newest first, without those running in this app.
    pub(crate) fn plans_unfinished(&self) -> Result<Vec<i64>, ApiError> {
        let unfinished = Executor::unfinished(&self.catalog)?;
        let running = lock(&self.runs.running);
        Ok(unfinished
            .into_iter()
            .map(PlanId::get)
            .filter(|id| !running.contains_key(id))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use symbolon_core::exec::Checkpoint;

    use super::*;
    use crate::compare::{ApiFilter, CategoryName};
    use crate::error::ErrorKind;
    use crate::plans::testing::{Fixture, fixture, fixture_of, wait_until};
    use crate::plans::{
        ActionFilterView, ChangeKind, PlanRowsRequest, PlanStatusView, TickRequest,
    };
    use crate::sink::testing::{Collect, Gone};

    fn is_end(update: &PlanUpdate) -> bool {
        matches!(
            update,
            PlanUpdate::Finished { .. } | PlanUpdate::Failed { .. }
        )
    }

    /// Waits for the run's last update.
    fn end(sink: &Collect<PlanUpdate>) -> PlanUpdate {
        wait_until("the run ends", || sink.all().iter().any(is_end));
        sink.all().into_iter().rfind(is_end).unwrap()
    }

    impl Fixture {
        /// Applies what is shown now, confirming every new backup.
        fn apply(&self, plan: i64) -> Collect<PlanUpdate> {
            let sink = Collect::default();
            let left = self.state.plan_left(plan, RunMode::Apply).unwrap();
            let confirmed = self.every_label();
            self.state
                .plan_start(plan, left.token, confirmed, Box::new(sink.clone()))
                .unwrap();
            sink
        }

        fn every_label(&self) -> Vec<String> {
            let locations = self.state.catalog.locations().unwrap();
            locations.into_iter().map(|l| l.label).collect()
        }

        /// Applies slowly enough to act while it runs.
        fn apply_slowly(&self, plan: i64) -> Collect<PlanUpdate> {
            let sink = Collect::default();
            let mut options = ExecOptions::default().checkpoint(|_, step| {
                if step == Checkpoint::Started {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            });
            for label in self.every_label() {
                options = options.confirmed(label);
            }
            self.state
                .run_plan(plan, RunMode::Apply, options, Box::new(sink.clone()))
                .unwrap();
            sink
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.dir.path().join(path)).ok()
        }
    }

    /// A source with `n` files that the backup lacks.
    fn many(n: usize) -> Fixture {
        let files: Vec<(String, String)> = (0..n)
            .map(|i| (format!("f{i:04}"), format!("content {i}")))
            .collect();
        let files: Vec<_> = files.iter().map(|(a, b)| (&**a, &**b)).collect();
        fixture(&files, &[])
    }

    #[test]
    fn applying_copies_and_reports_the_end() {
        let f = fixture(&[("a", "one"), ("same", "s")], &[("same", "s")]);
        let comparison = f.verified();
        let rows = PlanRowsRequest::All;
        let plan = f.state.plan_create(f.request(comparison, rows)).unwrap();
        let sink = f.apply(plan);
        let last = end(&sink);
        let PlanUpdate::Finished {
            done,
            skipped,
            failed,
            bytes,
            cancelled,
            ..
        } = &last
        else {
            panic!("not finished: {last:?}");
        };
        assert_eq!((*done, *skipped, *failed, *bytes), (1, 0, 0, 3));
        assert!(!cancelled);
        assert!(matches!(
            sink.all().first(),
            Some(PlanUpdate::Started {
                actions: 1,
                bytes: 3,
                mode: RunMode::Apply,
                ..
            })
        ));
        assert_eq!(f.read("bak/a").as_deref(), Some("one"));
        assert_eq!(
            f.state.plan_get(plan).unwrap().header.status,
            PlanStatusView::Applied
        );
        wait_until("the comparison is refreshed", || {
            let summary = f
                .state
                .comparisons
                .summary(comparison, ApiFilter::default())
                .unwrap();
            let categories = summary.categories.iter().filter(|c| c.rows > 0);
            categories.map(|c| (c.category, c.rows)).collect::<Vec<_>>()
                == [(CategoryName::Identical, 2)]
        });
    }

    #[test]
    fn a_changed_plan_is_not_applied() {
        let f = fixture(&[("a", "1"), ("b", "2")], &[]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let left = f.state.plan_left(plan, RunMode::Apply).unwrap();
        assert_eq!(left.groups.iter().map(|g| g.ticked).sum::<u64>(), 2);
        let all = TickRequest::Matching {
            filter: ActionFilterView {
                under: Some("a".into()),
                ..ActionFilterView::default()
            },
        };
        f.state.plan_tick(plan, all, false).unwrap();
        for token in [left.token, left.token + 7] {
            let refused = f
                .state
                .plan_start(plan, token, f.every_label(), Box::new(Gone));
            assert_eq!(refused.unwrap_err().kind, ErrorKind::PlanChanged);
        }
        assert_eq!(f.read("bak/b"), None);
        assert_eq!(f.state.plans_running(), []);
        assert!(matches!(
            end(&f.apply(plan)),
            PlanUpdate::Finished { done: 1, .. }
        ));
    }

    #[test]
    fn a_new_backup_needs_confirmation() {
        let f = fixture(&[("a", "1")], &[]);
        let location = f.state.catalog.location("bak").unwrap();
        if !symbolon_core::exec::needs_confirmation(&location) {
            // The temporary folder's device has an identity, which confirms the place by itself.
            return;
        }
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let left = f.state.plan_left(plan, RunMode::Apply).unwrap();
        let refused = f
            .state
            .plan_start(plan, left.token, Vec::new(), Box::new(Gone));
        assert_eq!(refused.unwrap_err().kind, ErrorKind::NeedsConfirmation);
        assert_eq!(f.read("bak/a"), None);
        // The numbers that were agreed to still count.
        let sink = Collect::default();
        f.state
            .plan_start(plan, left.token, vec!["bak".into()], Box::new(sink.clone()))
            .unwrap();
        end(&sink);
        assert_eq!(f.read("bak/a").as_deref(), Some("1"));
    }

    #[test]
    fn a_missing_backup_stops_everything() {
        let f = fixture_of(&[("src", &[("a", "1")]), ("usb", &[]), ("nas", &[])]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let left = f.state.plan_left(plan, RunMode::Apply).unwrap();
        fs::rename(f.dir.path().join("nas"), f.dir.path().join("away")).unwrap();
        let refused = f
            .state
            .plan_start(plan, left.token, f.every_label(), Box::new(Gone));
        let error = refused.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert!(error.message.contains("nas"), "{}", error.message);
        assert_eq!(f.read("usb/a"), None);
        assert_eq!(f.read("away/a"), None);
    }

    #[test]
    fn a_window_that_returns_follows_the_run() {
        let f = many(100);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let first = f.apply_slowly(plan);
        wait_until("it started", || !first.all().is_empty());
        let returned = Collect::default();
        f.state
            .runs
            .attach(plan, Box::new(returned.clone()))
            .unwrap();
        assert_eq!(returned.all().len(), 1);
        assert_eq!(f.state.plans_running().len(), 1);
        assert_eq!(end(&returned), end(&first));
        wait_until("it is over", || f.state.plans_running().is_empty());
        let late = f.state.runs.attach(plan, Box::new(Gone));
        assert_eq!(late.unwrap_err().kind, ErrorKind::NotFound);
    }

    #[test]
    fn cancel_leaves_a_plan_to_continue() {
        let f = many(300);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let sink = f.apply_slowly(plan);
        wait_until("it started", || !sink.all().is_empty());
        assert_eq!(f.state.plans_unfinished().unwrap(), Vec::<i64>::new());
        let again = f.state.plan_start(plan, 0, Vec::new(), Box::new(Gone));
        assert_eq!(again.unwrap_err().kind, ErrorKind::PlanChanged);
        f.state.runs.cancel(plan).unwrap();
        let last = end(&sink);
        assert!(
            matches!(last, PlanUpdate::Finished { cancelled: true, done, .. } if done < 300),
            "{last:?}"
        );
        // Whoever hears the end finds the plan free.
        assert_eq!(f.state.plans_unfinished().unwrap(), [plan]);
        end(&f.apply(plan));
        assert_eq!(f.state.plans_unfinished().unwrap(), Vec::<i64>::new());
        assert_eq!(fs::read_dir(f.dir.path().join("src")).unwrap().count(), 300);
        assert_eq!(f.read("bak/f0299").as_deref(), Some("content 299"));
    }

    #[test]
    fn undo_brings_the_old_version_back() {
        let f = fixture(&[("a", "new")], &[("a", "old")]);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let changed = TickRequest::Matching {
            filter: ActionFilterView {
                kind: Some(ChangeKind::Changed),
                ..ActionFilterView::default()
            },
        };
        f.state.plan_tick(plan, changed, true).unwrap();
        end(&f.apply(plan));
        assert_eq!(f.read("bak/a").as_deref(), Some("new"));
        let left = f.state.plan_left(plan, RunMode::Undo).unwrap();
        assert_eq!(left.groups.iter().map(|g| g.actions).sum::<u64>(), 1);
        let sink = Collect::default();
        f.state
            .plan_undo(plan, f.every_label(), Box::new(sink.clone()))
            .unwrap();
        let last = end(&sink);
        assert!(
            matches!(
                last,
                PlanUpdate::Finished {
                    mode: RunMode::Undo,
                    done: 1,
                    ..
                }
            ),
            "{last:?}"
        );
        assert_eq!(f.read("bak/a").as_deref(), Some("old"));
    }

    #[test]
    fn a_location_in_use_cannot_be_removed() {
        let f = many(100);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let sink = f.apply_slowly(plan);
        for label in ["src", "bak"] {
            let error = f.state.location_remove(label).unwrap_err();
            assert_eq!(error.kind, ErrorKind::AlreadyScanning);
            assert_eq!(error.message, format!("Stop plan {plan} first."));
            assert!(f.state.location_rename(label, "other").is_err());
        }
        end(&sink);
        f.state.location_remove("bak").unwrap();
    }

    #[test]
    fn quitting_stops_the_run() {
        let f = many(300);
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let sink = f.apply_slowly(plan);
        f.state.runs.cancel_all();
        f.state
            .runs
            .wait_idle(Instant::now() + Duration::from_secs(20));
        assert_eq!(f.state.plans_running(), []);
        end(&sink);
        assert_eq!(f.state.plans_unfinished().unwrap(), [plan]);
    }
}
