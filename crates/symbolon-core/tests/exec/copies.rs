use std::fs;
use std::io;
use std::time::{Duration, UNIX_EPOCH};

use crossbeam_channel::bounded;
use symbolon_core::catalog::{HashPolicy, NewLocation, Whereabouts};
use symbolon_core::exec::{Checkpoint, ExecError, ExecEvent, Executor, Fault};
use symbolon_core::plan::{ActionFilter, ActionStatus, PlanStatus, Selection};
use symbolon_core::scan::{ScanError, ScanOptions, Scanner};

use super::{Fixture, confirmed, tree};

#[test]
fn copies_are_verified_and_recorded() {
    let f = Fixture::pair(&[("a", "alpha"), ("d/e/b", "beta"), ("empty", "")], &[]);
    let plan = f.plan();
    let handle = Executor::start(&f.catalog, plan, confirmed()).unwrap();
    let events: Vec<ExecEvent> = handle.events().iter().collect();
    let summary = handle.wait().unwrap();

    assert_eq!((summary.done, summary.skipped, summary.failed), (3, 0, 0));
    assert_eq!(summary.bytes, 9);
    assert!(!summary.cancelled);
    assert_eq!(
        events.first(),
        Some(&ExecEvent::Started {
            actions: 3,
            bytes: 9
        })
    );
    assert_eq!(events.last(), Some(&ExecEvent::Finished(summary)));
    let done = |event: &&ExecEvent| matches!(event, ExecEvent::Action { status, .. } if *status == ActionStatus::Done);
    assert_eq!(events.iter().filter(done).count(), 3);

    assert_eq!(f.files("bak"), f.files("src"));
    let modified = fs::metadata(f.root("bak").join("d/e/b"))
        .unwrap()
        .modified();
    assert_eq!(modified.unwrap(), UNIX_EPOCH + Duration::from_secs(1_000));
    let info = f.info(plan);
    assert_eq!(info.status, PlanStatus::Applied);
    assert!(info.finished_at.is_some() && info.run_id.is_some());
    for action in f.actions(plan) {
        let state = action.target.state.unwrap();
        assert_eq!(state.digest, action.source.unwrap().state.unwrap().digest);
        assert!(state.digest.is_some());
    }

    // The catalog knows the new files and folders without another scan, and a scan agrees.
    let equal = |f: &Fixture| f.compare(&["src", "bak"]).summary().unwrap();
    let before = equal(&f);
    assert!(f.nothing_differs());
    let scan = Scanner::start(&f.catalog, "bak", ScanOptions::default()).unwrap();
    assert_eq!(scan.wait().unwrap().counts.reused_hashes, 3);
    assert_eq!(equal(&f), before);
}

/// The copy was compared with the source, so nothing has to be read again to call them equal.
#[test]
fn a_copied_source_keeps_its_hash() {
    let f = Fixture::pair(&[("a", "alpha"), ("b", "beta")], &[]);
    let lazy = NewLocation::local("lazy", f.root("src")).hash_policy(HashPolicy::Lazy);
    f.catalog.add_location(lazy).unwrap();
    f.scan("lazy");
    let plan = f.plan_to(&["lazy", "bak"]);
    // The catalog heard about a newer `b` before `b` was copied: the hash is not that file's.
    let conn = rusqlite::Connection::open(f.root("catalog.db")).unwrap();
    let newer = "UPDATE entries SET mtime_ns = mtime_ns + 1 WHERE path_key = 'b' AND location_id =
                 (SELECT id FROM locations WHERE label = 'lazy')";
    assert_eq!(conn.execute(newer, []).unwrap(), 1);
    assert_eq!(f.apply(plan).unwrap().done, 2);

    let hashed = |path: &str| -> bool {
        conn.query_row(
            "SELECT hash_full IS NOT NULL FROM entries JOIN locations l ON l.id = location_id
             WHERE l.label = 'lazy' AND path_key = ?1",
            [path],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert!(hashed("a"));
    assert!(!hashed("b"));
}

#[test]
fn a_source_changed_since_the_plan_is_skipped() {
    let f = Fixture::pair(&[("a", "one"), ("b", "one"), ("c", "x"), ("d", "x")], &[]);
    let plan = f.plan();
    f.write("src", "a", "longer", 1_000);
    f.write("src", "b", "one", 2_000);
    // Only the content tells.
    f.write("src", "c", "y", 1_000);
    fs::remove_file(f.root("src").join("d")).unwrap();
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.skipped, summary.failed), (0, 4, 0));
    assert_eq!(f.files("bak"), tree(&[]));
    for action in f.actions(plan) {
        assert_eq!(action.status, ActionStatus::Skipped);
        assert!(action.detail.unwrap().contains("source"));
        assert_eq!(action.target.state, None);
    }
    assert_eq!(f.info(plan).status, PlanStatus::Applied);
}

