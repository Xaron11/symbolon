//! Applying plans to real directories (ADR-0028). No location here has a device fingerprint, as
//! on a network share.

#![cfg(feature = "exec")]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

mod changes;
mod copies;
mod faults;
mod review;
mod undo;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use symbolon_core::catalog::{Catalog, HashPolicy, NewLocation};
use symbolon_core::compare::{CompareOptions, Comparison, Side};
use symbolon_core::exec::{ExecError, ExecOptions, ExecSummary, Executor};
use symbolon_core::identity::{Mount, Volumes};
use symbolon_core::plan::{
    Action, ActionFilter, PlanError, PlanId, PlanInfo, PlanOptions, Plans, Role, Selection,
};
use symbolon_core::query::Page;
use symbolon_core::scan::{ScanOptions, Scanner};

struct NoMounts;

impl Volumes for NoMounts {
    fn mounts(&self) -> io::Result<Vec<Mount>> {
        Ok(Vec::new())
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    catalog: Catalog,
}

impl Fixture {
    /// Locations `src` and `bak`, scanned with these files.
    fn pair(source: &[(&str, &str)], backup: &[(&str, &str)]) -> Self {
        let f = Self::new();
        f.location("src", source);
        f.location("bak", backup);
        f
    }

    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(dir.path().join("catalog.db"))
            .unwrap()
            .with_volumes(Arc::new(NoMounts));
        Self { dir, catalog }
    }

    fn root(&self, label: &str) -> PathBuf {
        self.dir.path().join(label)
    }

    fn location(&self, label: &str, files: &[(&str, &str)]) {
        self.location_ignoring(label, &[], files);
    }

    /// A location that leaves out what `patterns` match, scanned with these files.
    fn location_ignoring(&self, label: &str, patterns: &[&str], files: &[(&str, &str)]) {
        fs::create_dir_all(self.root(label)).unwrap();
        for (path, contents) in files {
            self.write(label, path, contents, 1_000);
        }
        self.catalog
            .add_location(
                NewLocation::local(label, self.root(label))
                    .hash_policy(HashPolicy::Eager)
                    .ignore_patterns(patterns.iter().copied()),
            )
            .unwrap();
        self.scan(label);
    }

    fn write(&self, label: &str, path: &str, contents: &str, mtime: u64) {
        let path = self.root(label).join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
            .unwrap();
    }

    fn scan(&self, label: &str) {
        Scanner::start(&self.catalog, label, ScanOptions::default())
            .unwrap()
            .wait()
            .unwrap();
    }

    fn compare(&self, labels: &[&str]) -> Comparison {
        let sides: Vec<Side> = labels.iter().map(|s| s.parse().unwrap()).collect();
        Comparison::new(&self.catalog, &sides, CompareOptions::default()).unwrap()
    }

    /// A plan from the first location to the others with every action ticked.
    fn plan_to(&self, labels: &[&str]) -> PlanId {
        let plan = self.create(labels).unwrap();
        self.plans()
            .tick(plan, &Selection::Matching(ActionFilter::default()), true)
            .unwrap();
        plan
    }

    /// Whether a new plan from `src` to `bak` would have no actions.
    fn nothing_differs(&self) -> bool {
        matches!(self.create(&["src", "bak"]), Err(PlanError::NothingToPlan))
    }

    fn create(&self, labels: &[&str]) -> Result<PlanId, PlanError> {
        let roles: Vec<Role> = (0..labels.len())
            .map(|i| if i == 0 { Role::Source } else { Role::Backup })
            .collect();
        self.plans()
            .create(&self.compare(labels), &roles, PlanOptions::default())
    }

    fn plan(&self) -> PlanId {
        self.plan_to(&["src", "bak"])
    }

    fn plans(&self) -> Plans {
        Plans::open(&self.catalog).unwrap()
    }

    fn info(&self, plan: PlanId) -> PlanInfo {
        self.plans().get(plan).unwrap()
    }

    fn actions(&self, plan: PlanId) -> Vec<Action> {
        self.plans()
            .actions(plan, &ActionFilter::default(), &Page::first(1000))
            .unwrap()
            .items
    }

    /// `path: status`, for each action.
    fn statuses(&self, plan: PlanId) -> Vec<String> {
        self.actions(plan)
            .iter()
            .map(|a| format!("{}: {}", a.target.path, a.status))
            .collect()
    }

    fn apply(&self, plan: PlanId) -> Result<ExecSummary, ExecError> {
        Executor::start(&self.catalog, plan, confirmed())?.wait()
    }

    /// Contents by path, without Symbolon's own folder. Leftover temporary files are included.
    fn files(&self, label: &str) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        collect(&self.root(label), "", &mut files);
        files
    }
}

/// Options for the backups `bak` and `bak2`, which nothing identifies the first time.
fn confirmed() -> ExecOptions {
    ExecOptions::default().confirmed("bak").confirmed("bak2")
}

fn collect(dir: &Path, prefix: &str, files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{prefix}{}", entry.file_name().into_string().unwrap());
        if path == ".symbolon" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            collect(&entry.path(), &format!("{path}/"), files);
        } else {
            files.insert(path, fs::read_to_string(entry.path()).unwrap());
        }
    }
}

fn tree(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, contents)| ((*path).to_owned(), (*contents).to_owned()))
        .collect()
}
