//! Runs that die halfway: nothing is lost, and starting again finishes the plan.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use proptest::prelude::*;
use symbolon_core::catalog::Whereabouts;
use symbolon_core::exec::{
    Checkpoint, ExecError, ExecOptions, Executor, Fault, empty_quarantine, quarantine_runs,
    unfinished_run,
};
use symbolon_core::plan::{ActionFilter, ActionKind, ActionStatus, PlanId, PlanStatus, Selection};

use super::{Fixture, collect, confirmed, tree};

pub(super) const SOURCE: [(&str, &str); 4] = [
    ("changed", "new version"),
    ("new/here", "moved"),
    ("d/added", "added"),
    ("same", "same"),
];
pub(super) const BACKUP: [(&str, &str); 4] = [
    ("changed", "old"),
    ("old/there", "moved"),
    ("extra/x", "extra"),
    ("same", "same"),
];

/// Options that count the steps and die at step `at`.
pub(super) fn crash_at(at: usize) -> (ExecOptions, Arc<AtomicUsize>) {
    let steps = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&steps);
    let options = confirmed().checkpoint(move |_, _| {
        if count.fetch_add(1, Ordering::SeqCst) == at {
            Err(Fault::Crash)
        } else {
            Ok(())
        }
    });
    (options, steps)
}

pub(super) fn crash_when(step: Checkpoint) -> ExecOptions {
    confirmed().checkpoint(move |_, reached| {
        if reached == step {
            Err(Fault::Crash)
        } else {
            Ok(())
        }
    })
}

pub(super) fn crash(f: &Fixture, plan: PlanId, options: ExecOptions) {
    let result = Executor::start(&f.catalog, plan, options).unwrap().wait();
    assert!(matches!(result, Err(ExecError::Panicked)), "{result:?}");
}

/// Every file of the backup, with Symbolon's own.
fn everything(f: &Fixture) -> BTreeMap<String, String> {
    let mut files = f.files("bak");
    let own = f.root("bak").join(".symbolon");
    if own.exists() {
        collect(&own, "own/", &mut files);
    }
    files
}

/// Files in quarantine by their original path.
pub(super) fn quarantined(f: &Fixture, plan: PlanId) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let kept = f.quarantine(plan).join("files");
    if kept.exists() {
        collect(&kept, "", &mut files);
    }
    files
}

#[test]
fn a_crash_at_any_step_loses_nothing() {
    let whole = Fixture::pair(&SOURCE, &BACKUP);
    let plan = whole.plan();
    let (options, steps) = crash_at(usize::MAX);
    let run = Executor::start(&whole.catalog, plan, options).unwrap();
    run.wait().unwrap();
    let steps = steps.load(Ordering::SeqCst);
    // Copy 6, replace 8, move 2, quarantine 2, and the end of the run.
    assert_eq!(steps, 19);

    for at in 0..steps - 1 {
        let f = Fixture::pair(&SOURCE, &BACKUP);
        let plan = f.plan();
        crash(&f, plan, crash_at(at).0);
        let left: BTreeSet<String> = everything(&f).into_values().collect();
        for (path, contents) in BACKUP {
            assert!(left.contains(contents), "step {at} lost {path}");
        }
        for (path, contents) in f.files("bak") {
            let whole = SOURCE.iter().chain(&BACKUP);
            let known = whole.clone().any(|(p, c)| *p == path && *c == contents);
            assert!(
                known || path.contains(".symbolon-tmp-"),
                "step {at} left {contents:?} at {path}"
            );
        }
        assert_eq!(Executor::unfinished(&f.catalog).unwrap(), [plan]);

        let summary = f.apply(plan).unwrap();
        assert_eq!((summary.skipped, summary.failed), (0, 0), "step {at}");
        assert_eq!(f.files("bak"), f.files("src"), "step {at}");
        assert_eq!(
            quarantined(&f, plan),
            quarantined(&whole, plan),
            "step {at}"
        );
        assert!(f.statuses(plan).iter().all(|s| s.ends_with(": done")));
        assert_eq!(f.info(plan).status, PlanStatus::Applied);
        assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
        for action in f.actions(plan) {
            let copied = matches!(action.kind, ActionKind::Copy | ActionKind::Replace);
            assert_eq!(
                copied,
                action.target.state.is_some() && action.kind != ActionKind::Move
            );
        }
        assert!(f.nothing_differs(), "step {at}: the catalog is right");
        f.scan("bak");
        assert!(f.nothing_differs(), "step {at}: and a scan agrees");
    }
}

