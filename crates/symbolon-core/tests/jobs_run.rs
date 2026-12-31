//! Running saved comparisons (ADR-0029), with a fake mount table: a "disk" is a directory that the
//! fake mounts.

#![cfg(feature = "exec")]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::Connection;
use symbolon_core::catalog::{Catalog, NewLocation};
use symbolon_core::compare::CompareOptions;
use symbolon_core::exec::{ExecOptions, Executor};
use symbolon_core::identity::{Mount, Volumes};
use symbolon_core::job::{
    Job, JobError, JobEvent, JobReport, JobSettings, Jobs, LastRun, NewJob, Outcome,
};
use symbolon_core::plan::{ActionFilter, ActionKind, PlanId, PlanInfo, Plans, Role, Selection};
use symbolon_core::query::Page;
use symbolon_core::scan::{ScanOptions, Scanner};

use Role::{Backup, CompareOnly, Source};

#[derive(Default)]
struct FakeMounts(Mutex<Vec<Mount>>);

impl Volumes for FakeMounts {
    fn mounts(&self) -> io::Result<Vec<Mount>> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Machine {
    dir: tempfile::TempDir,
    mounts: Arc<FakeMounts>,
    catalog: Catalog,
}

const ONE: &[(&str, Role)] = &[("disk1", Source), ("disk2", Backup)];
const TWO: &[(&str, Role)] = &[("disk1", Source), ("disk2", Backup), ("disk3", Backup)];

impl Machine {
    /// Locations `disk1` to `disk3`, each the root of a filesystem of its own. `disk1` has `a.jpg`
    /// and `b.jpg`, the others have `old.jpg`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mounts = Arc::new(FakeMounts::default());
        let catalog = Catalog::open(dir.path().join("catalog.db"))
            .unwrap()
            .with_volumes(Arc::clone(&mounts) as Arc<dyn Volumes>);
        let m = Self {
            dir,
            mounts,
            catalog,
        };
        for label in ["disk1", "disk2", "disk3"] {
            fs::create_dir(m.root(label)).unwrap();
        }
        m.mount(&["disk1", "disk2", "disk3"]);
        m.write("disk1", "a.jpg", "photo a", 1_000);
        m.write("disk1", "b.jpg", "photo b!", 1_000);
        for label in ["disk1", "disk2", "disk3"] {
            m.catalog
                .add_location(NewLocation::local(label, m.root(label)))
                .unwrap();
        }
        m.write("disk2", "old.jpg", "an old photo", 1_000);
        m.write("disk3", "old.jpg", "an old photo", 1_000);
        m
    }

    fn root(&self, label: &str) -> PathBuf {
        self.dir.path().join(label)
    }

    /// Plugs in exactly these disks, each at the directory of its name.
    fn mount(&self, disks: &[&str]) {
        let at: Vec<_> = disks.iter().map(|d| (*d, self.root(d))).collect();
        self.mount_at(&at);
    }

    fn mount_at(&self, disks: &[(&str, PathBuf)]) {
        *self.mounts.0.lock().unwrap() = disks
            .iter()
            .map(|(uuid, at)| Mount {
                uuid: Some((*uuid).to_owned()),
                root: b"/".to_vec(),
                mount_point: fs::canonicalize(at).unwrap(),
            })
            .collect();
    }

    /// Unplugs a disk, which leaves an empty mount point.
    fn unplug(&self, label: &str) {
        let others: Vec<_> = ["disk1", "disk2", "disk3"]
            .into_iter()
            .filter(|l| *l != label)
            .collect();
        self.mount(&others);
        fs::rename(self.root(label), self.dir.path().join("drawer")).unwrap();
        fs::create_dir(self.root(label)).unwrap();
    }

