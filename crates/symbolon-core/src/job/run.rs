//! Running a saved comparison: scan its locations, compare them, and leave a plan to review.
//!
//! A run asks nothing and changes no files, so it can be scheduled. A side that cannot be read now
//! is left out if the rest still makes sense without it, and stops the run otherwise.

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crossbeam_channel::RecvTimeoutError;
use rusqlite::params;

use super::{Job, JobError, JobId, JobSide, Jobs, Outcome, unfinished_plan};
use crate::catalog::{LocationRoot, Whereabouts, ms_to_system_time, now_ms};
use crate::compare::{Comparison, ResolveEvent, Side, Summary};
use crate::plan::{PlanError, PlanId, Plans, Role};
use crate::scan::{ScanError, ScanEvent, ScanOptions, ScanStatus, Scanner};

/// How often a run asks whether to stop while a scan reports nothing.
const POLL: Duration = Duration::from_millis(100);

/// Something that happened during [`Jobs::run`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum JobEvent {
    /// The location's device is mounted somewhere else now, and the location follows it.
    Followed {
        /// The location's label.
        label: String,
        /// Where it was.
        from: PathBuf,
        /// Where it is.
        to: PathBuf,
    },
    /// A location is not available. The run goes on without it, or stops.
    Skipped(Unavailable),
    /// A location that is only compared is not scanned, but taken as recorded.
    Recorded {
        /// The location's label.
        label: String,
        /// When it was scanned.
        scanned_at: SystemTime,
        /// Why it could not be scanned; `None` if it never is, like an imported one.
        reason: Option<String>,
    },
    /// A location is being scanned.
    Scan {
        /// The location's label.
        label: String,
        /// What the scan reports.
        event: ScanEvent,
    },
    /// Files are being hashed to compare them.
    Resolve(ResolveEvent),
    /// The plan is being made.
    Planning,
}

/// A location that could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    /// Its label.
    pub label: String,
    /// Why, to follow the label.
    pub reason: String,
}

/// A location that was compared as it was last scanned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// Its label.
    pub label: String,
    /// Why it was not scanned, to follow the label.
    pub reason: String,
    /// When its last completed scan ended.
    pub scanned_at: SystemTime,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobReport {
    /// How it ended.
    pub outcome: Outcome,
    /// Locations that were left out, or that stopped the run.
    pub skipped: Vec<Unavailable>,
    /// Locations that could not be scanned and were compared as recorded earlier.
    pub recorded: Vec<Recorded>,
    /// The plan it left. With [`Outcome::UpToDate`], nothing in it is ticked.
    pub plan: Option<PlanId>,
    /// Differences that a plan cannot settle.
    pub problems: u64,
    /// Totals of the comparison, if the run got that far.
    pub summary: Option<Summary>,
}

