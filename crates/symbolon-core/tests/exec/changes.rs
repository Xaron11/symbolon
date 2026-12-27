use std::fs;
use std::io;
use std::path::PathBuf;

use symbolon_core::exec::{Checkpoint, Executor, Fault};
use symbolon_core::hash::{HashAlgo, hash_bytes};
use symbolon_core::plan::{ActionKind, ActionStatus, PlanId, PlanStatus};

use super::{Fixture, confirmed, tree};

impl Fixture {
    fn kinds(&self, plan: PlanId) -> Vec<ActionKind> {
        self.actions(plan).iter().map(|a| a.kind).collect()
    }

    /// The quarantine folder of `plan` in `bak`.
    pub(super) fn quarantine(&self, plan: PlanId) -> PathBuf {
        let run = self.info(plan).run_id.unwrap();
        self.root("bak").join(".symbolon/quarantine").join(run)
    }

    fn manifest(&self, plan: PlanId) -> Vec<serde_json::Value> {
        fs::read_to_string(self.quarantine(plan).join("manifest.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn the_old_version_is_kept_in_quarantine() {
    let f = Fixture::pair(&[("d/a", "new version")], &[("d/a", "old")]);
    let plan = f.plan();
    assert_eq!(f.kinds(plan), [ActionKind::Replace]);
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.bytes), (1, 11));
    assert_eq!(f.files("bak"), f.files("src"));
    let kept = f.quarantine(plan).join("files/d/a");
    assert_eq!(fs::read(kept).unwrap(), b"old");
    let line = f.manifest(plan).remove(0);
    assert_eq!(line["path"], "d/a");
    assert_eq!(line["reason"], "replaced");
    assert_eq!(line["size"], 3);
    assert_eq!(line["mtime_ns"], 1_000_000_000_000_i64);
    let digest = hash_bytes(HashAlgo::Blake3, b"old").to_hex();
    assert_eq!(line["digest"], format!("blake3:{digest}"));
}

#[test]
fn a_backup_file_edited_after_the_plan_is_skipped() {
    let f = Fixture::pair(
        &[("changed", "new version"), ("here", "moved")],
        &[("changed", "old"), ("there", "moved"), ("extra", "x")],
    );
    let plan = f.plan();
    let edited = [("changed", "mine"), ("there", "mine"), ("extra", "mine")];
    for (path, contents) in edited {
        f.write("bak", path, contents, 2_000);
    }
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.skipped, summary.failed), (0, 3, 0));
    assert_eq!(f.files("bak"), tree(&edited));
}

#[test]
fn a_move_keeps_the_content_and_changes_the_path() {
    let f = Fixture::pair(&[("new/x", "content")], &[("old/x", "content")]);
    let plan = f.plan();
    assert_eq!(f.kinds(plan), [ActionKind::Move]);
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.done, summary.bytes), (1, 0));
    assert_eq!(f.files("bak"), f.files("src"));
    assert!(!f.root("bak").join(".symbolon/quarantine").exists());
}

#[test]
fn removed_files_can_be_found_in_the_manifest() {
    let f = Fixture::pair(&[("keep", "k")], &[("keep", "k"), ("d/gone", "g")]);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let name = std::ffi::OsStr::from_bytes(b"\xff");
        fs::write(f.root("bak").join(name), "raw").unwrap();
        f.scan("bak");
    }
    let plan = f.plan();
    let summary = f.apply(plan).unwrap();
    assert_eq!((summary.skipped, summary.failed), (0, 0));
    assert_eq!(f.files("bak"), tree(&[("keep", "k")]));
    let files = f.quarantine(plan).join("files");
    assert_eq!(fs::read(files.join("d/gone")).unwrap(), b"g");
    let manifest = f.manifest(plan);
    assert!(manifest.iter().all(|line| line["reason"] == "removed"));
    let paths: Vec<_> = manifest.iter().map(|line| &line["path"]).collect();
    assert!(paths.iter().any(|path| *path == "d/gone"));
    #[cfg(target_os = "linux")]
    assert!(paths.iter().any(|path| *path == "%FF"), "{paths:?}");
}

#[test]
fn after_applying_everything_a_new_plan_is_empty() {
    let f = Fixture::pair(
        &[
            ("changed", "new version"),
            ("new/here", "moved"),
            ("d/added", "added"),
            ("same", "same"),
        ],
        &[
            ("changed", "old"),
            ("old/there", "moved"),
            ("extra/x", "extra"),
            ("same", "same"),
        ],
    );
    fs::create_dir_all(f.root("src").join("empty/dir")).unwrap();
    f.scan("src");
    let plan = f.plan();
    for kind in ActionKind::ALL {
        let expected = *kind != ActionKind::Problem;
        assert_eq!(f.kinds(plan).contains(kind), expected, "{kind}");
    }
    let actions = f.actions(plan).len() as u64;
    let summary = f.apply(plan).unwrap();
    assert_eq!(summary.done, actions);
    assert_eq!(f.info(plan).status, PlanStatus::Applied);
    assert_eq!(f.files("bak"), f.files("src"));
    assert!(f.root("bak").join("empty/dir").is_dir());
    assert_eq!(f.kinds(f.plan()), []);
    f.scan("bak");
    assert_eq!(f.kinds(f.plan()), []);
}

#[test]
fn a_failed_replacement_puts_the_old_version_back() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    let options = confirmed().checkpoint(|_, step| match step {
        Checkpoint::Displaced => Err(Fault::Error(io::Error::other("bad sector"))),
        _ => Ok(()),
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().failed, 1);
    assert_eq!(f.files("bak"), tree(&[("a", "old")]));
}

#[test]
fn a_file_that_appears_during_a_replacement_is_kept() {
    let f = Fixture::pair(&[("a", "new version")], &[("a", "old")]);
    let plan = f.plan();
    let late = f.root("bak").join("a");
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Displaced {
            fs::write(&late, "mine").map_err(Fault::Error)?;
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    assert_eq!(run.wait().unwrap().done, 0);
    assert_eq!(f.files("bak"), tree(&[("a", "mine")]));
    let kept = f.quarantine(plan).join("files/a");
    assert_eq!(fs::read(kept).unwrap(), b"old");
    let action = f.actions(plan).remove(0);
    assert_eq!(action.status, ActionStatus::Skipped);
    assert!(action.detail.unwrap().contains("quarantine"));
}

#[cfg(unix)]
#[test]
fn an_action_that_cannot_be_taken_back_is_left_for_recovery() {
    use std::os::unix::fs::PermissionsExt as _;
    let f = Fixture::pair(
        &[("d/a", "new version"), ("e", "new version")],
        &[("d/a", "old"), ("e", "old")],
    );
    let plan = f.plan();
    let folder = f.root("bak").join("d");
    let read_only = folder.clone();
    let options = confirmed().checkpoint(move |_, step| {
        if step == Checkpoint::Displaced {
            fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555))
                .map_err(Fault::Error)?;
            return Err(Fault::Error(io::Error::other("bad sector")));
        }
        Ok(())
    });
    let run = Executor::start(&f.catalog, plan, options).unwrap();
    let summary = run.wait().unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((summary.done, summary.failed), (0, 0));
    assert_eq!(summary.stopped.len(), 1);
    assert_eq!(f.statuses(plan), ["d/a: displacing", "e: planned"]);
}
