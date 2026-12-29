//! Rare timing and files that are not quite what the catalog says.

use std::fs;

use crossbeam_channel::bounded;
use symbolon_core::compare::{CompareOptions, Comparison, Side};
use symbolon_core::exec::{
    Checkpoint, ExecError, ExecOptions, ExecSummary, Executor, Fault, empty_quarantine,
    needs_confirmation, quarantine_files, quarantine_runs, restore_run,
};
use symbolon_core::pathkey::KeyOptions;
use symbolon_core::plan::{PlanError, PlanId, PlanOptions, PlanRows, PlanStatus, Role};

use super::faults::{BACKUP, SOURCE, crash, crash_at, crash_when, quarantined};
use super::{Fixture, confirmed, tree};

fn undo(f: &Fixture, plan: PlanId) -> Result<ExecSummary, ExecError> {
    Executor::undo(&f.catalog, plan, ExecOptions::default())?.wait()
}

/// A backup with other content than the catalog says, at the same size and time.
fn quietly_edited() -> Fixture {
    let f = Fixture::pair(
        &[("a", "new version"), ("to", "moved")],
        &[("a", "old"), ("from", "moved"), ("gone", "xyz")],
    );
    f.write("bak", "a", "OLD", 1_000);
    f.write("bak", "from", "MOVED", 1_000);
    f.write("bak", "gone", "XYZ", 1_000);
    f
}

#[test]
fn quietly_edited_files_survive_a_crash_and_an_undo() {
    let applied = tree(&[("a", "new version"), ("to", "MOVED")]);
    let before = tree(&[("a", "OLD"), ("from", "MOVED"), ("gone", "XYZ")]);
    // Replace 8, move 2, quarantine 2.
    for at in 0..12 {
        let f = quietly_edited();
        let plan = f.plan();
        crash(&f, plan, crash_at(at).0);
        let summary = f.apply(plan).unwrap();
        assert_eq!((summary.skipped, summary.failed), (0, 0), "step {at}");
        assert_eq!(f.files("bak"), applied, "step {at}");
        let kept = tree(&[("a", "OLD"), ("gone", "XYZ")]);
        assert_eq!(quarantined(&f, plan), kept, "step {at}");
        assert_eq!(undo(&f, plan).unwrap().done, 3, "step {at}");
        assert_eq!(f.files("bak"), before, "step {at}");
    }
    // Replace 4, move 2, quarantine 2.
    for at in 0..8 {
        let f = quietly_edited();
        let plan = f.plan();
        f.apply(plan).unwrap();
        let run = Executor::undo(&f.catalog, plan, crash_at(at).0).unwrap();
        assert!(run.wait().is_err());
        let summary = undo(&f, plan).unwrap();
        assert_eq!((summary.skipped, summary.failed), (0, 0), "step {at}");
        assert_eq!(f.files("bak"), before, "step {at}");
    }
}

#[test]
fn nothing_is_written_to_an_empty_mount_point() {
    let f = Fixture::pair(&[("d/a", "1"), ("d/b", "2")], &[]);
    let plan = f.plan();
    let (root, away) = (f.root("bak"), f.root("away"));
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Started && !away.exists() {
            fs::rename(&root, &away).map_err(Fault::Error)?;
            fs::create_dir(&root).map_err(Fault::Error)?;
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.stopped.len()), (0, 1));
    assert_eq!(fs::read_dir(f.root("bak")).unwrap().count(), 0);
    assert_eq!(f.statuses(plan), ["d/a: planned", "d/b: planned"]);
}

#[test]
fn a_run_that_died_at_its_very_end_is_finished() {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Finishing));
    assert_eq!(f.info(plan).status, PlanStatus::Applying);
    assert!(matches!(f.apply(plan), Err(ExecError::NothingToDo)));
    assert_eq!(f.info(plan).status, PlanStatus::Applied);

    let dies = crash_when(Checkpoint::Finishing);
    let run = Executor::undo(&f.catalog, plan, dies).unwrap();
    assert!(run.wait().is_err());
    // Asking for unfinished plans, or using the quarantine, is enough.
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    assert_eq!(f.info(plan).status, PlanStatus::Undone);

    let f = Fixture::pair(&SOURCE, &BACKUP);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Finishing));
    let run = f.info(plan).run_id.unwrap();
    assert_eq!(
        empty_quarantine(&f.catalog, "bak", &[run]).unwrap().files,
        2
    );
}

