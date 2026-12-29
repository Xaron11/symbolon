//! Saved comparisons: storing, changing and removing them (ADR-0029).

#![cfg(feature = "local")]
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers fail loudly by design"
)]

use std::fs;
use std::io;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::Connection;
use symbolon_core::catalog::{Catalog, CatalogError, ImportOptions, NewLocation};
use symbolon_core::compare::{CompareError, CompareOptions, Comparison, Side};
use symbolon_core::hash::HashAlgo;
use symbolon_core::identity::{Mount, Volumes};
use symbolon_core::job::{Job, JobError, JobSettings, Jobs, NewJob, Outcome};
use symbolon_core::pathkey::KeyOptions;
use symbolon_core::plan::{PlanId, PlanOptions, Plans, Role, Tick};
use symbolon_core::scan::{ScanOptions, Scanner};

use Role::{Backup, CompareOnly, Source};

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
    /// Empty, unscanned locations `disk1`, `disk2` and `disk3`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(dir.path().join("catalog.db"))
            .unwrap()
            .with_volumes(Arc::new(NoMounts));
        let f = Self { dir, catalog };
        for label in ["disk1", "disk2", "disk3"] {
            f.location(label, HashAlgo::default());
        }
        f
    }

    fn location(&self, label: &str, algo: HashAlgo) {
        let root = self.dir.path().join(label);
        fs::create_dir(&root).unwrap();
        self.catalog
            .add_location(NewLocation::local(label, root).hash_algo(algo))
            .unwrap();
    }

    fn jobs(&self) -> Jobs {
        Jobs::open(&self.catalog).unwrap()
    }

    fn save(&self, name: &str, sides: &[(&str, Role)]) -> Result<Job, JobError> {
        self.jobs().add(&new(name, sides))
    }

    /// The message that refuses these sides.
    fn refused(&self, sides: &[(&str, Role)]) -> String {
        match self.save("images", sides) {
            Err(JobError::Shape(message)) => message,
            other => panic!("expected a refused shape, got {other:?}"),
        }
    }

    fn sql(&self, text: &str) {
        let conn = Connection::open(self.catalog.path()).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch(text).unwrap();
    }
}

fn new(name: &str, sides: &[(&str, Role)]) -> NewJob {
    NewJob {
        name: name.to_owned(),
        sides: sides
            .iter()
            .map(|(side, role)| (side.parse().unwrap(), *role))
            .collect(),
        settings: JobSettings::default(),
    }
}

/// `side role`, for each side.
fn sides(job: &Job) -> Vec<String> {
    job.sides
        .iter()
        .map(|side| format!("{} {}", side.side, side.role))
        .collect()
}

const IMAGES: &[(&str, Role)] = &[("disk1", Source), ("disk2:copy/images", Backup)];

#[test]
fn a_saved_comparison_keeps_its_sides_and_settings() {
    let f = Fixture::new();
    let mut job = new("images", IMAGES);
    job.sides.push((Side::location("disk3"), CompareOnly));
    job.settings.plan = PlanOptions {
        new_files: Tick::Unticked,
        changed: Tick::Omit,
        extra: Tick::Ticked,
        permissions: true,
    };
    job.settings.compare = CompareOptions::default()
        .keys(KeyOptions {
            nfc: true,
            case_insensitive: true,
        })
        .assume_equal_within(Duration::from_millis(1_500))
        .ignore(["*.tmp", "!keep.tmp", "cache/"]);
    let saved = f.jobs().add(&job).unwrap();
    assert_eq!((&saved.name, &saved.settings), (&job.name, &job.settings));
    assert_eq!(saved.last_run, None);
    let expected = ["disk1 source", "disk2:copy/images backup", "disk3 compare"];
    assert_eq!(sides(&saved), expected);
    assert!(saved.sides.iter().all(|side| !side.removed));

    f.save("albums", &[("disk1", CompareOnly), ("disk2", CompareOnly)])
        .unwrap();
    let reopened = Jobs::open(&Catalog::open(f.catalog.path()).unwrap()).unwrap();
    assert_eq!(reopened.get("images").unwrap(), saved);
    let names: Vec<_> = reopened
        .list()
        .unwrap()
        .into_iter()
        .map(|j| j.name)
        .collect();
    assert_eq!(names, ["albums", "images"]);
    assert!(matches!(reopened.get("nope"), Err(JobError::NotFound(name)) if name == "nope"));
}

#[test]
fn names_are_checked() {
    let f = Fixture::new();
    for name in ["", " a", "a/b", "a:b", "12", "+12"] {
        let error = f.save(name, IMAGES).unwrap_err();
        assert!(
            matches!(&error, JobError::InvalidName(n) if n == name),
            "{name:?}: {error}"
        );
    }
    f.save("images 2026", IMAGES).unwrap();
    f.save("images", IMAGES).unwrap();
    let error = f.save("images", IMAGES).unwrap_err();
    assert!(
        matches!(&error, JobError::NameTaken(n) if n == "images"),
        "{error}"
    );
}