    fn plug_back(&self, label: &str) {
        fs::remove_dir(self.root(label)).unwrap();
        fs::rename(self.dir.path().join("drawer"), self.root(label)).unwrap();
        self.mount(&["disk1", "disk2", "disk3"]);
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

    fn jobs(&self) -> Jobs {
        Jobs::open(&self.catalog).unwrap()
    }

    fn plans(&self) -> Plans {
        Plans::open(&self.catalog).unwrap()
    }

    fn save(&self, sides: &[(&str, Role)]) -> Job {
        self.jobs()
            .add(&new(sides, JobSettings::default()))
            .unwrap()
    }

    fn try_run(&self) -> Result<JobReport, JobError> {
        let id = self.jobs().get("images").unwrap().id;
        self.jobs()
            .run(id, &ScanOptions::default(), || false, |_| {})
    }

    fn run(&self) -> JobReport {
        self.try_run().unwrap()
    }

    /// Runs, and expects a plan to review.
    fn planned(&self) -> PlanInfo {
        let report = self.run();
        assert_eq!(report.outcome, Outcome::Planned, "{report:?}");
        self.plans().get(report.plan.unwrap()).unwrap()
    }

    /// `kind label:path ticked`, for each action.
    fn actions(&self, plan: PlanId) -> Vec<String> {
        let info = self.plans().get(plan).unwrap();
        self.plans()
            .actions(plan, &ActionFilter::default(), &Page::first(1000))
            .unwrap()
            .items
            .iter()
            .map(|a| {
                let label = &info.sides[a.target.side].label;
                format!("{} {label}:{} {}", a.kind, a.target.path, a.ticked)
            })
            .collect()
    }

    fn tick(&self, plan: PlanId, label: &str, path: &str, ticked: bool) {
        let info = self.plans().get(plan).unwrap();
        let side = info.sides.iter().position(|s| s.label == label).unwrap();
        let filter = ActionFilter::default().side(side).under(path);
        let changed = self
            .plans()
            .tick(plan, &Selection::Matching(filter), ticked)
            .unwrap();
        assert_eq!(changed, 1);
    }

    fn apply(&self, plan: PlanId) {
        Executor::start(&self.catalog, plan, ExecOptions::default())
            .unwrap()
            .wait()
            .unwrap();
    }

    fn last_run(&self) -> LastRun {
        self.jobs().get("images").unwrap().last_run.unwrap()
    }

    fn sql(&self, text: &str) {
        Connection::open(self.catalog.path())
            .unwrap()
            .execute_batch(text)
            .unwrap();
    }

    fn files(&self) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let mut files = BTreeMap::new();
        for label in ["disk1", "disk2", "disk3"] {
            collect(&self.root(label), &mut files);
        }
        files
    }
}

fn collect(dir: &Path, files: &mut BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            let modified = path.metadata().unwrap().modified().unwrap();
            files.insert(path.clone(), (fs::read(&path).unwrap(), modified));
        }
    }
}

fn new(sides: &[(&str, Role)], settings: JobSettings) -> NewJob {
    NewJob {
        name: "images".to_owned(),
        sides: sides
            .iter()
            .map(|(side, role)| (side.parse().unwrap(), *role))
            .collect(),
        settings,
    }
}

fn labels(list: &[symbolon_core::job::Unavailable]) -> Vec<&str> {
    list.iter().map(|u| u.label.as_str()).collect()
}

#[test]
fn a_run_scans_and_leaves_a_plan_without_changing_files() {
    let m = Machine::new();
    let job = m.save(ONE);
    let before = m.files();
    let plan = m.planned();
    assert_eq!(m.files(), before);
    assert_eq!(
        m.actions(plan.id),
        [
            "copy disk2:a.jpg true",
            "copy disk2:b.jpg true",
            "quarantine disk2:old.jpg false"
        ]
    );
    assert_eq!(plan.job, Some((job.id, "images".to_owned())));
    assert!(plan.is_waiting());
    assert_eq!(m.plans().of_job(job.id).unwrap(), Some(plan.id));
}

#[test]
fn a_second_run_after_applying_finds_nothing_to_do() {
    let m = Machine::new();
    m.save(ONE);
    let plan = m.planned();
    m.tick(plan.id, "disk2", "old.jpg", true);
    m.apply(plan.id);
    let report = m.run();
    assert_eq!((report.outcome, report.plan), (Outcome::UpToDate, None));
    // The applied plan stays, so it can be undone.
    assert_eq!(m.plans().total().unwrap(), 1);
}

