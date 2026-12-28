//! The quarantine of a location: what plans replaced or removed there (ADR-0028).

use std::path::PathBuf;

use serde::Serialize;
use specta_typescript::Number;
use symbolon_core::catalog::Whereabouts;
use symbolon_core::exec::{
    ExecError, LeftFile, QuarantineRun, QuarantineSummary, QuarantinedFile, empty_quarantine,
    quarantine_files, quarantine_runs, restore_run, unfinished_run,
};
use symbolon_core::plan::PlanId;

use crate::error::ApiError;
use crate::scans::BrowseChange;
use crate::state::AppState;

/// The quarantined files of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuarantineRunView {
    /// Its name; it starts with the date and time in UTC.
    pub(crate) run_id: String,
    #[specta(type = Number)]
    pub(crate) files: u64,
    #[specta(type = Number)]
    pub(crate) bytes: u64,
    /// The plan that stopped halfway and may still need the files.
    #[specta(type = Option<Number>)]
    pub(crate) unfinished_plan: Option<i64>,
}

impl QuarantineRunView {
    fn new(run: QuarantineRun, unfinished: Option<PlanId>) -> Self {
        Self {
            run_id: run.run_id,
            files: run.files,
            bytes: run.bytes,
            unfinished_plan: unfinished.map(PlanId::get),
        }
    }
}

/// A file that a run moved to quarantine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuarantinedFileView {
    /// Where it was.
    pub(crate) path: String,
    /// `None` if it is no longer in quarantine.
    #[specta(type = Option<Number>)]
    pub(crate) size: Option<u64>,
}

impl From<QuarantinedFile> for QuarantinedFileView {
    fn from(file: QuarantinedFile) -> Self {
        Self {
            path: file.path,
            size: file.size,
        }
    }
}

/// A file that stays in quarantine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LeftInQuarantine {
    pub(crate) path: String,
    pub(crate) reason: String,
}

impl From<LeftFile> for LeftInQuarantine {
    fn from(left: LeftFile) -> Self {
        Self {
            path: left.path,
            reason: left.reason,
        }
    }
}

/// What restoring or deleting did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuarantineResult {
    /// Files restored or deleted.
    #[specta(type = Number)]
    pub(crate) files: u64,
    #[specta(type = Number)]
    pub(crate) bytes: u64,
    pub(crate) left: Vec<LeftInQuarantine>,
}

impl From<QuarantineSummary> for QuarantineResult {
    fn from(summary: QuarantineSummary) -> Self {
        Self {
            files: summary.files,
            bytes: summary.bytes,
            left: summary.left.into_iter().map(Into::into).collect(),
        }
    }
}

impl AppState {
    /// The folder of a location that is at its place.
    fn root_here(&self, label: &str) -> Result<PathBuf, ApiError> {
        match self.catalog.locate(label)? {
            Whereabouts::Here(root) => Ok(root),
            whereabouts => Err(ExecError::NotHere {
                label: label.to_owned(),
                whereabouts,
            }
            .into()),
        }
    }