#[test]
fn shapes_are_checked() {
    let f = Fixture::new();
    assert!(f.refused(&[("disk1", CompareOnly)]).contains("two"));
    assert!(f.refused(&[]).contains("two"));
    let several = f.refused(&[("disk1", Source), ("disk2", Source), ("disk3", Backup)]);
    assert!(several.contains("not supported yet"), "{several}");
    assert!(
        f.refused(&[("disk1", Backup), ("disk2", Backup)])
            .contains("source")
    );
    assert!(
        f.refused(&[("disk1", Source), ("disk2", CompareOnly)])
            .contains("backup")
    );
    assert!(matches!(
        f.save("images", &[("disk1", Source), ("nope", Backup)]),
        Err(JobError::Catalog(CatalogError::LocationNotFound(label))) if label == "nope"
    ));
    let mut job = new("images", IMAGES);
    job.settings.compare = CompareOptions::default().ignore(["a{b"]);
    assert!(matches!(
        f.jobs().add(&job),
        Err(JobError::Compare(CompareError::InvalidPattern { pattern, .. })) if pattern == "a{b"
    ));
    // Patterns are stored one per line, so this one would come back as two.
    for pattern in ["a\nb", "a\r"] {
        job.settings.compare = CompareOptions::default().ignore([pattern]);
        assert!(matches!(
            f.jobs().add(&job),
            Err(JobError::Compare(CompareError::InvalidPattern { pattern: p, .. })) if p == pattern
        ));
    }
    assert_eq!(f.jobs().list().unwrap(), []);
}

#[test]
fn only_local_locations_can_be_written_to_or_copied_from() {
    let f = Fixture::new();
    fs::write(f.dir.path().join("disk1/a"), "1").unwrap();
    Scanner::start(&f.catalog, "disk1", ScanOptions::default())
        .unwrap()
        .wait()
        .unwrap();
    let file = f.dir.path().join("far.symbolon");
    f.catalog.export("disk1", &file).unwrap();
    let options = ImportOptions::default().as_label("far");
    f.catalog.import(&file, &options).unwrap();

    assert!(
        f.refused(&[("disk1", Source), ("far", Backup)])
            .contains("far")
    );
    assert!(
        f.refused(&[("far", Source), ("disk2", Backup)])
            .contains("far")
    );
    let sides = [("disk1", Source), ("disk2", Backup), ("far", CompareOnly)];
    f.save("images", &sides).unwrap();
}

#[test]
fn sides_must_share_an_algorithm() {
    let f = Fixture::new();
    f.location("old", HashAlgo::Sha256);
    assert!(matches!(
        f.save("images", &[("disk1", Source), ("old", Backup)]),
        Err(JobError::Compare(CompareError::AlgorithmMismatch(sides))) if sides.len() == 2
    ));
}

#[test]
fn overlapping_sides_are_refused() {
    let f = Fixture::new();
    let message = f.refused(&[("disk1", Source), ("disk1:copy", Backup)]);
    assert!(message.contains("overlap"), "{message}");
    f.save("inside", &[("disk1:a", Source), ("disk1:b", Backup)])
        .unwrap();
    let compared = [
        ("disk1", Source),
        ("disk2", Backup),
        ("disk2:old", CompareOnly),
    ];
    f.save("compared", &compared).unwrap();
}

#[test]
fn a_renamed_location_keeps_its_place_and_a_removed_one_is_marked() {
    let f = Fixture::new();
    f.save("images", IMAGES).unwrap();
    f.catalog.rename("disk2", "usb").unwrap();
    let job = f.jobs().get("images").unwrap();
    assert_eq!(sides(&job), ["disk1 source", "usb:copy/images backup"]);

    f.catalog.remove_location("usb").unwrap();
    f.location("usb", HashAlgo::default());
    let job = f.jobs().get("images").unwrap();
    assert_eq!(sides(&job), ["disk1 source", "usb:copy/images backup"]);
    assert_eq!((job.sides[0].removed, job.sides[1].removed), (false, true));
}