#[test]
fn a_new_run_replaces_the_waiting_plan() {
    let m = Machine::new();
    m.save(ONE);
    let first = m.planned();
    m.write("disk1", "c.jpg", "photo c...", 1_000);
    let second = m.planned();
    assert!(second.id > first.id);
    assert_eq!(m.plans().total().unwrap(), 1);
    assert!(
        m.actions(second.id)
            .contains(&"copy disk2:c.jpg true".to_owned())
    );
}

#[test]
fn the_number_of_an_empty_plan_is_not_used_again() {
    let m = Machine::new();
    m.save(ONE);
    let first = m.planned().id;
    fs::remove_file(m.root("disk2").join("old.jpg")).unwrap();
    for file in ["a.jpg", "b.jpg"] {
        fs::copy(m.root("disk1").join(file), m.root("disk2").join(file)).unwrap();
    }
    assert_eq!(m.run().outcome, Outcome::UpToDate);
    assert_eq!(m.plans().total().unwrap(), 0);
    m.write("disk1", "c.jpg", "photo c...", 1_000);
    assert!(m.planned().id > first);
}

#[test]
fn compare_only_makes_no_plan() {
    let m = Machine::new();
    m.save(&[("disk1", CompareOnly), ("disk2", CompareOnly)]);
    let report = m.run();
    assert_eq!((report.outcome, report.plan), (Outcome::Compared, None));
    assert_eq!(report.summary.unwrap().entries(), 3);
    assert_eq!(m.plans().total().unwrap(), 0);
}

#[test]
fn a_missing_backup_is_skipped_and_the_other_planned() {
    let m = Machine::new();
    m.save(TWO);
    fs::remove_dir_all(m.root("disk2")).unwrap();
    m.mount(&["disk1", "disk3"]);
    let report = m.run();
    assert_eq!(report.outcome, Outcome::Planned);
    assert_eq!(labels(&report.skipped), ["disk2"]);
    let plan = m.plans().get(report.plan.unwrap()).unwrap();
    let sides: Vec<_> = plan.sides.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(sides, ["disk1", "disk3"]);
    let detail = m.last_run().detail.unwrap();
    assert!(detail.starts_with("disk2: "), "{detail}");
}

#[test]
fn an_emptied_mount_point_is_never_planned_from() {
    let m = Machine::new();
    m.save(TWO);
    m.planned();
    // With a known device, and without one.
    for sql in ["", "UPDATE locations SET fingerprint = NULL"] {
        m.sql(sql);
        m.unplug("disk2");
        let report = m.run();
        assert_eq!(labels(&report.skipped), ["disk2"]);
        let actions = m.actions(report.plan.unwrap());
        assert!(!actions.iter().any(|a| a.contains("disk2")), "{actions:?}");
        m.plug_back("disk2");

        let waiting = m.planned().id;
        m.unplug("disk1");
        let report = m.run();
        assert_eq!((report.outcome, report.plan), (Outcome::Stopped, None));
        assert_eq!(labels(&report.skipped), ["disk1"]);
        assert!(m.plans().get(waiting).unwrap().is_waiting());
        m.plug_back("disk1");
    }
}

#[test]
fn another_device_in_place_of_a_backup_is_skipped() {
    let m = Machine::new();
    m.save(TWO);
    m.mount_at(&[
        ("disk1", m.root("disk1")),
        ("stranger", m.root("disk2")),
        ("disk3", m.root("disk3")),
    ]);
    assert_eq!(labels(&m.run().skipped), ["disk2"]);

    // Without device IDs, the ID file that applying a plan leaves tells them apart.
    m.mount(&["disk1", "disk2", "disk3"]);
    m.sql("UPDATE locations SET marker = 'another-id', fingerprint = NULL WHERE label = 'disk3'");
    let report = m.run();
    assert_eq!(labels(&report.skipped), ["disk3"]);
    assert!(report.skipped[0].reason.contains("ID"), "{report:?}");
}

#[test]
fn all_backups_missing_stops() {
    let m = Machine::new();
    m.save(ONE);
    m.unplug("disk2");
    let report = m.run();
    assert_eq!(report.outcome, Outcome::Stopped);
    assert_eq!(labels(&report.skipped), ["disk2"]);
}

