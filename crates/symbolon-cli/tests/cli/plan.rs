//! `symbolon plan` and `symbolon quarantine`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::common::{Env, settings};

const SOURCE: &[(&str, &str)] = &[
    ("changed.txt", "version two"),
    ("new/file.txt", "new"),
    ("photos/beach.jpg", "sand and sea"),
    ("same.txt", "same"),
];
const BACKUP: &[(&str, &str)] = &[
    ("changed.txt", "version 1"),
    ("extra.txt", "only here"),
    ("old/beach.jpg", "sand and sea"),
    ("same.txt", "same"),
];

/// Scanned locations `src` and `bak`, with a plan 1 from one to the other.
fn planned() -> Env {
    let env = scanned(SOURCE, BACKUP);
    env.ok(&["plan", "create", "src", "bak"]);
    env
}

fn scanned(source: &[(&str, &str)], backup: &[(&str, &str)]) -> Env {
    let env = Env::new();
    for (label, files, time) in [("src", source, 2_000), ("bak", backup, 1_000)] {
        let root = env.tree(label, files);
        for (path, _) in files {
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(time);
            let file = fs::File::options().write(true).open(root.join(path));
            file.unwrap().set_modified(time).unwrap();
        }
        env.ok(&["location", "add", label, root.to_str().unwrap()]);
        env.ok(&["scan", label]);
    }
    env
}