#[test]
fn a_run_that_did_nothing_can_be_dropped() {
    let f = Fixture::pair(&[("a", "1")], &[]);
    let plan = f.plan();
    let options = confirmed().checkpoint(|_, step| match step {
        Checkpoint::TempWritten => Err(Fault::Error(std::io::ErrorKind::StorageFull.into())),
        _ => Ok(()),
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().stopped.len(), 1);
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), [plan]);
    assert_eq!(undo(&f, plan).unwrap().done, 0);
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
}

#[test]
fn a_picked_file_brings_its_folders() {
    let f = Fixture::pair(&[("new/deep/f", "1"), ("other", "2")], &[]);
    let rows = PlanRows::Keys(["new/deep/f".to_owned()].into());
    let plan = f
        .plans()
        .create_from(
            &f.compare(&["src", "bak"]),
            &rows,
            &[Role::Source, Role::Backup],
            PlanOptions::default(),
        )
        .unwrap();
    f.apply(plan).unwrap();
    assert_eq!(f.files("bak"), tree(&[("new/deep/f", "1")]));
    undo(&f, plan).unwrap();
    assert!(!f.root("bak").join("new").exists());
}

#[test]
fn a_backup_needs_confirming_only_before_its_first_plan() {
    let f = Fixture::pair(&[("a", "1")], &[]);
    let needed = || needs_confirmation(&f.catalog.location("bak").unwrap());
    assert!(needed());
    f.apply(f.plan()).unwrap();
    assert!(!needed());
}

#[test]
fn quarantine_contents_are_paged() {
    let f = Fixture::pair(&[("k", "k")], &[("a", "1"), ("d/b", "22"), ("e", "333")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let run = f.info(plan).run_id.unwrap();
    let page = |offset, limit| {
        let (files, total) = quarantine_files(&f.root("bak"), &run, offset, limit)
            .unwrap()
            .unwrap();
        let files: Vec<_> = files
            .into_iter()
            .map(|file| (file.path, file.size))
            .collect();
        (files, total)
    };
    assert_eq!(page(1, 1), (vec![("d/b".to_owned(), Some(2))], 3));
    assert_eq!(page(3, 10), (vec![], 3));
    restore_run(&f.catalog, "bak", &run).unwrap();
    let (files, total) = page(0, 10);
    assert_eq!((files.len(), total), (3, 3));
    assert!(files.iter().all(|(_, size)| size.is_none()));
    let outside = quarantine_files(&f.root("bak"), "../x", 0, 10).unwrap();
    assert_eq!(outside, None);
}

#[test]
fn removing_a_location_does_not_lock_its_quarantine() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Displaced));
    let run = f.info(plan).run_id.unwrap();
    f.catalog.remove_location("bak").unwrap();
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    f.location("bak", &[]);
    assert_eq!(restore_run(&f.catalog, "bak", &run).unwrap().files, 1);
    assert_eq!(f.files("bak")["a"], "old");
}

#[test]
fn cancelling_an_undo_leaves_a_whole_file() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let (reached, wait_reached) = bounded(1);
    let (release, wait_release) = bounded::<()>(0);
    let options = ExecOptions::default().checkpoint(move |_, step| {
        if step == Checkpoint::Displaced {
            reached.send(()).ok();
            wait_release.recv().ok();
        }
        Ok(())
    });
    let run = Executor::undo(&f.catalog, plan, options).unwrap();
    wait_reached.recv().unwrap();
    run.cancel();
    drop(release);
    run.wait().unwrap();
    assert_eq!(f.files("bak"), tree(&[("a", "old")]));
}