/// Without a rename that never replaces, a file has two names for a moment.
#[test]
fn a_crash_between_two_names_is_settled() {
    let f = Fixture::pair(&[("a", "content")], &[]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Publishing));
    let temp = f.files("bak").into_keys().next().unwrap();
    let root = f.root("bak");
    fs::hard_link(root.join(temp), root.join("a")).unwrap();
    assert_eq!(f.apply(plan).unwrap().done, 1);
    assert_eq!(f.files("bak"), f.files("src"));

    let f = Fixture::pair(&[("new", "content")], &[("old", "content")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Publishing));
    let root = f.root("bak");
    fs::hard_link(root.join("old"), root.join("new")).unwrap();
    assert_eq!(f.apply(plan).unwrap().done, 1);
    assert_eq!(f.files("bak"), f.files("src"));

    for source in [&[("a", "new version"), ("k", "k")][..], &[("k", "k")]] {
        let f = Fixture::pair(source, &[("a", "old"), ("k", "k")]);
        let plan = f.plan();
        crash(&f, plan, crash_when(Checkpoint::Displacing));
        let kept = f.quarantine(plan).join("files");
        fs::create_dir_all(&kept).unwrap();
        fs::hard_link(f.root("bak").join("a"), kept.join("a")).unwrap();
        assert_eq!(f.apply(plan).unwrap().done, 1);
        assert_eq!(f.files("bak"), f.files("src"));
        assert_eq!(quarantined(&f, plan), tree(&[("a", "old")]));
    }
}

#[test]
fn a_damaged_temporary_file_is_copied_again() {
    for step in [Checkpoint::Publishing, Checkpoint::Displaced] {
        let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
        let plan = f.plan();
        crash(&f, plan, crash_when(step));
        let temp = f
            .files("bak")
            .into_keys()
            .find(|name| name.starts_with(".symbolon-tmp-"));
        fs::write(f.root("bak").join(temp.unwrap()), "bad version").unwrap();
        assert_eq!(f.apply(plan).unwrap().done, 1);
        assert_eq!(f.files("bak"), f.files("src"));
        assert_eq!(quarantined(&f, plan), tree(&[("a", "old")]));
    }
}

#[test]
fn a_drive_swapped_after_a_crash_is_refused() {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    let plan = f.plan();
    crash(&f, plan, crash_at(7).0);
    let root = f.root("bak");
    fs::rename(&root, f.root("away")).unwrap();
    f.write("bak", "changed", "of another drive", 1_000);
    let id = r#"{"version":1,"id":"00000000000000000000000000000002"}"#;
    f.write("bak", ".symbolon/location.json", id, 1_000);
    let refused = f.apply(plan);
    assert!(matches!(
        refused,
        Err(ExecError::NotHere {
            whereabouts: Whereabouts::WrongMarker { .. },
            ..
        })
    ));
    assert_eq!(f.files("bak"), tree(&[("changed", "of another drive")]));

    fs::remove_dir_all(&root).unwrap();
    fs::rename(f.root("away"), &root).unwrap();
    f.apply(plan).unwrap();
    assert_eq!(f.files("bak"), f.files("src"));
}