#[test]
fn an_existing_destination_is_never_replaced() {
    let f = Fixture::pair(&[("a", "new"), ("b", "new"), ("c/x", "new")], &[]);
    let plan = f.plan();
    f.write("bak", "a", "mine", 1_000);
    f.write("bak", "c", "a file where a folder should be", 1_000);
    // `b` appears after the check, while the copy is being written.
    let late = f.root("bak").join("b");
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Publishing {
            fs::write(&late, "mine too").map_err(Fault::Error)?;
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.skipped + summary.failed), (0, 3));
    assert_eq!(
        f.files("bak"),
        tree(&[
            ("a", "mine"),
            ("b", "mine too"),
            ("c", "a file where a folder should be"),
        ])
    );
}

#[test]
fn names_differing_only_in_case_do_not_merge() {
    let f = Fixture::pair(&[("A", "upper"), ("a", "lower")], &[]);
    // Not every computer's temporary folder can hold both.
    if f.files("src").len() < 2 {
        return;
    }
    let plan = f.plan();
    // What a filesystem that ignores case shows once the first of them is there.
    f.write("bak", "a", "upper", 1_000);
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.skipped), (1, 1));
    assert_eq!(f.files("bak"), tree(&[("A", "upper"), ("a", "upper")]));
}

#[test]
fn a_full_disk_stops_only_that_backup() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    f.location("bak2", &[]);
    let plan = f.plan_to(&["src", "bak", "bak2"]);
    let options = confirmed().checkpoint(|label, step| {
        if label == "bak" && step == Checkpoint::TempWritten {
            return Err(Fault::Error(io::ErrorKind::StorageFull.into()));
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.failed), (2, 0));
    let stopped: Vec<_> = summary.stopped.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(stopped, ["bak"]);
    assert_eq!(f.files("bak"), tree(&[]));
    assert_eq!(f.files("bak2"), f.files("src"));
    assert_eq!(f.info(plan).status, PlanStatus::Applying);

    // With space again, the rest is copied.
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.stopped.len()), (2, 0));
    assert_eq!(f.files("bak"), f.files("src"));
    assert_eq!(f.info(plan).status, PlanStatus::Applied);
}

#[test]
fn an_error_with_one_file_does_not_stop_the_others() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    let plan = f.plan();
    let failed = std::sync::atomic::AtomicBool::new(false);
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::TempVerified
            && !failed.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Fault::Error(io::Error::other("bad sector")));
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.failed), (1, 1));
    assert_eq!(f.files("bak"), tree(&[("b", "2")]));
    let detail = f.actions(plan).remove(0).detail.unwrap();
    assert!(detail.contains("bad sector"), "{detail}");
}

#[test]
fn a_damaged_copy_is_not_kept() {
    let f = Fixture::pair(&[("a", "good")], &[]);
    let plan = f.plan();
    let root = f.root("bak");
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::TempWritten {
            for entry in fs::read_dir(&root).map_err(Fault::Error)? {
                let path = entry.map_err(Fault::Error)?.path();
                if path.is_file() {
                    fs::write(path, "evil").map_err(Fault::Error)?;
                }
            }
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().failed, 1);
    assert_eq!(f.files("bak"), tree(&[]));
    let detail = f.actions(plan).remove(0).detail.unwrap();
    assert!(detail.contains("read back"), "{detail}");
}