    /// The runs with files in the quarantine of a location, newest first. Their sizes are read
    /// from the drive.
    pub(crate) fn quarantine_runs(&self, label: &str) -> Result<Vec<QuarantineRunView>, ApiError> {
        let mut runs = quarantine_runs(&self.root_here(label)?)?
            .into_iter()
            .map(|run| {
                let unfinished = unfinished_run(&self.catalog, label, &run.run_id)?;
                Ok(QuarantineRunView::new(run, unfinished))
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        runs.reverse();
        Ok(runs)
    }

    fn files_of_run(
        &self,
        label: &str,
        run: &str,
        offset: u64,
        limit: u32,
    ) -> Result<(Vec<QuarantinedFile>, u64), ApiError> {
        let root = self.root_here(label)?;
        Ok(
            quarantine_files(&root, run, offset, limit)?.ok_or_else(|| ExecError::NoSuchRun {
                label: label.to_owned(),
                run_id: run.to_owned(),
            })?,
        )
    }

    /// How many files a run moved to quarantine, also those that are no longer there.
    pub(crate) fn quarantine_file_count(&self, label: &str, run: &str) -> Result<u64, ApiError> {
        Ok(self.files_of_run(label, run, 0, 0)?.1)
    }

    /// The files that a run moved to quarantine, by path.
    pub(crate) fn quarantine_files(
        &self,
        label: &str,
        run: &str,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<QuarantinedFileView>, ApiError> {
        let (files, _) = self.files_of_run(label, run, offset, limit)?;
        Ok(files.into_iter().map(Into::into).collect())
    }

    /// Moves the files of a run back to where they were, unless something is there.
    pub(crate) fn quarantine_restore(
        &self,
        label: &str,
        run: &str,
    ) -> Result<QuarantineResult, ApiError> {
        let result = restore_run(&self.catalog, label, run);
        // An error can come after some files are back.
        self.scans.notify_browsers(label, BrowseChange::Changed);
        self.comparisons.refresh_with(&[label.to_owned()]);
        Ok(result?.into())
    }

    /// Deletes the quarantined files of these runs for good.
    pub(crate) fn quarantine_empty(
        &self,
        label: &str,
        runs: &[String],
    ) -> Result<QuarantineResult, ApiError> {
        Ok(empty_quarantine(&self.catalog, label, runs)?.into())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use symbolon_core::exec::{Checkpoint, ExecOptions, Fault};

    use super::*;
    use crate::error::ErrorKind;
    use crate::plan_runs::RunMode;
    use crate::plans::testing::{Fixture, end, fixture};
    use crate::plans::{ActionFilterView, ChangeKind, PlanRowsRequest, TickRequest};
    use crate::sink::testing::Collect;

    /// A plan with only the changed files ticked.
    fn replacing(f: &Fixture) -> i64 {
        let plan = f.plan(PlanRowsRequest::All).unwrap();
        let changed = TickRequest::Matching {
            filter: ActionFilterView {
                kind: Some(ChangeKind::Changed),
                ..ActionFilterView::default()
            },
        };
        f.state.plan_tick(plan, changed, true).unwrap();
        plan
    }

    fn replaced() -> Fixture {
        let f = fixture(&[("d/a", "newer")], &[("d/a", "old")]);
        end(&f.apply(replacing(&f)));
        assert_eq!(f.read("bak/d/a").as_deref(), Some("newer"));
        f
    }

    fn only_run(f: &Fixture) -> QuarantineRunView {
        let runs = f.state.quarantine_runs("bak").unwrap();
        assert_eq!(runs.len(), 1);
        runs.into_iter().next().unwrap()
    }

    #[test]
    fn a_replaced_file_is_listed_with_its_size() {
        let f = replaced();
        assert_eq!(f.state.quarantine_runs("src").unwrap(), []);
        let run = only_run(&f);
        assert_eq!((run.files, run.bytes, run.unfinished_plan), (1, 3, None));
        let count = f.state.quarantine_file_count("bak", &run.run_id).unwrap();
        assert_eq!(count, 1);
        let files = f.state.quarantine_files("bak", &run.run_id, 0, 10).unwrap();
        let expected = QuarantinedFileView {
            path: "d/a".into(),
            size: Some(3),
        };
        assert_eq!(files, [expected]);
        let unknown = f.state.quarantine_file_count("bak", "nope").unwrap_err();
        assert_eq!(unknown.kind, ErrorKind::NotFound);
    }

    #[test]
    fn restoring_leaves_a_file_whose_place_is_taken() {
        let f = replaced();
        let run = only_run(&f).run_id;
        let result = f.state.quarantine_restore("bak", &run).unwrap();
        assert_eq!((result.files, result.left.len()), (0, 1));
        assert_eq!(result.left[0].path, "d/a");
        assert_eq!(f.read("bak/d/a").as_deref(), Some("newer"));

        fs::remove_file(f.dir.path().join("bak/d/a")).unwrap();
        let result = f.state.quarantine_restore("bak", &run).unwrap();
        assert_eq!((result.files, result.bytes, result.left.len()), (1, 3, 0));
        assert_eq!(f.read("bak/d/a").as_deref(), Some("old"));
    }

    #[test]
    fn emptying_deletes_the_files() {
        let f = replaced();
        let run = only_run(&f).run_id;
        let result = f.state.quarantine_empty("bak", &[run]).unwrap();
        assert_eq!((result.files, result.bytes), (1, 3));
        assert_eq!(f.state.quarantine_runs("bak").unwrap(), []);
        assert_eq!(f.read("bak/d/a").as_deref(), Some("newer"));
    }

    #[test]
    fn files_of_an_unfinished_plan_are_kept() {
        let f = fixture(&[("a", "new a"), ("b", "new b")], &[("a", "1"), ("b", "2")]);
        let plan = replacing(&f);
        // As if the app was closed at the second file.
        let started = AtomicUsize::new(0);
        let options = ExecOptions::default()
            .confirmed("bak")
            .checkpoint(move |_, step| {
                if step == Checkpoint::Started && started.fetch_add(1, Ordering::Relaxed) == 1 {
                    return Err(Fault::Crash);
                }
                Ok(())
            });
        let sink = Collect::default();
        f.state
            .run_plan(plan, RunMode::Apply, options, Box::new(sink.clone()))
            .unwrap();
        end(&sink);

        let run = only_run(&f);
        assert_eq!((run.files, run.unfinished_plan), (1, Some(plan)));
        let ids = [run.run_id.clone()];
        let refused = f.state.quarantine_empty("bak", &ids).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::PlanChanged);
        let refused = f.state.quarantine_restore("bak", &run.run_id).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::PlanChanged);
        assert_eq!(only_run(&f), run);
    }

    #[test]
    fn a_missing_drive_is_named() {
        let f = replaced();
        fs::rename(f.dir.path().join("bak"), f.dir.path().join("away")).unwrap();
        let error = f.state.quarantine_runs("bak").unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
    }
}