#[cfg(unix)]
#[test]
fn an_undo_that_failed_can_be_tried_again() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::pair(&[("d/a", "1")], &[]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let set = |path: &std::path::Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let folder = f.root("bak").join("d");
    set(&folder, 0o555);
    let summary = undo(&f, plan).unwrap();
    set(&folder, 0o755);
    assert_eq!((summary.done, summary.failed), (0, 1));
    assert!(f.actions(plan)[0].detail.is_some());
    assert_eq!(f.info(plan).status, PlanStatus::Undoing);
    assert_eq!(undo(&f, plan).unwrap().done, 1);
    assert!(!folder.exists());
    assert_eq!(f.files("bak"), tree(&[]));
}

#[test]
fn a_run_needs_its_exact_name() {
    let f = Fixture::pair(&[("k", "k")], &[("k", "k"), ("gone", "g")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let run = f.info(plan).run_id.unwrap();
    // A filesystem that ignores case opens the same folder under this name.
    let shouted = format!("X{run}");
    fs::rename(
        f.quarantine(plan),
        f.quarantine(plan).with_file_name(&shouted),
    )
    .unwrap();
    for wrong in [
        run.as_str(),
        &format!("{shouted}/"),
        &format!("./{shouted}"),
    ] {
        let refused = restore_run(&f.catalog, "bak", wrong);
        assert!(
            matches!(refused, Err(ExecError::NoSuchRun { .. })),
            "{wrong}"
        );
    }
}

#[test]
fn a_damaged_run_does_not_hide_the_others() {
    let f = Fixture::pair(&[("k", "k")], &[("k", "k"), ("d/gone", "g")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let files = f.quarantine(plan).join("files");
    fs::remove_dir_all(files.join("d")).unwrap();
    fs::write(files.join("d"), "a file where a folder should be").unwrap();
    let runs = quarantine_runs(&f.root("bak")).unwrap();
    assert_eq!((runs.len(), runs[0].files), (1, 0));
}

/// A file that has two names for a moment is set aside before one goes.
#[test]
fn a_twin_set_aside_by_a_crash_is_cleaned_up() {
    let f = Fixture::pair(&[("new", "content")], &[("old", "content")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Publishing));
    let (root, id) = (f.root("bak"), f.actions(plan)[0].id);
    let run = f.info(plan).run_id.unwrap();
    let aside = root.join(format!(".symbolon-tmp-{run}-{id}-twin"));
    fs::hard_link(root.join("old"), root.join("new")).unwrap();
    fs::rename(root.join("old"), &aside).unwrap();
    f.apply(plan).unwrap();
    assert_eq!(f.files("bak"), f.files("src"));

    // Both were one name, which the crash left aside.
    let f = Fixture::pair(&[("new", "content")], &[("old", "content")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Publishing));
    let (root, id) = (f.root("bak"), f.actions(plan)[0].id);
    let run = f.info(plan).run_id.unwrap();
    let aside = root.join(format!(".symbolon-tmp-{run}-{id}-twin"));
    fs::rename(root.join("old"), &aside).unwrap();
    f.apply(plan).unwrap();
    assert_eq!(f.files("bak"), f.files("src"));
}

/// `kind path`, for each action.
fn planned(f: &Fixture, plan: PlanId) -> Vec<String> {
    f.actions(plan)
        .iter()
        .map(|a| format!("{} {}", a.kind.name(), a.target.path))
        .collect()
}

#[test]
fn what_the_source_location_ignores_is_not_planned_as_removed() {
    let f = Fixture::new();
    f.location_ignoring(
        "src",
        &["/pics/cache/"],
        &[("pics/a", "1"), ("pics/cache/x", "2")],
    );
    f.location(
        "bak",
        &[("cache/x", "2"), ("cache/deep/y", "3"), ("old", "4")],
    );
    // Patterns of a location count from its root, not from the compared folder.
    let plan = f.create(&["src:pics", "bak"]).unwrap();
    assert_eq!(planned(&f, plan), ["copy a", "quarantine old"]);
}

#[test]
fn a_file_the_source_location_ignores_is_not_moved_away() {
    let f = Fixture::new();
    f.location_ignoring("src", &["cache/"], &[("a", "same"), ("cache/a", "same")]);
    f.location("bak", &[("cache/a", "same")]);
    let plan = f.create(&["src", "bak"]).unwrap();
    assert_eq!(planned(&f, plan), ["copy a"]);
}

/// A plan from `src` to `bak`, matched regardless of letter case.
fn plan_ignoring_case(f: &Fixture, patterns: &[&str]) -> PlanId {
    let keys = KeyOptions {
        case_insensitive: true,
        ..KeyOptions::default()
    };
    let options = CompareOptions::default()
        .keys(keys)
        .ignore(patterns.iter().copied());
    let sides = [Side::location("src"), Side::location("bak")];
    let cmp = Comparison::new(&f.catalog, &sides, options).unwrap();
    let roles = [Role::Source, Role::Backup];
    f.plans()
        .create(&cmp, &roles, PlanOptions::default())
        .unwrap()
}

#[test]
fn ignored_folders_match_in_the_letter_case_of_the_comparison() {
    let source = [
        ("ZDJĘCIA/a", "same"),
        ("ZDJĘCIA/b", "two"),
        ("copy", "same"),
    ];
    let backup = [("zdjęcia/a", "same"), ("zdjęcia/b", "two")];
    let f = Fixture::pair(&source, &backup);
    let plan = plan_ignoring_case(&f, &["ZDJĘCIA/"]);
    assert_eq!(planned(&f, plan), ["copy copy"]);

    let f = Fixture::new();
    f.location_ignoring("src", &["ZDJĘCIA/"], &source);
    f.location("bak", &backup);
    let plan = plan_ignoring_case(&f, &[]);
    assert_eq!(planned(&f, plan), ["copy copy"]);
}

#[test]
fn relaxed_matching_never_shrinks_what_the_source_ignores() {
    let f = Fixture::new();
    let source = [("x.jpg", "same"), ("y.jpg", "two"), ("copy", "same")];
    f.location_ignoring("src", &["*.jpg", "!*.JPG"], &source);
    f.location("bak", &[("x.jpg", "same"), ("y.jpg", "two")]);
    let plan = plan_ignoring_case(&f, &[]);
    assert_eq!(planned(&f, plan), ["copy copy"]);
}

#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_unicode_are_ignored_like_in_a_scan() {
    use std::os::unix::ffi::OsStrExt as _;
    let f = Fixture::new();
    let name = std::ffi::OsStr::from_bytes(b"dir\xE9");
    for label in ["src", "bak"] {
        fs::create_dir(f.root(label)).unwrap();
        fs::write(f.root(label).join(name), "x").unwrap();
    }
    f.location_ignoring("src", &["dir?"], &[("a", "1")]);
    f.location("bak", &[]);
    let plan = f.create(&["src", "bak"]).unwrap();
    assert_eq!(planned(&f, plan), ["copy a"]);
}

#[test]
fn what_the_backup_location_ignores_is_not_copied() {
    let f = Fixture::new();
    f.location("src", &[("a.raw", "1"), ("b.jpg", "2"), ("skip/c", "3")]);
    f.location_ignoring("bak", &["*.raw", "/in/skip/"], &[]);
    f.location("bak2", &[]);
    let plan = f.create(&["src", "bak:in", "bak2"]).unwrap();
    assert_eq!(
        planned(&f, plan),
        ["copy a.raw", "copy b.jpg", "copy in/b.jpg", "copy skip/c"]
    );
}

#[test]
fn a_file_the_backup_would_ignore_at_its_new_path_stays() {
    let f = Fixture::new();
    f.location("src", &[("cache/a", "same"), ("b", "1")]);
    f.location_ignoring("bak", &["cache/"], &[("a", "same"), ("b", "1")]);
    let error = f.create(&["src", "bak"]).unwrap_err();
    assert!(matches!(error, PlanError::NothingToPlan), "{error}");
}