#[test]
fn a_missing_source_stops_and_keeps_the_waiting_plan() {
    let m = Machine::new();
    m.save(ONE);
    let waiting = m.planned();
    m.tick(waiting.id, "disk2", "a.jpg", false);
    let before = m.actions(waiting.id);
    m.unplug("disk1");
    assert_eq!(m.run().outcome, Outcome::Stopped);
    assert_eq!(m.actions(waiting.id), before);
}

#[test]
fn an_empty_source_stops_and_keeps_the_waiting_plan() {
    let m = Machine::new();
    m.save(ONE);
    let waiting = m.planned().id;
    for file in ["a.jpg", "b.jpg"] {
        fs::remove_file(m.root("disk1").join(file)).unwrap();
    }
    let report = m.run();
    assert_eq!(report.outcome, Outcome::Stopped);
    assert_eq!(labels(&report.skipped), ["disk1"]);
    assert!(m.plans().get(waiting).unwrap().is_waiting());
}

#[test]
fn a_missing_compare_side_uses_its_last_scan() {
    let m = Machine::new();
    let sides = [("disk1", Source), ("disk2", Backup), ("disk3", CompareOnly)];
    m.save(&sides);
    m.planned();
    m.unplug("disk3");
    let mut recorded = Vec::new();
    let id = m.jobs().get("images").unwrap().id;
    let report = m
        .jobs()
        .run(
            id,
            &ScanOptions::default(),
            || false,
            |event| {
                if let JobEvent::Recorded { label, .. } = event {
                    recorded.push(label);
                }
            },
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Planned);
    assert_eq!(recorded, ["disk3"]);
    assert_eq!(report.recorded.len(), 1);
    assert_eq!(report.recorded[0].label, "disk3");
    assert_eq!(report.skipped, []);
    let plan = m.plans().get(report.plan.unwrap()).unwrap();
    assert_eq!(plan.sides.len(), 3);
}

#[test]
fn a_missing_compare_side_that_was_never_scanned_stops() {
    let m = Machine::new();
    m.save(&[("disk1", CompareOnly), ("disk3", CompareOnly)]);
    m.unplug("disk3");
    let report = m.run();
    assert_eq!(report.outcome, Outcome::Stopped);
    assert_eq!(labels(&report.skipped), ["disk3"]);
}

#[test]
fn a_moved_drive_is_followed() {
    let m = Machine::new();
    let job = m.save(ONE);
    let moved = m.dir.path().join("elsewhere");
    fs::rename(m.root("disk2"), &moved).unwrap();
    m.mount_at(&[("disk1", m.root("disk1")), ("disk2", moved.clone())]);
    let mut followed = Vec::new();
    let report = m
        .jobs()
        .run(
            job.id,
            &ScanOptions::default(),
            || false,
            |event| {
                if let JobEvent::Followed { label, to, .. } = event {
                    followed.push((label, to));
                }
            },
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Planned);
    let to = fs::canonicalize(moved).unwrap();
    assert_eq!(followed, [("disk2".to_owned(), to)]);
}

#[test]
fn ticks_survive_a_new_run() {
    let m = Machine::new();
    m.save(TWO);
    let first = m.planned().id;
    m.tick(first, "disk2", "a.jpg", false);
    m.tick(first, "disk3", "old.jpg", true);
    let expected = m.actions(first);
    // More than once, so a kept choice is taken over again.
    for _ in 0..2 {
        assert_eq!(m.actions(m.planned().id), expected);
    }
    // Back to what the planner proposed.
    let plan = m.planned().id;
    m.tick(plan, "disk2", "a.jpg", true);
    let expected = m.actions(plan);
    assert_eq!(m.actions(m.planned().id), expected);
    assert!(expected.contains(&"copy disk2:a.jpg true".to_owned()));
}

