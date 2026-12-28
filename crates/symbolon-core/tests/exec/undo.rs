//! Taking back what a plan did, and the quarantine.

use std::fs;
use std::sync::Arc;

use symbolon_core::catalog::{Catalog, HashPolicy, NewLocation};
use symbolon_core::exec::{
    Checkpoint, ExecError, ExecOptions, ExecSummary, Executor, Fault, empty_quarantine,
    quarantine_runs, restore_run,
};
use symbolon_core::plan::{PlanId, PlanOptions, PlanStatus, Role};

use super::faults::{BACKUP, SOURCE, crash, crash_at, crash_when, quarantined};
use super::{Fixture, NoMounts, tree};

impl Fixture {
    fn undo(&self, plan: PlanId) -> Result<ExecSummary, ExecError> {
        Executor::undo(&self.catalog, plan, ExecOptions::default())?.wait()
    }

    fn runs(&self) -> Vec<String> {
        let runs = quarantine_runs(&self.root("bak")).unwrap();
        runs.into_iter().map(|run| run.run_id).collect()
    }
}

#[test]
fn undo_returns_the_backup_to_how_it_was() {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    let before = f.files("bak");
    let shapes = |f: &Fixture, plan| -> Vec<_> {
        let actions = f.actions(plan);
        actions
            .into_iter()
            .map(|a| (a.kind, a.target.path))
            .collect()
    };
    let plan = f.plan();
    assert!(matches!(f.undo(plan), Err(ExecError::NothingToDo)));
    f.apply(plan).unwrap();
    let summary = f.undo(plan).unwrap();
    assert_eq!((summary.done, summary.skipped, summary.failed), (4, 0, 0));
    assert_eq!(f.files("bak"), before);
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
    assert!(f.statuses(plan).iter().all(|s| s.ends_with(": undone")));
    assert!(matches!(f.undo(plan), Err(ExecError::NothingToDo)));
    assert!(matches!(f.apply(plan), Err(ExecError::NotDraft(_))));

    // The catalog is right, so the same plan comes out again, also after a scan.
    assert_eq!(shapes(&f, f.plan()), shapes(&f, plan));
    f.scan("bak");
    assert_eq!(shapes(&f, f.plan()), shapes(&f, plan));
    // What the plan had copied is kept as well.
    let run = f.info(plan).run_id.unwrap();
    assert_eq!(f.runs(), [run.clone(), format!("{run}-undo")]);
}

#[test]
fn chained_moves_are_undone_in_reverse() {
    let f = Fixture::pair(
        &[("a", "2"), ("b", "3"), ("c", "x")],
        &[("b", "2"), ("d", "3")],
    );
    let before = f.files("bak");
    let plan = f.plan();
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.skipped, summary.failed), (0, 0));
    f.undo(plan).unwrap();
    assert_eq!(f.files("bak"), before);
}

#[test]
fn undo_leaves_files_changed_since() {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let mine = [
        ("changed", "mine 1"),
        ("new/here", "mine 2"),
        ("d/added", "mine 3"),
        ("extra/x", "mine 4"),
    ];
    for (path, contents) in mine {
        f.write("bak", path, contents, 3_000);
    }
    let after = f.files("bak");
    let summary = f.undo(plan).unwrap();
    assert_eq!((summary.done, summary.skipped, summary.failed), (0, 4, 0));
    assert_eq!(f.files("bak"), after);
    for action in f.actions(plan) {
        assert!(action.detail.is_some(), "{action:?}");
    }
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
}

#[test]
fn an_interrupted_undo_continues() {
    // Copy 2, replace 4, move 2, quarantine 2.
    for at in 0..10 {
        let f = Fixture::pair(&SOURCE, &BACKUP);
        let before = f.files("bak");
        let plan = f.plan();
        f.apply(plan).unwrap();
        let run = Executor::undo(&f.catalog, plan, crash_at(at).0).unwrap();
        assert!(matches!(run.wait(), Err(ExecError::Panicked)), "step {at}");
        assert_eq!(f.info(plan).status, PlanStatus::Undoing);
        assert_eq!(Executor::unfinished(&f.catalog).unwrap(), [plan]);
        assert!(matches!(f.apply(plan), Err(ExecError::NotDraft(_))));

        let summary = f.undo(plan).unwrap();
        assert_eq!((summary.skipped, summary.failed), (0, 0), "step {at}");
        assert_eq!(f.files("bak"), before, "step {at}");
        assert_eq!(f.info(plan).status, PlanStatus::Undone);
    }
}

#[test]
fn an_interrupted_run_can_be_undone() {
    for at in 0..18 {
        let f = Fixture::pair(&SOURCE, &BACKUP);
        let before = f.files("bak");
        let plan = f.plan();
        crash(&f, plan, crash_at(at).0);
        match f.undo(plan) {
            Ok(summary) => assert_eq!((summary.skipped, summary.failed), (0, 0), "step {at}"),
            Err(error) => assert!(matches!(error, ExecError::NothingToDo), "{error}"),
        }
        assert_eq!(f.files("bak"), before, "step {at}");
    }
}