impl JobReport {
    /// What was skipped, one location per line.
    fn detail(&self) -> Option<String> {
        let skipped = self.skipped.iter().map(|u| (&u.label, &u.reason));
        let recorded = self.recorded.iter().map(|r| (&r.label, &r.reason));
        let lines: Vec<_> = skipped
            .chain(recorded)
            .map(|(label, reason)| format!("{label}: {reason}"))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl Jobs {
    /// Runs a saved comparison: scans its locations with `scan`, compares them, and replaces the
    /// plan that waits for review. Ticks changed in that plan are kept for files that are still
    /// the same. No files are changed.
    ///
    /// A missing backup is skipped. A missing source, or no backup at all, stops the run, and the
    /// waiting plan stays. A missing side that is only compared is taken as it was last scanned.
    /// [`ScanOptions::accept_empty`] is ignored: an empty mount point never counts as the location.
    ///
    /// `stop` is asked often and must be quick; once it returns `true`, the run ends as
    /// [`Outcome::Interrupted`]. How the run ends is kept as [`Job::last_run`].
    ///
    /// # Errors
    ///
    /// - [`JobError::NotFound`], or [`JobError::Running`] while it is already being run.
    /// - [`JobError::SideRemoved`] if a location was removed from the catalog.
    /// - [`JobError::UnfinishedPlan`] while a plan of it is only partly applied or undone.
    /// - [`JobError::Scan`], [`JobError::Compare`] or [`JobError::Plan`] if a step fails for a
    ///   reason other than a location that is not available.
    /// - A database error.
    pub fn run(
        &self,
        id: JobId,
        scan: &ScanOptions,
        stop: impl Fn() -> bool + Send + Sync + 'static,
        on_event: impl FnMut(JobEvent),
    ) -> Result<JobReport, JobError> {
        let _lock = self.lock(id, &self.name(id)?)?;
        let result = self.get(&self.name(id)?).and_then(|job| {
            Run {
                jobs: self,
                job: &job,
                scan: scan.clone().accept_empty(false),
                stop: Arc::new(stop),
                on_event,
                gone: BTreeSet::new(),
                report: JobReport {
                    outcome: Outcome::Stopped,
                    skipped: Vec::new(),
                    recorded: Vec::new(),
                    plan: None,
                    problems: 0,
                    summary: None,
                },
            }
            .run()
        });
        let (outcome, detail) = match &result {
            Ok(report) => (report.outcome, report.detail()),
            Err(error) => (Outcome::Failed, Some(error.to_string())),
        };
        let recorded = self.conn.execute(
            "UPDATE jobs SET last_run_at = ?2, last_outcome = ?3, last_detail = ?4 WHERE id = ?1",
            params![id.get(), now_ms(), outcome.name(), detail],
        );
        let report = result?;
        recorded?;
        Ok(report)
    }
}

/// Whether to go on after a step.
type Step = ControlFlow<Outcome>;

struct Run<'a, F> {
    jobs: &'a Jobs,
    job: &'a Job,
    scan: ScanOptions,
    stop: Arc<dyn Fn() -> bool + Send + Sync>,
    on_event: F,
    /// Labels of the locations whose files cannot be read now.
    gone: BTreeSet<String>,
    report: JobReport,
}

impl<F: FnMut(JobEvent)> Run<'_, F> {
    fn run(mut self) -> Result<JobReport, JobError> {
        self.report.outcome = self.steps()?;
        Ok(self.report)
    }

    fn steps(&mut self) -> Result<Outcome, JobError> {
        let job = self.job;
        if let Some(side) = job.sides.iter().find(|side| side.removed) {
            return Err(JobError::SideRemoved {
                name: job.name.clone(),
                label: side.side.label.clone(),
            });
        }
        #[cfg(feature = "exec")]
        super::finish_plans(&self.jobs.catalog)?;
        if let Some(plan) = unfinished_plan(&self.jobs.conn, job.id)? {
            return Err(self.unfinished(plan));
        }
        let mut ready = Vec::new();
        let mut step = Step::Continue(());
        // All of them are looked up before anything is scanned, so a run that has to stop does so
        // at once and names everything that is missing.
        for label in self.labels() {
            if (self.stop)() {
                return Ok(Outcome::Interrupted);
            }
            let reason = match self.locate(&label) {
                Located::Ready => {
                    ready.push(label);
                    continue;
                }
                Located::Unavailable(reason) => Some(reason),
                Located::Recorded => None,
            };
            if let Step::Break(outcome) = self.unavailable(label, reason)? {
                step = Step::Break(outcome);
            }
        }
        if let Step::Break(outcome) = step {
            return Ok(outcome);
        }
        for label in ready {
            if let Step::Break(outcome) = self.scan(label)? {
                return Ok(outcome);
            }
        }
        self.compare()
    }