#[test]
fn ticks_outlive_an_applied_plan() {
    let m = Machine::new();
    m.save(ONE);
    let plan = m.planned().id;
    m.tick(plan, "disk2", "a.jpg", false);
    m.apply(plan);
    let report = m.run();
    // Nothing new to review.
    assert_eq!(report.outcome, Outcome::UpToDate);
    let next = report.plan.unwrap();
    assert_eq!(
        m.actions(next),
        ["copy disk2:a.jpg false", "quarantine disk2:old.jpg false"]
    );
    assert!(!m.plans().get(next).unwrap().is_waiting());
}

#[test]
fn a_changed_file_starts_from_the_default_again() {
    let m = Machine::new();
    m.save(ONE);
    let first = m.planned().id;
    m.tick(first, "disk2", "a.jpg", false);
    m.write("disk1", "a.jpg", "photo a, edited", 2_000);
    let second = m.planned().id;
    assert!(
        m.actions(second)
            .contains(&"copy disk2:a.jpg true".to_owned())
    );
}

#[test]
fn ticks_for_a_skipped_backup_return_with_it() {
    let m = Machine::new();
    m.save(TWO);
    let first = m.planned().id;
    m.tick(first, "disk2", "a.jpg", false);
    let expected = m.actions(first);
    m.unplug("disk2");
    m.planned();
    m.planned();
    m.plug_back("disk2");
    assert_eq!(m.actions(m.planned().id), expected);
}

#[test]
fn problems_alone_leave_no_plan() {
    let m = Machine::new();
    m.save(ONE);
    for file in ["a.jpg", "b.jpg"] {
        m.write(
            "disk2",
            file,
            &fs::read_to_string(m.root("disk1").join(file)).unwrap(),
            1_000,
        );
    }
    fs::remove_file(m.root("disk2").join("old.jpg")).unwrap();
    // A folder where the source has a file.
    m.write("disk1", "clash", "a file", 1_000);
    m.write("disk2", "clash/x", "", 1_000);
    let mut settings = JobSettings::default();
    settings.plan.extra = symbolon_core::plan::Tick::Omit;
    let id = m.jobs().get("images").unwrap().id;
    m.jobs().update(id, &new(ONE, settings)).unwrap();
    let report = m.run();
    assert_eq!((report.outcome, report.plan), (Outcome::UpToDate, None));
    assert_eq!(report.problems, 1);
    assert_eq!(m.plans().total().unwrap(), 0);
}

#[test]
fn a_new_ignore_pattern_removes_its_files_from_the_next_plan() {
    let m = Machine::new();
    let id = m.save(ONE).id;
    m.write("disk1", "cache/x", "from disk1", 1_000);
    m.write("disk2", "cache/y", "from disk2!", 1_000);
    let first = m.planned().id;
    assert!(m.actions(first).iter().any(|a| a.contains("cache")));
    let mut settings = JobSettings::default();
    settings.compare = CompareOptions::default().ignore(["cache/"]);
    m.jobs().update(id, &new(ONE, settings)).unwrap();
    let actions = m.actions(m.planned().id);
    assert!(!actions.iter().any(|a| a.contains("cache")), "{actions:?}");
}

#[test]
fn an_unfinished_plan_blocks_a_run() {
    let m = Machine::new();
    m.save(ONE);
    let plan = m.planned().id;
    m.sql("UPDATE plans SET status = 'applying'");
    assert!(matches!(
        m.try_run(),
        Err(JobError::UnfinishedPlan { plan: p, .. }) if p == plan
    ));
    assert_eq!(m.last_run().outcome, Outcome::Failed);
}

#[test]
fn a_removed_location_is_named() {
    let m = Machine::new();
    m.save(TWO);
    m.catalog.remove_location("disk3").unwrap();
    assert!(matches!(
        m.try_run(),
        Err(JobError::SideRemoved { label, .. }) if label == "disk3"
    ));
}

#[test]
fn a_renamed_location_still_runs() {
    let m = Machine::new();
    m.save(ONE);
    m.catalog.rename("disk2", "vault").unwrap();
    let plan = m.planned();
    assert_eq!(plan.sides[1].label, "vault");
}