#[test]
fn a_backup_that_disappears_is_stopped() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    let plan = f.plan();
    let (root, away) = (f.root("bak"), f.root("away"));
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Started {
            fs::rename(&root, &away).map_err(Fault::Error)?;
            fs::create_dir(&root).map_err(Fault::Error)?;
            return Err(Fault::Error(io::Error::other("unplugged")));
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.stopped.len()), (0, 1));
    assert_eq!(
        f.files("bak"),
        tree(&[]),
        "nothing goes to the empty folder"
    );
    assert!(matches!(
        f.apply(plan),
        Err(ExecError::NotHere { label, whereabouts: Whereabouts::WrongMarker { .. } })
            if label == "bak"
    ));
}

#[test]
fn an_unconfirmed_share_is_refused() {
    let f = Fixture::pair(&[("a", "1")], &[]);
    let plan = f.plan();
    let refused = Executor::start(&f.catalog, plan, super::ExecOptions::default());
    assert!(matches!(refused, Err(ExecError::NeedsConfirmation { label, .. }) if label == "bak"));
    assert_eq!(fs::read_dir(f.root("bak")).unwrap().count(), 0);
    assert_eq!(f.info(plan).status, PlanStatus::Draft);

    f.apply(plan).unwrap();
    // The ID identifies it from now on.
    f.write("src", "b", "2", 1_000);
    f.scan("src");
    let run = Executor::start(&f.catalog, f.plan(), super::ExecOptions::default());
    assert_eq!(run.unwrap().wait().unwrap().done, 1);
    assert!(!f.root("src").join(".symbolon").exists());
}

#[test]
fn two_applies_cannot_overlap() {
    let f = Fixture::pair(&[("a", "1")], &[]);
    let (first, second) = (f.plan(), f.plan());
    let (reached, wait_reached) = bounded(1);
    let (release, wait_release) = bounded::<()>(0);
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Started {
            reached.send(()).ok();
            wait_release.recv().ok();
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, first, options).unwrap();
    wait_reached.recv().unwrap();
    for plan in [first, second] {
        let refused = Executor::start(&f.catalog, plan, confirmed());
        assert!(matches!(refused, Err(ExecError::Busy { label }) if label == "bak"));
    }
    let scan = Scanner::start(&f.catalog, "bak", ScanOptions::default());
    assert!(matches!(scan, Err(ScanError::AlreadyScanning { .. })));
    drop(release);
    assert_eq!(run.wait().unwrap().done, 1);
}

#[test]
fn applying_twice_has_nothing_to_do() {
    let f = Fixture::pair(&[("a", "1")], &[]);
    let plan = f.plan();
    f.apply(plan).unwrap();
    assert!(matches!(f.apply(plan), Err(ExecError::NothingToDo)));
    f.write("src", "b", "2", 1_000);
    f.scan("src");
    let draft = f.plan();
    f.plans()
        .tick(draft, &Selection::Matching(ActionFilter::default()), false)
        .unwrap();
    assert!(matches!(f.apply(draft), Err(ExecError::NothingToDo)));
    f.plans().discard(draft).unwrap();
    assert!(matches!(f.apply(draft), Err(ExecError::NotDraft(id)) if id == draft));
}

#[test]
fn cancelling_leaves_no_partial_file() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    let plan = f.plan();
    let (reached, wait_reached) = bounded(1);
    let (release, wait_release) = bounded::<()>(0);
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::TempWritten {
            reached.send(()).ok();
            wait_release.recv().ok();
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    wait_reached.recv().unwrap();
    run.cancel();
    drop(release);
    let summary = run.wait().unwrap();
    assert!(summary.cancelled);
    assert_eq!(summary.done, 0);
    assert_eq!(f.files("bak"), tree(&[]));
    assert_eq!(f.statuses(plan), ["a: planned", "b: planned"]);

    assert_eq!(f.apply(plan).unwrap().done, 2);
    assert_eq!(f.files("bak"), f.files("src"));
}