/// Contents by path, without Symbolon's own folder.
fn files(root: &Path) -> BTreeMap<String, String> {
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
    let mut found = BTreeMap::new();
    collect(root, "", &mut found);
    found
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn run_id(env: &Env) -> String {
    let runs = json(&env.ok(&["quarantine", "list", "bak", "--json"]));
    runs["runs"][0]["run_id"].as_str().unwrap().to_owned()
}

#[test]
fn a_plan_is_reviewed_applied_and_undone() {
    let env = planned();
    let bak = env.path("bak");
    let before = files(&bak);

    // Nothing is written without --apply, nor without an answer.
    let dry = env.run(&["plan", "apply", "1"]);
    assert_eq!(dry.code, 0, "{}", dry.stderr);
    assert!(dry.stderr.contains("--apply"), "{}", dry.stderr);
    assert!(!dry.stdout.contains("extra.txt"), "{}", dry.stdout);
    let refused = env.run(&["plan", "apply", "1", "--apply"]);
    assert_eq!(refused.code, 4);
    assert!(refused.stderr.contains("--yes"), "{}", refused.stderr);
    assert!(!bak.join(".symbolon").exists());
    assert_eq!(files(&bak), before);

    // --yes answers the questions, but does not apply what is not ticked.
    let applied = env.run(&["plan", "apply", "1", "--apply", "--yes", "--json"]);
    assert_eq!(applied.code, 0, "{}", applied.stderr);
    assert_eq!(json(&applied.stdout)["runs"][0]["done"], 3);
    let mut expected = files(&env.path("src"));
    expected.insert("extra.txt".into(), "only here".into());
    assert_eq!(files(&bak), expected);
    let diff = json(&env.run(&["diff", "src", "bak", "--json"]).stdout);
    // The file left unticked, and the folder that the move emptied.
    assert_eq!(diff["summary"]["only_in"]["entries"], 2, "{diff}");
    assert_eq!(diff["summary"]["different"]["entries"], 0);

    let again = env.run(&["plan", "apply", "1", "--apply", "--yes"]);
    assert_eq!(again.code, 0);
    assert!(again.stderr.contains("nothing is left"), "{}", again.stderr);

    assert_eq!(env.run(&["plan", "undo", "1"]).code, 4);
    env.ok(&["plan", "undo", "1", "--yes"]);
    assert_eq!(files(&bak), before);
    let plans = json(&env.ok(&["plan", "list", "--json"]));
    assert_eq!(plans["plans"][0]["status"], "undone");
}

#[test]
fn show_prints_every_format() {
    let env = planned();
    for (name, args, table) in [
        ("plan_show_table", &["plan", "show", "1"][..], true),
        ("plan_show_json", &["plan", "show", "1", "--json"], false),
        (
            "plan_show_csv",
            &["plan", "show", "1", "--format", "csv"],
            false,
        ),
        ("plan_list_table", &["plan", "list"], true),
    ] {
        let mut settings = settings(table);
        settings.add_filter(r#""free_bytes": (null|\d+)"#, r#""free_bytes": [FREE]"#);
        settings.add_filter(r"(; [\d.]+ \w+ free| \(free space unknown\))", "[FREE]");
        settings.bind(|| insta::assert_snapshot!(name, env.ok(args)));
    }
}

#[test]
fn show_and_tick_take_a_kind_and_a_folder() {
    let env = planned();
    let paths = |args: &[&str]| -> Vec<String> {
        let shown = json(&env.ok(&[&["plan", "show", "1", "--json"], args].concat()));
        let actions = shown["actions"].as_array().unwrap().iter();
        actions
            .map(|a| a["path"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        paths(&["--only", "copy,remove"]),
        ["new/file.txt", "extra.txt"]
    );
    assert_eq!(paths(&["--under", "photos"]), ["photos/beach.jpg"]);
    assert_eq!(paths(&["--under", "photos/", "--only", "copy"]), [""; 0]);

    // Everything only when asked for.
    assert_eq!(env.run(&["plan", "tick", "1"]).code, 2);
    let changed = |args: &[&str]| {
        json(&env.ok(&[args, &["--json"]].concat()))["ticked"][0]["changed"].clone()
    };
    assert_eq!(changed(&["plan", "untick", "1", "--under", "new"]), 1);
    assert_eq!(changed(&["plan", "tick", "1", "--only", "remove"]), 1);
    assert_eq!(changed(&["plan", "tick", "1", "--all"]), 1);
    assert_eq!(changed(&["plan", "untick", "1", "--all"]), 4);
    let nothing = env.run(&["plan", "apply", "1", "--apply", "--yes"]);
    assert_eq!(nothing.code, 0);
    assert!(nothing.stderr.contains("nothing is"), "{}", nothing.stderr);

    env.ok(&["plan", "discard", "1"]);
    assert_eq!(env.run(&["plan", "tick", "1", "--all"]).code, 3);
}

#[test]
fn no_plan_is_made_when_nothing_differs() {
    let env = scanned(&[("a", "a")], &[("a", "a")]);
    let run = env.run(&["plan", "create", "src", "bak"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.contains("nothing to do"), "{}", run.stderr);
    assert_eq!(
        json(&env.ok(&["plan", "list", "--json"]))["plans"],
        json("[]")
    );
}

#[test]
fn files_left_alone_are_listed_and_exit_with_1() {
    let env = planned();
    fs::write(env.path("bak/changed.txt"), "edited meanwhile").unwrap();
    let run = env.run(&["plan", "apply", "1", "--apply", "--yes"]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("bak:changed.txt"), "{}", run.stderr);
    assert_eq!(files(&env.path("bak"))["changed.txt"], "edited meanwhile");
}

#[test]
fn a_backup_that_is_not_there_is_refused() {
    let env = planned();
    fs::rename(env.path("bak"), env.path("away")).unwrap();
    let run = env.run(&["plan", "apply", "1", "--apply", "--yes"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert!(run.stderr.contains("bak"), "{}", run.stderr);
    assert!(!env.path("bak").exists());
}

#[test]
fn quarantined_files_are_listed_restored_and_deleted() {
    let env = planned();
    env.ok(&["plan", "tick", "1", "--only", "remove"]);
    env.ok(&["plan", "apply", "1", "--apply", "--yes"]);
    let run = run_id(&env);
    let listed = json(&env.ok(&["quarantine", "list", "bak", "--json"]));
    assert_eq!(listed["runs"][0]["files"], 2);

    // The new version is in the way of the old one.
    let restored = env.run(&["quarantine", "restore", "bak", &run]);
    assert_eq!(restored.code, 1);
    assert!(
        restored.stderr.contains("changed.txt"),
        "{}",
        restored.stderr
    );
    assert_eq!(files(&env.path("bak"))["extra.txt"], "only here");

    let refused = env.run(&["quarantine", "empty", "bak"]);
    assert_eq!(refused.code, 4);
    assert!(refused.stderr.contains("--yes"), "{}", refused.stderr);
    let emptied = json(&env.ok(&["quarantine", "empty", "bak", "--yes", "--json"]));
    assert_eq!(emptied["quarantine"][0]["files"], 1);
    assert_eq!(
        json(&env.ok(&["quarantine", "list", "bak", "--json"]))["runs"],
        json("[]")
    );
    assert_eq!(env.run(&["quarantine", "restore", "bak", &run]).code, 3);
}

/// The process really dies, at each step of a replacement, and the next one finishes the work.
#[cfg(debug_assertions)]
#[test]
fn a_killed_apply_is_continued() {
    for step in [
        "started",
        "tempverified",
        "displaced",
        "publishing",
        "published",
        "finishing",
    ] {
        let env = planned();
        let before = files(&env.path("bak"));
        let args = ["plan", "apply", "1", "--apply", "--yes"];
        let died = env
            .command(&args)
            .env("SYMBOLON_TEST_ABORT_AT", step)
            .output()
            .unwrap();
        assert!(!died.status.success(), "{step}");
        assert_eq!(
            json(&env.ok(&["plan", "list", "--json"]))["plans"][0]["status"],
            "applying",
            "{step}"
        );
        let run = env.run(&args);
        assert_eq!(run.code, 0, "{step}: {}", run.stderr);
        let mut expected = files(&env.path("src"));
        expected.insert("extra.txt".into(), "only here".into());
        assert_eq!(files(&env.path("bak")), expected, "{step}");
        env.ok(&["plan", "undo", "1", "--yes"]);
        assert_eq!(files(&env.path("bak")), before, "{step}");
    }
}

#[cfg(unix)]
#[test]
fn names_cannot_drive_the_terminal_and_permissions_are_an_option() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = scanned(&[("a\u{1b}[2K", "x")], &[("k", "k")]);
    let mode = fs::Permissions::from_mode(0o700);
    fs::set_permissions(env.path("src/a\u{1b}[2K"), mode).unwrap();
    env.ok(&["plan", "create", "src", "bak", "--permissions"]);
    let shown = env.ok(&["plan", "show", "1"]);
    assert!(
        shown.contains("a%1B[2K") && !shown.contains('\u{1b}'),
        "{shown}"
    );
    env.ok(&["plan", "apply", "1", "--apply", "--yes"]);
    let copy = fs::metadata(env.path("bak/a\u{1b}[2K")).unwrap();
    assert_eq!(copy.permissions().mode() & 0o777, 0o700);
}

/// `src` with a new file, and scanned empty-handed backups `b1` and `b2`; plan 1 covers both.
fn two_backups() -> Env {
    let env = Env::new();
    for (label, files) in [
        ("src", &[("a", "new"), ("k", "k")][..]),
        ("b1", &[("k", "k")]),
        ("b2", &[("k", "k")]),
    ] {
        let root = env.tree(label, files);
        env.ok(&["location", "add", label, root.to_str().unwrap()]);
    }
    env.ok(&["scan", "src", "b1", "b2"]);
    env.ok(&["plan", "create", "src", "b1", "b2"]);
    env
}

/// Plan 1 as it is after `b2` was full: `b1` is finished.
fn half_applied() -> Env {
    use symbolon_core::exec::{Checkpoint, ExecOptions, Executor, Fault};
    use symbolon_core::plan::PlanId;
    let env = two_backups();
    let options = ExecOptions::default()
        .confirmed("b1")
        .confirmed("b2")
        .checkpoint(|label, step| match (label, step) {
            ("b2", Checkpoint::TempWritten) => {
                Err(Fault::Error(std::io::ErrorKind::StorageFull.into()))
            }
            _ => Ok(()),
        });
    let run = Executor::start(&env.open_catalog(), PlanId::from_i64(1), options).unwrap();
    let summary = run.wait().unwrap();
    assert_eq!((summary.done, summary.stopped.len()), (1, 1));
    env
}

const APPLY: [&str; 5] = ["plan", "apply", "1", "--apply", "--yes"];

#[test]
fn continuing_needs_and_shows_only_what_is_left() {
    let env = half_applied();
    let dry = json(&env.ok(&["plan", "apply", "1", "--json"]));
    let left: Vec<_> = dry["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["backup"])
        .collect();
    assert_eq!(left, ["b2"]);
    assert_eq!(dry["totals"].as_array().unwrap().len(), 1, "{dry}");
    let space = dry["space"].as_array().unwrap();
    assert_eq!((space.len(), &space[0]["copy_bytes"]), (1, &Value::from(3)));

    fs::rename(env.path("b1"), env.path("unplugged")).unwrap();
    let run = env.run(&APPLY);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(files(&env.path("b2"))["a"], "new");
}

#[cfg(debug_assertions)]
#[test]
fn a_plan_that_only_lacks_its_mark_needs_no_locations() {
    let env = planned();
    let mut died = env.command(&APPLY);
    died.env("SYMBOLON_TEST_ABORT_AT", "finishing")
        .output()
        .unwrap();
    fs::rename(env.path("src"), env.path("unplugged")).unwrap();
    let run = env.run(&APPLY);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.contains("nothing is left"), "{}", run.stderr);
    let plans = json(&env.ok(&["plan", "list", "--json"]));
    assert_eq!(plans["plans"][0]["status"], "applied");
}

#[test]
fn a_backup_removed_from_the_catalog_is_left_out() {
    let env = two_backups();
    env.ok(&["location", "remove", "b1", "--yes"]);
    // Another location by the same name has nothing to do with the plan.
    let other = env.tree("other", &[("k", "k")]);
    env.ok(&["location", "add", "b1", other.to_str().unwrap()]);
    let run = env.run(&APPLY);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.contains("b1 was removed"), "{}", run.stderr);
    assert_eq!(files(&env.path("b2"))["a"], "new");
    assert_eq!(files(&other).len(), 1);
    assert_eq!(files(&env.path("b1")).len(), 1);
}

#[test]
fn two_folders_of_one_location_can_be_backups() {
    let env = scanned(&[("a", "new")], &[("A/k", "k"), ("B/k", "k")]);
    env.ok(&["plan", "create", "src", "bak:A", "bak:B"]);
    env.ok(&["plan", "tick", "1", "--all"]);
    let shown = json(&env.ok(&["plan", "show", "1", "--json"]));
    assert_eq!(shown["totals"][0]["backup"], "bak:A");
    assert_eq!(shown["actions"][0]["backup"], "bak:A");
    let before = files(&env.path("bak"));
    let run = env.run(&APPLY);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let after = files(&env.path("bak"));
    assert_eq!(
        after.into_iter().collect::<Vec<_>>(),
        [
            ("A/a".to_owned(), "new".to_owned()),
            ("B/a".to_owned(), "new".to_owned()),
        ]
    );
    env.ok(&["plan", "undo", "1", "--yes"]);
    assert_eq!(files(&env.path("bak")), before);
}

#[test]
fn under_needs_a_folder_and_covers_what_moves_out_of_it() {
    let env = planned();
    for empty in ["", "/"] {
        let run = env.run(&["plan", "tick", "1", "--under", empty]);
        assert_eq!(run.code, 2, "{}", run.stdout);
        assert!(run.stderr.contains("--all"), "{}", run.stderr);
    }
    let untick = ["plan", "untick", "1", "--under", "old", "--json"];
    assert_eq!(json(&env.ok(&untick))["ticked"][0]["changed"], 1);
    env.ok(&APPLY);
    assert_eq!(files(&env.path("bak"))["old/beach.jpg"], "sand and sea");
}

#[test]
fn emptying_a_quarantine_spares_unfinished_plans() {
    let env = planned();
    env.ok(&APPLY);
    let finished = run_id(&env);
    // A second plan that stopped with a file in quarantine.
    fs::write(env.path("src/changed.txt"), "version three").unwrap();
    env.ok(&["scan", "src"]);
    env.ok(&["plan", "create", "src", "bak"]);
    let died = env
        .command(&["plan", "apply", "2", "--apply", "--yes"])
        .env("SYMBOLON_TEST_ABORT_AT", "displaced")
        .output()
        .unwrap();
    assert!(!died.status.success());

    let runs = || {
        let runs = json(&env.ok(&["quarantine", "list", "bak", "--json"]));
        let runs = runs["runs"].as_array().unwrap().iter();
        runs.map(|run| run["run_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let both = runs();
    let unfinished = both.iter().find(|run| **run != finished).unwrap().clone();
    // Named runs: all or nothing.
    let named = env.run(&[
        "quarantine",
        "empty",
        "bak",
        &finished,
        &unfinished,
        "--yes",
    ]);
    assert_eq!(named.code, 4, "{}", named.stderr);
    assert_eq!(runs(), both);
    // Otherwise what can be deleted is, and the rest is reported.
    let all = env.run(&["quarantine", "empty", "bak", "--yes", "--json"]);
    assert_eq!(all.code, 1, "{}", all.stderr);
    assert!(
        all.stderr.contains("plan 2 is not finished"),
        "{}",
        all.stderr
    );
    assert_eq!(json(&all.stdout)["quarantine"][0]["files"], 1);
    assert_eq!(runs(), [unfinished]);
}

#[test]
fn a_plan_that_cannot_be_applied_says_so_at_once() {
    let env = planned();
    env.ok(&APPLY);
    // Repeating it is harmless, and still prints a document.
    let again = env.run(&["plan", "apply", "1", "--apply", "--json"]);
    assert_eq!(
        (again.code, json(&again.stdout)["runs"][0]["done"].clone()),
        (0, 0.into())
    );
    env.ok(&["plan", "undo", "1", "--yes"]);
    let undone = env.run(&["plan", "apply", "1", "--apply"]);
    assert_eq!(undone.code, 3);
    assert!(undone.stderr.contains("is undone"), "{}", undone.stderr);
}

#[cfg(unix)]
#[test]
fn problems_are_not_passed_over_in_silence() {
    let env = Env::new();
    let src = env.tree("src", &[("a", "a")]);
    std::os::unix::fs::symlink("a", src.join("link")).unwrap();
    let bak = env.tree("bak", &[("a", "a")]);
    env.ok(&["location", "add", "src", src.to_str().unwrap()]);
    env.ok(&["location", "add", "bak", bak.to_str().unwrap()]);
    env.ok(&["scan", "src", "bak"]);
    env.ok(&["plan", "create", "src", "bak"]);
    let run = env.run(&APPLY);
    assert_eq!(run.code, 0);
    assert!(run.stderr.contains("1 problem"), "{}", run.stderr);
}

#[test]
fn plan_create_leaves_out_ignored_files() {
    let env = scanned(SOURCE, BACKUP);
    env.ok(&[
        "plan", "create", "src", "bak", "--ignore", "new/", "--ignore", "extra.*",
    ]);
    let plan = env.ok(&["plan", "show", "1"]);
    assert!(plan.contains("changed.txt"), "{plan}");
    assert!(!plan.contains("file.txt"), "{plan}");
    assert!(!plan.contains("extra.txt"), "{plan}");
}