#[test]
fn two_runs_do_not_overlap() {
    let m = Machine::new();
    let id = m.save(ONE).id;
    let locks = m.dir.path().join("catalog.db-locks");
    fs::create_dir_all(&locks).unwrap();
    let held = fs::File::create(locks.join(format!("job-{id}.lock"))).unwrap();
    held.try_lock().unwrap();
    assert!(matches!(m.try_run(), Err(JobError::Running(name)) if name == "images"));
    // The other run records how it ends.
    assert_eq!(m.jobs().get("images").unwrap().last_run, None);
}

#[test]
fn a_location_that_is_being_scanned_is_unavailable() {
    let m = Machine::new();
    m.save(TWO);
    m.planned();
    let id = m.catalog.location("disk2").unwrap().id.get();
    let lock = m.dir.path().join(format!("catalog.db-locks/{id}.lock"));
    let held = fs::File::options().write(true).open(lock).unwrap();
    held.try_lock().unwrap();
    let report = m.run();
    assert_eq!(report.outcome, Outcome::Planned);
    assert_eq!(labels(&report.skipped), ["disk2"]);
}

#[test]
fn stopping_keeps_the_waiting_plan() {
    let m = Machine::new();
    let id = m.save(ONE).id;
    let waiting = m.planned().id;
    m.tick(waiting, "disk2", "a.jpg", false);
    let before = m.actions(waiting);
    m.write("disk1", "c.jpg", "photo c...", 1_000);
    // At the first event, and once everything is ready to be planned.
    for late in [false, true] {
        let stop = Arc::new(AtomicBool::new(false));
        let asked = Arc::clone(&stop);
        let report = m
            .jobs()
            .run(
                id,
                &ScanOptions::default(),
                move || asked.load(Ordering::SeqCst),
                |event| {
                    if !late || matches!(event, JobEvent::Planning) {
                        stop.store(true, Ordering::SeqCst);
                    }
                },
            )
            .unwrap();
        assert_eq!((report.outcome, report.plan), (Outcome::Interrupted, None));
        assert_eq!(m.actions(waiting), before);
        assert_eq!(m.last_run().outcome, Outcome::Interrupted);
    }
}

#[test]
fn every_end_is_recorded() {
    let m = Machine::new();
    m.save(ONE);
    m.planned();
    let run = m.last_run();
    assert_eq!((run.outcome, run.detail), (Outcome::Planned, None));
    m.unplug("disk2");
    m.run();
    let run = m.last_run();
    assert_eq!(run.outcome, Outcome::Stopped);
    assert!(run.detail.unwrap().contains("disk2"));
    m.catalog.remove_location("disk2").unwrap();
    m.try_run().unwrap_err();
    let run = m.last_run();
    assert_eq!(run.outcome, Outcome::Failed);
    assert!(run.detail.unwrap().contains("disk2"));
}

#[test]
fn a_location_used_twice_is_scanned_once() {
    let m = Machine::new();
    m.write("disk1", "in/x.jpg", "photo x", 1_000);
    fs::create_dir(m.root("disk1").join("out")).unwrap();
    m.save(&[("disk1:in", Source), ("disk1:out", Backup)]);
    let plan = m.planned();
    assert_eq!(m.actions(plan.id), ["copy disk1:out/x.jpg true"]);
    let scans: i64 = Connection::open(m.catalog.path())
        .unwrap()
        .query_row("SELECT count(*) FROM scans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(scans, 1);
    // A scan by hand in between changes nothing.
    Scanner::start(&m.catalog, "disk1", ScanOptions::default())
        .unwrap()
        .wait()
        .unwrap();
    let kinds = ActionFilter::default().kinds([ActionKind::Copy]);
    assert_eq!(m.plans().count(m.planned().id, &kinds).unwrap(), 1);
}

#[test]
fn a_plan_that_only_lacks_its_mark_blocks_nothing() {
    let m = Machine::new();
    m.save(ONE);
    m.apply(m.planned().id);
    // The program died just before it marked the plan as applied.
    m.sql("UPDATE plans SET status = 'applying'");
    assert_eq!(m.run().outcome, Outcome::UpToDate);
    m.sql("UPDATE plans SET status = 'applying' WHERE run_id IS NOT NULL");
    let id = m.jobs().get("images").unwrap().id;
    m.jobs().remove(id).unwrap();
}