#[test]
fn updating_replaces_sides_and_settings_but_keeps_the_last_run() {
    let f = Fixture::new();
    let id = f.save("images", IMAGES).unwrap().id;
    f.save("other", IMAGES).unwrap();
    f.sql(
        "UPDATE jobs SET last_run_at = 1000, last_outcome = 'stopped', last_detail = 'disk1: gone'
             WHERE name = 'images';
         INSERT INTO job_choices (job_id, kind, dst_location_id, dst_path_raw, ticked)
             SELECT 1, 'copy', id, x'61', 0 FROM locations WHERE label IN ('disk2', 'disk3');",
    );
    let mut changed = new("photos", &[("disk1", Source), ("disk3", Backup)]);
    changed.settings.plan.extra = Tick::Omit;
    let job = f.jobs().update(id, &changed).unwrap();
    assert_eq!((job.id, job.name.as_str()), (id, "photos"));
    assert_eq!(sides(&job), ["disk1 source", "disk3 backup"]);
    assert_eq!(job.settings.plan.extra, Tick::Omit);
    let last = job.last_run.unwrap();
    assert_eq!(last.at, UNIX_EPOCH + Duration::from_secs(1));
    assert_eq!(last.outcome, Outcome::Stopped);
    assert_eq!(last.detail.as_deref(), Some("disk1: gone"));

    // Choices for a backup that is no longer part of it are of no use.
    let kept: i64 = Connection::open(f.catalog.path())
        .unwrap()
        .query_row("SELECT count(*) FROM job_choices", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 1);

    let taken = f.jobs().update(id, &new("other", IMAGES)).unwrap_err();
    assert!(matches!(taken, JobError::NameTaken(_)), "{taken}");
    assert_eq!(f.jobs().get("photos").unwrap().sides.len(), 2);
}

#[test]
fn removing_keeps_applied_plans_and_deletes_a_waiting_one() {
    let f = Fixture::new();
    let id = f.save("images", IMAGES).unwrap().id;
    f.sql(
        "INSERT INTO plans (id, created_at, status, hash_algo, job_id) VALUES
             (1, 0, 'applied', 'blake3', 1), (2, 0, 'applying', 'blake3', 1),
             (3, 0, 'draft', 'blake3', 1), (4, 0, 'draft', 'blake3', NULL);
         INSERT INTO plan_sides
             (plan_id, side_index, location_id, label, root_raw, path_encoding, subpath_raw, role)
             SELECT 2, 1, id, label, x'2F', 'posix', x'', 'backup' FROM locations
             WHERE label = 'disk2';
         INSERT INTO plan_actions (plan_id, seq, kind, ticked, dst_side, dst_path_raw)
             VALUES (2, 0, 'copy', 1, 1, x'61');",
    );
    let error = f.jobs().remove(id).unwrap_err();
    assert!(
        matches!(&error, JobError::UnfinishedPlan { name, plan } if name == "images" && plan.get() == 2),
        "{error}"
    );
    f.sql("UPDATE plans SET closed = 1 WHERE id = 2");
    f.jobs().remove(id).unwrap();
    assert!(matches!(f.jobs().get("images"), Err(JobError::NotFound(_))));
    assert!(matches!(f.jobs().remove(id), Err(JobError::NotFound(_))));
    let plans = Plans::open(&f.catalog).unwrap();
    let left = [1, 2, 3, 4].map(|id| plans.get(PlanId::from_i64(id)).is_ok());
    assert_eq!(left, [true, true, false, true]);
}

#[test]
fn the_number_of_a_deleted_plan_is_not_used_again() {
    let f = Fixture::new();
    fs::write(f.dir.path().join("disk1/a.txt"), "a").unwrap();
    for label in ["disk1", "disk2"] {
        Scanner::start(&f.catalog, label, ScanOptions::default())
            .unwrap()
            .wait()
            .unwrap();
    }
    let sides = [Side::location("disk1"), Side::location("disk2")];
    let cmp = Comparison::new(&f.catalog, &sides, CompareOptions::default()).unwrap();
    let plans = Plans::open(&f.catalog).unwrap();
    let plan = || {
        plans
            .create(&cmp, &[Source, Backup], PlanOptions::default())
            .unwrap()
    };
    let deleted = plan();
    let id = f.save("images", IMAGES).unwrap().id;
    f.sql("UPDATE plans SET job_id = 1");
    f.jobs().remove(id).unwrap();
    assert!(plans.get(deleted).is_err());
    // Someone may still be about to approve the deleted one by its number.
    assert!(plan() > deleted);
}

#[test]
fn a_running_comparison_cannot_be_removed() {
    let f = Fixture::new();
    let id = f.save("images", IMAGES).unwrap().id;
    let locks = f.dir.path().join("catalog.db-locks");
    fs::create_dir_all(&locks).unwrap();
    let held = fs::File::create(locks.join(format!("job-{id}.lock"))).unwrap();
    held.try_lock().unwrap();
    assert!(matches!(f.jobs().remove(id), Err(JobError::Running(name)) if name == "images"));
    drop(held);
    f.jobs().remove(id).unwrap();
}