#[test]
fn a_file_put_at_the_destination_after_a_crash_is_kept() {
    // A copy, a replacement whose old version is in quarantine already, and a move.
    let cases: [(&[_], &[_], Checkpoint); 3] = [
        (&[("a", "new version")], &[], Checkpoint::Publishing),
        (
            &[("a", "new version")],
            &[("a", "old")],
            Checkpoint::Displaced,
        ),
        (&[("a", "x")], &[("b", "x")], Checkpoint::Publishing),
    ];
    for (source, backup, step) in cases {
        let f = Fixture::pair(source, backup);
        let plan = f.plan();
        crash(&f, plan, crash_when(step));
        f.write("bak", "a", "mine", 2_000);
        let summary = f.apply(plan).unwrap();
        assert_eq!((summary.done, summary.skipped), (0, 1));
        let files = f.files("bak");
        assert_eq!(files["a"], "mine");
        assert!(!files.keys().any(|name| name.contains("tmp")), "{files:?}");
        let left: Vec<String> = everything(&f).into_values().collect();
        for (_, contents) in backup {
            assert!(left.iter().any(|c| c == contents));
        }
        let action = f.actions(plan).remove(0);
        assert_eq!(action.status, ActionStatus::Skipped);
        if step == Checkpoint::Displaced {
            assert!(action.detail.unwrap().contains("quarantine"));
        }
    }
}

#[cfg(unix)]
#[test]
fn what_could_not_be_taken_back_is_settled_later() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::pair(&[("d/a", "new version")], &[("d/a", "old")]);
    let plan = f.plan();
    crash(&f, plan, crash_when(Checkpoint::Displaced));
    let set = |path: &std::path::Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let folder = f.root("bak").join("d");
    set(&folder, 0o555);
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.stopped.len()), (0, 1));
    assert!(!f.statuses(plan)[0].ends_with("planned"));
    set(&folder, 0o755);
    assert_eq!(f.apply(plan).unwrap().done, 1);
    assert_eq!(f.files("bak"), f.files("src"));
    assert_eq!(quarantined(&f, plan), tree(&[("d/a", "old")]));
}

fn files() -> impl Strategy<Value = BTreeMap<&'static str, &'static str>> {
    let path = prop::sample::select(&["a", "b", "c/x", "c/y", "d/e/z"][..]);
    let contents = prop::sample::select(&["p", "q", "rr", ""][..]);
    prop::collection::btree_map(path, contents, 1..5)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn a_continued_run_ends_like_an_uninterrupted_one(
        source in files(),
        backup in files(),
        crashes in prop::collection::vec(0_usize..20, 1..3),
    ) {
        prop_assume!(source != backup);
        let source: Vec<_> = source.into_iter().collect();
        let backup: Vec<_> = backup.into_iter().collect();
        let whole = Fixture::pair(&source, &backup);
        let plan = whole.plan();
        whole.apply(plan).unwrap();

        let f = Fixture::pair(&source, &backup);
        prop_assert_eq!(f.plan(), plan);
        for at in crashes {
            // It finishes if there are fewer steps than that.
            match Executor::start(&f.catalog, plan, crash_at(at).0) {
                Ok(run) => { run.wait().ok(); }
                Err(error) => prop_assert!(matches!(error, ExecError::NothingToDo)),
            }
        }
        match f.apply(plan) {
            Ok(summary) => prop_assert_eq!(summary.failed + summary.skipped, 0),
            Err(error) => prop_assert!(matches!(error, ExecError::NothingToDo)),
        }
        prop_assert_eq!(f.files("bak"), whole.files("bak"));
        prop_assert_eq!(quarantined(&f, plan), quarantined(&whole, plan));
    }
}

/// Unplugs or plugs in the backup `label`.
fn away(f: &Fixture, label: &str) {
    fs::rename(f.root(label), f.root(&format!("{label}-away"))).unwrap();
}

fn back(f: &Fixture, label: &str) {
    fs::rename(f.root(&format!("{label}-away")), f.root(label)).unwrap();
}

/// A plan to `bak`, which was finished, and to `bak2`, which went away during a file.
fn half_applied() -> (Fixture, PlanId) {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    f.location("bak2", &BACKUP);
    let plan = f.plan_to(&["src", "bak", "bak2"]);
    let options = confirmed().checkpoint(|label, step| {
        if label == "bak2" && step == Checkpoint::TempVerified {
            Err(Fault::Crash)
        } else {
            Ok(())
        }
    });
    crash(&f, plan, options);
    away(&f, "bak2");
    (f, plan)
}