#[test]
fn restore_works_without_the_catalog_history() {
    let f = Fixture::pair(
        &[("k", "k"), ("changed", "new version")],
        &[("k", "k"), ("changed", "old"), ("d/gone", "g")],
    );
    let plan = f.plan();
    f.apply(plan).unwrap();
    let run = f.info(plan).run_id.unwrap();

    // The same drive with a catalog that knows nothing about it.
    let other = Catalog::open(f.dir.path().join("other.db"))
        .unwrap()
        .with_volumes(Arc::new(NoMounts));
    other
        .add_location(NewLocation::local("usb", f.root("bak")).hash_policy(HashPolicy::Lazy))
        .unwrap();
    let summary = restore_run(&other, "usb", &run).unwrap();
    assert_eq!((summary.files, summary.bytes), (1, 1));
    let left: Vec<_> = summary.left.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(left, ["changed"], "its place is taken");
    assert_eq!(
        f.files("bak"),
        tree(&[("k", "k"), ("changed", "new version"), ("d/gone", "g")])
    );
    assert_eq!(quarantined(&f, plan), tree(&[("changed", "old")]));

    for wrong in [
        "",
        ".",
        "..",
        "no-such-run",
        "../..",
        &format!("{run}/files"),
    ] {
        let refused = restore_run(&other, "usb", wrong);
        assert!(
            matches!(refused, Err(ExecError::NoSuchRun { .. })),
            "{wrong}"
        );
    }
}

#[test]
fn emptying_deletes_only_listed_files() {
    let f = Fixture::pair(&[("k", "k")], &[("k", "k"), ("d/gone", "g"), ("e", "ee")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let runs = quarantine_runs(&f.root("bak")).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].files, runs[0].bytes), (2, 3));
    let folder = f.quarantine(plan);
    fs::write(folder.join("files/d/not-listed"), "?").unwrap();

    let empty = |f: &Fixture| empty_quarantine(&f.catalog, "bak", &f.runs()).unwrap();
    let summary = empty(&f);
    assert_eq!(
        (summary.files, summary.bytes, summary.left.len()),
        (2, 3, 1)
    );
    assert_eq!(quarantined(&f, plan), tree(&[("d/not-listed", "?")]));

    fs::remove_file(folder.join("files/d/not-listed")).unwrap();
    let summary = empty(&f);
    assert_eq!((summary.files, summary.left.len()), (0, 0));
    assert!(!folder.exists());
    assert_eq!(f.runs(), Vec::<String>::new());
    assert_eq!(f.files("bak"), tree(&[("k", "k")]));
    // What is deleted cannot come back.
    assert_eq!(f.undo(plan).unwrap().skipped, 2);
}

#[test]
fn a_run_that_is_not_finished_is_not_emptied() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Displaced));
    let refused = empty_quarantine(&f.catalog, "bak", &f.runs());
    assert!(matches!(refused, Err(ExecError::Unfinished { plan: id }) if id == plan));
    let refused = restore_run(&f.catalog, "bak", &f.runs()[0]);
    assert!(matches!(refused, Err(ExecError::Unfinished { .. })));
    f.apply(plan).unwrap();
    assert_eq!(f.files("bak"), f.files("src"));
    assert_eq!(
        empty_quarantine(&f.catalog, "bak", &f.runs())
            .unwrap()
            .files,
        1
    );
}