#[test]
fn unticked_actions_are_not_applied() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    let plan = f.plan();
    let untick = Selection::Actions(vec![f.actions(plan).remove(0).id]);
    f.plans().tick(plan, &untick, false).unwrap();
    assert_eq!(f.apply(plan).unwrap().done, 1);
    assert_eq!(f.files("bak"), tree(&[("b", "2")]));
    assert_eq!(f.statuses(plan), ["a: planned", "b: done"]);
    assert_eq!(f.info(plan).status, PlanStatus::Applied);
}

#[cfg(unix)]
#[test]
fn permissions_are_copied_only_when_asked() {
    use std::os::unix::fs::PermissionsExt as _;
    use symbolon_core::plan::{PlanOptions, Role};
    let mode = |path: std::path::PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    // Executable, private, and with special bits, which are never copied.
    let cases = [
        ("run", 0o755, 0o755),
        ("key", 0o600, 0o600),
        ("ro", 0o444, 0o444),
        ("suid", 0o4711, 0o711),
    ];
    for permissions in [false, true] {
        let files = cases.map(|(name, ..)| (name, name));
        let f = Fixture::pair(&files, &[("run", "old one")]);
        for (name, before, _) in cases {
            fs::set_permissions(f.root("src").join(name), fs::Permissions::from_mode(before))
                .unwrap();
        }
        let options = PlanOptions {
            permissions,
            ..PlanOptions::default()
        };
        let roles = [Role::Source, Role::Backup];
        let plan = f
            .plans()
            .create(&f.compare(&["src", "bak"]), &roles, options)
            .unwrap();
        assert_eq!(f.info(plan).permissions, permissions);
        let usual = mode(f.root("bak").join("run"));
        let summary = f.apply(plan).unwrap();
        assert_eq!((summary.done, summary.without_permissions), (4, 0));
        for (name, _, after) in cases {
            let expected = if permissions { after } else { usual };
            assert_eq!(mode(f.root("bak").join(name)), expected, "{name}");
        }
    }
}

#[test]
fn a_plan_changed_after_it_was_shown_is_not_applied() {
    let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[]);
    let plan = f.plan();
    let ids: Vec<_> = f.actions(plan).iter().map(|a| a.id).collect();
    f.plans()
        .tick(plan, &Selection::Actions(vec![ids[1]]), false)
        .unwrap();
    let shown = Executor::remaining(&f.catalog, plan).unwrap();
    assert_eq!(shown.totals.len(), 1);
    // Another file of the same kind and size, so the totals are the same.
    f.plans()
        .tick(plan, &Selection::Actions(vec![ids[1]]), true)
        .unwrap();
    f.plans()
        .tick(plan, &Selection::Actions(vec![ids[0]]), false)
        .unwrap();
    let refused = Executor::start(&f.catalog, plan, confirmed().agreed(&shown));
    assert!(matches!(refused, Err(ExecError::PlanChanged(id)) if id == plan));
    assert_eq!(f.info(plan).status, PlanStatus::Draft);
    assert_eq!(f.files("bak"), tree(&[]));

    let shown = Executor::remaining(&f.catalog, plan).unwrap();
    let run = Executor::start(&f.catalog, plan, confirmed().agreed(&shown)).unwrap();
    assert_eq!(run.wait().unwrap().done, 1);
    assert_eq!(f.files("bak"), tree(&[("b", "2")]));
}

#[cfg(unix)]
#[test]
fn a_private_file_is_private_while_it_is_copied() {
    use std::os::unix::fs::PermissionsExt as _;
    use symbolon_core::plan::{PlanOptions, Role};
    let f = Fixture::pair(&[("key", "secret")], &[]);
    let options = PlanOptions {
        permissions: true,
        ..PlanOptions::default()
    };
    let roles = [Role::Source, Role::Backup];
    let plan = f
        .plans()
        .create(&f.compare(&["src", "bak"]), &roles, options)
        .unwrap();
    let root = f.root("bak");
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::TempWritten {
            for entry in fs::read_dir(&root).unwrap() {
                let meta = entry.unwrap().metadata().unwrap();
                assert!(meta.is_dir() || meta.permissions().mode() & 0o777 == 0o600);
            }
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().done, 1);
}