#[test]
fn closing_keeps_what_was_done_and_drops_the_rest() {
    let f = Fixture::pair(&[("a", "a"), ("b", "b")], &[("k", "k")]);
    let plan = f.plan();
    // The disk is full at the second file.
    let copied = AtomicUsize::new(0);
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::TempWritten && copied.fetch_add(1, Ordering::SeqCst) == 1 {
            Err(Fault::Error(std::io::ErrorKind::StorageFull.into()))
        } else {
            Ok(())
        }
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().stopped.len(), 1);
    assert_eq!(f.info(plan).status, PlanStatus::Applying);

    Executor::close(&f.catalog, plan).unwrap();
    let info = f.info(plan);
    assert_eq!((info.status, info.closed), (PlanStatus::Applied, true));
    assert_eq!(f.statuses(plan), ["a: done", "b: skipped", "k: skipped"]);
    let detail = f.actions(plan)[1].detail.clone();
    assert_eq!(detail.as_deref(), Some("the plan was closed"));
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    assert!(matches!(f.apply(plan), Err(ExecError::NothingToDo)));

    Executor::undo(&f.catalog, plan, confirmed())
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(f.files("bak"), tree(&[("k", "k")]));
}

#[test]
fn a_closed_plan_can_be_undone_on_the_drive_that_is_there() {
    let (f, plan) = half_applied();
    let undo = || Executor::undo(&f.catalog, plan, confirmed());
    assert!(matches!(undo(), Err(ExecError::NotHere { .. })));
    Executor::close(&f.catalog, plan).unwrap();
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    undo().unwrap().wait().unwrap();
    assert_eq!(f.files("bak"), tree(&BACKUP));
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    // With nothing but the missing drive left, that is what it says.
    assert!(matches!(undo(), Err(ExecError::NotHere { label, .. }) if label == "bak2"));

    back(&f, "bak2");
    undo().unwrap().wait().unwrap();
    assert_eq!(f.files("bak2"), tree(&BACKUP));
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
}

#[test]
fn a_half_written_file_is_settled_before_the_next_plan_writes() {
    let copy = [
        Checkpoint::Started,
        Checkpoint::TempWritten,
        Checkpoint::TempVerified,
        Checkpoint::Copied,
        Checkpoint::Publishing,
        Checkpoint::Published,
    ];
    let replace = [Checkpoint::Displacing, Checkpoint::Displaced];
    let cases = copy
        .iter()
        .map(|step| (step, false))
        .chain(copy.iter().chain(&replace).map(|step| (step, true)));
    for (&step, replaces) in cases {
        let old: &[_] = if replaces { &[("a", "old")] } else { &[] };
        let f = Fixture::pair(&[("a", "new version")], old);
        let first = f.plan();
        crash(&f, first, crash_when(step));
        away(&f, "bak");
        Executor::close(&f.catalog, first).unwrap();
        assert!(f.info(first).closed);
        back(&f, "bak");

        f.write("src", "z", "another", 1_000);
        f.scan("src");
        let next = f.plan();
        let others = ActionFilter::default().under("a");
        f.plans()
            .tick(next, &Selection::Matching(others), false)
            .unwrap();
        f.apply(next).unwrap();

        let case = format!("{step:?}, replaces: {replaces}");
        let mut files = f.files("bak");
        assert_eq!(files.remove("z").as_deref(), Some("another"), "{case}");
        let left = files.remove("a");
        assert!(
            left.as_deref() == Some("new version") || left.as_deref() == replaces.then_some("old"),
            "{case}: {left:?}"
        );
        assert_eq!(files, BTreeMap::new(), "{case}");
        assert_eq!(f.info(first).status, PlanStatus::Applied, "{case}");
        let status = f.actions(first)[0].status;
        let expected = if left.as_deref() == Some("new version") {
            ActionStatus::Done
        } else {
            ActionStatus::Skipped
        };
        assert_eq!(status, expected, "{case}");
    }
}