#[test]
fn a_manifest_path_with_dotdot_is_refused() {
    let f = Fixture::pair(&[("k", "k")], &[("k", "k"), ("gone", "g")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let manifest = f.quarantine(plan).join("manifest.jsonl");
    let line = |path: &str| {
        format!(r#"{{"path":"{path}","size":1,"mtime_ns":null,"digest":null,"reason":"removed"}}"#)
    };
    let mut text = String::new();
    for path in ["../k", "/k", "d/../../../k", ".symbolon/location.json", ""] {
        text += &(line(path) + "\n");
    }
    // The last line was cut off by a crash.
    text += &line("gone")[..20];
    fs::write(manifest, text).unwrap();
    fs::write(f.root("bak").join(".symbolon/quarantine/k"), "k").unwrap();
    let before = f.files("bak");

    let run = f.info(plan).run_id.unwrap();
    let summary = restore_run(&f.catalog, "bak", &run).unwrap();
    assert_eq!((summary.files, summary.left.len()), (0, 5));
    let summary = empty_quarantine(&f.catalog, "bak", &[run]).unwrap();
    assert_eq!(summary.files, 0);
    assert_eq!(f.files("bak"), before);
    assert!(f.root("bak").join(".symbolon/location.json").exists());
    assert!(f.root("bak").join(".symbolon/quarantine/k").exists());
}

#[test]
fn a_manifest_continues_after_a_line_cut_off_by_a_crash() {
    let f = Fixture::pair(&[("k", "k")], &[("k", "k"), ("a", "a"), ("b", "b")]);
    let plan = f.plan();
    let options = ExecOptions::default().confirmed("bak");
    let cut = f.root("bak").join(".symbolon/quarantine");
    let options = options.checkpoint(move |_, step| {
        if step == Checkpoint::Displaced {
            for run in fs::read_dir(&cut).map_err(Fault::Error)? {
                let manifest = run.map_err(Fault::Error)?.path().join("manifest.jsonl");
                let text = fs::read_to_string(&manifest).map_err(Fault::Error)?;
                fs::write(&manifest, text + r#"{"path":"cu"#).map_err(Fault::Error)?;
            }
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().done, 2);
    assert_eq!(quarantine_runs(&f.root("bak")).unwrap()[0].files, 2);
}

/// The folders of the backup, without Symbolon's own.
fn folders(f: &Fixture) -> Vec<String> {
    fn collect(dir: &std::path::Path, prefix: &str, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = format!("{prefix}{}", entry.file_name().into_string().unwrap());
            if entry.file_type().unwrap().is_dir() && path != ".symbolon" {
                collect(&entry.path(), &format!("{path}/"), found);
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    collect(&f.root("bak"), "", &mut found);
    found.sort();
    found
}

/// The source has a file in new folders, an empty folder, and a file in a folder both have.
fn with_new_folders() -> (Fixture, PlanId) {
    let f = Fixture::new();
    fs::create_dir_all(f.root("src").join("empty/inner")).unwrap();
    f.location("src", &[("a/b/new", "1"), ("a/two", "2"), ("both/x", "3")]);
    fs::create_dir_all(f.root("bak").join("both")).unwrap();
    f.location("bak", &[("own/file", "4")]);
    let plan = f.plans();
    let plan = plan
        .create(
            &f.compare(&["src", "bak"]),
            &[Role::Source, Role::Backup],
            PlanOptions::default(),
        )
        .unwrap();
    (f, plan)
}

#[test]
fn undo_removes_the_folders_that_the_plan_created() {
    let (f, plan) = with_new_folders();
    let before = folders(&f);
    assert_eq!(before, ["both", "own"]);
    f.apply(plan).unwrap();
    let all = ["a", "a/b", "both", "empty", "empty/inner", "own"];
    assert_eq!(folders(&f), all);
    f.undo(plan).unwrap();
    assert_eq!(folders(&f), before);
    assert_eq!(f.info(plan).status, PlanStatus::Undone);

    // The catalog no longer lists them either, so they are planned again without a scan.
    let again = f.plan();
    f.apply(again).unwrap();
    assert_eq!(folders(&f), all);
}

#[test]
fn undo_keeps_folders_that_are_in_use_or_were_there() {
    let (f, plan) = with_new_folders();
    // Created by someone else after the scan.
    fs::create_dir(f.root("bak").join("empty")).unwrap();
    f.apply(plan).unwrap();
    f.write("bak", "a/mine", "mine", 3_000);
    f.undo(plan).unwrap();
    assert_eq!(folders(&f), ["a", "both", "empty", "own"]);
    assert_eq!(
        f.files("bak"),
        tree(&[("a/mine", "mine"), ("own/file", "4")])
    );
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
}

#[test]
fn an_undo_that_died_among_the_folders_continues() {
    // a, a/b, empty and empty/inner.
    for at in 0..4 {
        let (f, plan) = with_new_folders();
        f.apply(plan).unwrap();
        let left = std::sync::atomic::AtomicUsize::new(at);
        let options = ExecOptions::default().checkpoint(move |_, step| {
            use std::sync::atomic::Ordering::Relaxed;
            if step == Checkpoint::RemovingFolder && left.fetch_sub(1, Relaxed) == 0 {
                return Err(Fault::Crash);
            }
            Ok(())
        });
        let run = Executor::undo(&f.catalog, plan, options).unwrap();
        assert!(run.wait().is_err(), "folder {at}");
        assert_eq!(Executor::unfinished(&f.catalog).unwrap(), [plan]);
        f.undo(plan).unwrap();
        assert_eq!(folders(&f), ["both", "own"], "folder {at}");
        assert_eq!(f.info(plan).status, PlanStatus::Undone);
    }
}

#[test]
fn a_folder_created_for_a_copy_that_failed_is_removed_too() {
    let f = Fixture::pair(&[("d/a", "1")], &[("k", "k")]);
    let plan = f.plan();
    let options = super::confirmed().checkpoint(|_, step| match step {
        Checkpoint::TempWritten => Err(Fault::Error(std::io::ErrorKind::StorageFull.into())),
        _ => Ok(()),
    });
    Executor::start(&f.catalog, plan, options)
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(folders(&f), ["d"]);
    f.undo(plan).unwrap();
    assert_eq!(folders(&f), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_removed_is_reported() {
    use std::os::unix::fs::PermissionsExt as _;
    let (f, plan) = with_new_folders();
    f.apply(plan).unwrap();
    let folder = f.root("bak").join("empty");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    let summary = f.undo(plan).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    // `empty` itself is not empty then, which needs no words.
    let left: Vec<_> = summary
        .left_folders
        .iter()
        .map(|left| left.path.as_str())
        .collect();
    assert_eq!(left, ["bak:empty/inner"]);
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
}