    /// The labels of the sides, each once.
    fn labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = Vec::new();
        for side in &self.job.sides {
            if !labels.contains(&side.side.label) {
                labels.push(side.side.label.clone());
            }
        }
        labels
    }

    fn unfinished(&self, plan: PlanId) -> JobError {
        JobError::UnfinishedPlan {
            name: self.job.name.clone(),
            plan,
        }
    }

    fn locate(&mut self, label: &str) -> Located {
        let catalog = &self.jobs.catalog;
        let whereabouts = match catalog.locate(label) {
            Ok(whereabouts) => whereabouts,
            Err(error) => return Located::Unavailable(error.to_string()),
        };
        match whereabouts {
            Whereabouts::Here(_) => Located::Ready,
            Whereabouts::Moved { from, to } => match catalog.relocate(label, &to) {
                Ok(_) => {
                    (self.on_event)(JobEvent::Followed {
                        label: label.to_owned(),
                        from,
                        to,
                    });
                    Located::Ready
                }
                Err(error) => Located::Unavailable(error.to_string()),
            },
            Whereabouts::Ambiguous { root, candidates } => {
                let places: Vec<_> = candidates.iter().map(|c| shown(c)).collect();
                Located::Unavailable(format!(
                    "not at {}, and its device is mounted at several places: {}",
                    shown(&root),
                    places.join(", ")
                ))
            }
            Whereabouts::OtherDevice {
                root,
                expected,
                found,
            } => Located::Unavailable(format!(
                "expected device {expected} at {}, but {} is there",
                shown(&root),
                found.map_or_else(
                    || "a directory without a device ID".to_owned(),
                    |found| format!("device {found}")
                )
            )),
            Whereabouts::WrongMarker { root } => Located::Unavailable(format!(
                "not at {}: its ID (.symbolon/location.json) is not there",
                shown(&root)
            )),
            Whereabouts::LooksUnmounted { root } => Located::Unavailable(format!(
                "looks unmounted: {} is empty, but files were recorded there",
                shown(&root)
            )),
            Whereabouts::Missing(root) => {
                Located::Unavailable(format!("{} is not available", shown(&root)))
            }
            Whereabouts::NotLocal if self.has_role(label, |role| role != Role::CompareOnly) => {
                Located::Unavailable("its files are not on this computer".to_owned())
            }
            Whereabouts::NotLocal => Located::Recorded,
        }
    }

    fn has_role(&self, label: &str, fits: impl Fn(Role) -> bool) -> bool {
        let mut sides = self.job.sides.iter();
        sides.any(|side| side.side.label == label && fits(side.role))
    }

    /// Goes on without scanning `label`, or stops if that makes no sense. No `reason` means that
    /// it never is scanned here.
    fn unavailable(&mut self, label: String, reason: Option<String>) -> Result<Step, JobError> {
        self.gone.insert(label.clone());
        let used = self.has_role(&label, |role| role != Role::CompareOnly);
        let compared = self.has_role(&label, |role| role == Role::CompareOnly);
        let scanned_at = self.last_scan(&label)?;
        if !used && let Some(scanned_at) = scanned_at {
            if let Some(reason) = &reason {
                self.report.recorded.push(Recorded {
                    label: label.clone(),
                    reason: reason.clone(),
                    scanned_at,
                });
            }
            (self.on_event)(JobEvent::Recorded {
                label,
                scanned_at,
                reason,
            });
            return Ok(Step::Continue(()));
        }
        let is_source = self.has_role(&label, |role| role == Role::Source);
        self.skip(Unavailable {
            label,
            reason: reason.unwrap_or_else(|| "it has no completed scan".to_owned()),
        });
        let backups_left = self
            .job
            .sides
            .iter()
            .any(|side| side.role == Role::Backup && !self.gone.contains(&side.side.label));
        let stops = is_source || (compared && scanned_at.is_none()) || (used && !backups_left);
        Ok(if stops {
            Step::Break(Outcome::Stopped)
        } else {
            Step::Continue(())
        })
    }

    fn skip(&mut self, unavailable: Unavailable) {
        self.report.skipped.push(unavailable.clone());
        (self.on_event)(JobEvent::Skipped(unavailable));
    }

    fn last_scan(&self, label: &str) -> Result<Option<SystemTime>, JobError> {
        let at: Option<i64> = self.jobs.conn.query_row(
            "SELECT max(coalesce(s.finished_at, s.started_at)) FROM scans s
             JOIN locations l ON l.id = s.location_id
             WHERE l.label = ?1 AND s.status = 'completed'",
            [label],
            |row| row.get(0),
        )?;
        Ok(at.map(ms_to_system_time))
    }

    fn scan(&mut self, label: String) -> Result<Step, JobError> {
        if (self.stop)() {
            return Ok(Step::Break(Outcome::Interrupted));
        }
        let result =
            Scanner::start(&self.jobs.catalog, &label, self.scan.clone()).and_then(|handle| {
                loop {
                    if (self.stop)() {
                        handle.cancel();
                    }
                    match handle.events().recv_timeout(POLL) {
                        Ok(event) => {
                            let finished = matches!(event, ScanEvent::Finished(_));
                            (self.on_event)(JobEvent::Scan {
                                label: label.clone(),
                                event,
                            });
                            if finished {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
                handle.wait()
            });
        match result {
            Ok(summary) if summary.status == ScanStatus::Completed => Ok(Step::Continue(())),
            Ok(summary) if summary.status == ScanStatus::Cancelled => {
                Ok(Step::Break(Outcome::Interrupted))
            }
            Ok(_) => self.unavailable(label, Some("its scan failed".to_owned())),
            // Not about the location, so leaving it out would not help.
            Err(
                error @ (ScanError::Catalog(_)
                | ScanError::Sqlite(_)
                | ScanError::Threads(_)
                | ScanError::Panicked
                | ScanError::Lock(_)),
            ) => Err(error.into()),
            Err(error) => self.unavailable(label, Some(error.to_string())),
        }
    }

    fn compare(&mut self) -> Result<Outcome, JobError> {
        let job = self.job;
        let left: Vec<&JobSide> = job
            .sides
            .iter()
            .filter(|s| s.role == Role::CompareOnly || !self.gone.contains(&s.side.label))
            .collect();
        let sides: Vec<Side> = left.iter().map(|side| side.side.clone()).collect();
        let roles: Vec<Role> = left.iter().map(|side| side.role).collect();
        let catalog = &self.jobs.catalog;
        let mut cmp = Comparison::new(catalog, &sides, job.settings.compare.clone())?;
        let stop = Arc::clone(&self.stop);
        cmp.stop_when(move || stop());
        let resolved = cmp.resolve(&self.scan, |event| {
            (self.on_event)(JobEvent::Resolve(event));
            if (self.stop)() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        if resolved.cancelled || (self.stop)() {
            return Ok(Outcome::Interrupted);
        }
        self.report.summary = Some(cmp.summary()?);
        if !roles.contains(&Role::Backup) {
            return Ok(Outcome::Compared);
        }
        (self.on_event)(JobEvent::Planning);
        if (self.stop)() {
            return Ok(Outcome::Interrupted);
        }
        let plans = Plans::open(catalog)?;
        let made = match plans.replace_for_job(&cmp, &roles, job.settings.plan, job.id) {
            Ok(made) => made,
            Err(PlanError::NotDraft(plan)) => return Err(self.unfinished(plan)),
            Err(error) => {
                let label = match &error {
                    PlanError::SourceEmpty { side } => side.clone(),
                    PlanError::LooksUnmounted { label, .. } | PlanError::NeverScanned { label } => {
                        label.clone()
                    }
                    _ => return Err(error.into()),
                };
                self.skip(Unavailable {
                    label,
                    reason: error.to_string(),
                });
                return Ok(Outcome::Stopped);
            }
        };
        self.report.plan = made.plan;
        self.report.problems = made.problems;
        let waiting = match made.plan {
            Some(plan) => plans.get(plan)?.is_waiting(),
            None => false,
        };
        Ok(if waiting {
            Outcome::Planned
        } else {
            Outcome::UpToDate
        })
    }
}

/// Where a location's files are, as far as a run cares.
enum Located {
    Ready,
    /// Why they cannot be read.
    Unavailable(String),
    /// On another computer, where only their record comes from.
    Recorded,
}

fn shown(path: &Path) -> String {
    LocationRoot::Local(path.to_path_buf()).display()
}