#[test]
fn closing_a_plan_that_is_being_undone_leaves_it_to_be_undone_later() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    // The new version is away, and the old one is not back yet.
    let run = Executor::undo(&f.catalog, plan, crash_when(Checkpoint::Displaced)).unwrap();
    assert!(matches!(run.wait(), Err(ExecError::Panicked)));
    assert_eq!(f.files("bak"), BTreeMap::new());
    Executor::close(&f.catalog, plan).unwrap();
    assert_eq!(Executor::unfinished(&f.catalog).unwrap(), []);
    let run = Executor::undo(&f.catalog, plan, confirmed()).unwrap();
    run.wait().unwrap();
    assert_eq!(f.files("bak"), tree(&[("a", "old")]));
    assert_eq!(f.info(plan).status, PlanStatus::Undone);
}

#[test]
fn only_a_plan_that_stopped_halfway_can_be_closed() {
    let f = Fixture::pair(&SOURCE, &BACKUP);
    let plan = f.plan();
    let close = |plan| Executor::close(&f.catalog, plan);
    assert!(matches!(close(plan), Err(ExecError::NothingToDo)));

    let catalog = f.catalog.clone();
    let refused = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&refused);
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Started
            && matches!(Executor::close(&catalog, plan), Err(ExecError::Busy { .. }))
        {
            count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    run.wait().unwrap();
    assert!(refused.load(Ordering::SeqCst) > 0);
    assert!(matches!(close(plan), Err(ExecError::NothingToDo)));
    assert!(!f.info(plan).closed);
}

#[test]
fn a_drive_that_goes_away_while_settling_keeps_the_action_open() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let first = f.plan();
    crash(&f, first, crash_when(Checkpoint::Displaced));
    Executor::close(&f.catalog, first).unwrap();
    let before = f.actions(first)[0].status;
    f.write("src", "z", "another", 1_000);
    f.scan("src");
    let next = f.plan();
    f.plans()
        .tick(
            next,
            &Selection::Matching(ActionFilter::default().under("a")),
            false,
        )
        .unwrap();

    // Its empty mount point is left, where nothing seems to have been started.
    let (root, away) = (f.root("bak"), f.root("bak-away"));
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Settling {
            fs::rename(&root, &away).unwrap();
            fs::create_dir(&root).unwrap();
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, next, options).unwrap();
    assert_eq!(run.wait().unwrap().stopped.len(), 1);
    assert_eq!(f.actions(first)[0].status, before);
    assert_eq!(f.info(first).status, PlanStatus::Applying);

    fs::remove_dir(f.root("bak")).unwrap();
    back(&f, "bak");
    f.apply(next).unwrap();
    assert!(f.files("bak").contains_key("a"));
    assert_eq!(f.info(first).status, PlanStatus::Applied);
}

#[test]
fn closing_frees_the_quarantine_of_the_drive_that_is_there() {
    for undo in [false, true] {
        let (f, plan) = half_applied();
        let run = f.info(plan).run_id.unwrap();
        let holds = |label| unfinished_run(&f.catalog, label, &run).unwrap();
        assert_eq!(holds("bak"), Some(plan));
        Executor::close(&f.catalog, plan).unwrap();
        if undo {
            let undone = Executor::undo(&f.catalog, plan, confirmed()).unwrap();
            undone.wait().unwrap();
        }
        assert_eq!(holds("bak"), None);
        assert_eq!(holds("bak2"), Some(plan));
        for kept in quarantine_runs(&f.root("bak")).unwrap() {
            empty_quarantine(&f.catalog, "bak", &[kept.run_id]).unwrap();
        }
        assert_eq!(quarantine_runs(&f.root("bak")).unwrap().len(), 0);
    }
}

#[test]
fn a_closed_plan_that_is_being_undone_keeps_its_quarantine() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    let run = Executor::undo(&f.catalog, plan, crash_when(Checkpoint::Displaced)).unwrap();
    run.wait().unwrap_err();
    Executor::close(&f.catalog, plan).unwrap();
    let run = f.info(plan).run_id.unwrap();
    assert_eq!(unfinished_run(&f.catalog, "bak", &run).unwrap(), Some(plan));
}
