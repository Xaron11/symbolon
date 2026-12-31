//! `symbolon job`.

use std::sync::{Mutex, mpsc};

use serde_json::{Value, json};
use symbolon_core::exec::{Checkpoint, ExecOptions, Executor, Fault};
use symbolon_core::plan::PlanId;

use crate::common::{Env, settings};

/// Locations `disk1`, `disk2` and `disk3`, not scanned.
fn disks() -> Env {
    let env = Env::new();
    for label in ["disk1", "disk2", "disk3"] {
        let root = env.tree(label, &[]);
        env.ok(&["location", "add", label, root.to_str().unwrap()]);
    }
    env
}

/// The saved comparisons that a command prints, without the changes that `Env::run` makes to
/// backslashes.
fn jobs(env: &Env, args: &[&str]) -> Vec<Value> {
    let args = [&["job"], args, &["--json"]].concat();
    let output = env.command(&args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    value["jobs"].as_array().unwrap().clone()
}

fn add_images(env: &Env) -> Value {
    let args = [
        "add",
        "images",
        "--source",
        "disk1",
        "--backup",
        "disk2:copy",
        "--backup",
        "disk3",
        "--extra",
        "omit",
        "--fast",
        "2s",
        "--permissions",
        "--ignore",
        "*.tmp",
        "--ignore",
        "cache/",
    ];
    jobs(env, &args).remove(0)
}

#[test]
fn a_saved_comparison_is_added_listed_shown_edited_and_removed() {
    let env = disks();
    let added = add_images(&env);
    let expected = json!({
        "name": "images",
        "kind": "backup",
        "source": "disk1",
        "backups": "disk2:copy, disk3",
        "compared": "",
        "removed": "",
        "new_files": "ticked",
        "changed": "ticked",
        "extra": "omit",
        "permissions": true,
        "case_insensitive": false,
        "nfc": false,
        "fast_ms": 2000,
        "ignore": "*.tmp\ncache/",
        "waiting_plan": null,
        "last_run": null,
        "outcome": null,
        "detail": null,
    });
    assert_eq!(added, expected);
    env.ok(&[
        "job",
        "add",
        "albums",
        "--compare",
        "disk1",
        "--compare",
        "disk2",
    ]);
    let listed = jobs(&env, &["list"]);
    assert_eq!(listed[0]["name"], "albums");
    assert_eq!(listed[0]["kind"], "compare");
    assert_eq!(listed[0]["compared"], "disk1, disk2");
    assert_eq!(listed[1], expected);
    assert_eq!(jobs(&env, &["show", "images"]), [expected]);
    settings(true).bind(|| {
        insta::assert_snapshot!("job_list_table", env.ok(&["job", "list"]));
        insta::assert_snapshot!("job_show_table", env.ok(&["job", "show", "images"]));
        insta::assert_snapshot!("job_show_compare_table", env.ok(&["job", "show", "albums"]));
    });

    assert_eq!(
        env.ok(&["job", "remove", "images", "--format", "csv"]),
        "name\nimages\n"
    );
    assert_eq!(jobs(&env, &["list"]).len(), 1);
}

#[test]
fn edit_changes_only_what_is_given() {
    let env = disks();
    let mut expected = add_images(&env);
    let args = [
        "edit",
        "images",
        "--name",
        "photos",
        "--new",
        "unticked",
        "--permissions=false",
    ];
    expected["name"] = json!("photos");
    expected["new_files"] = json!("unticked");
    expected["permissions"] = json!(false);
    assert_eq!(jobs(&env, &args), [expected.clone()]);

    // Any side replaces all of them, and a pattern the whole list.
    let sides = [
        "--source",
        "disk3",
        "--compare",
        "disk2",
        "--backup",
        "disk1",
    ];
    let args = [
        &["edit", "photos", "--ignore", "x", "--fast", "off", "--nfc"],
        &sides[..],
    ];
    expected["source"] = json!("disk3");
    expected["backups"] = json!("disk1");
    expected["compared"] = json!("disk2");
    expected["ignore"] = json!("x");
    expected["fast_ms"] = json!(null);
    expected["nfc"] = json!(true);
    assert_eq!(jobs(&env, &args.concat()), [expected.clone()]);

    expected["ignore"] = json!("");
    assert_eq!(jobs(&env, &["edit", "photos", "--no-ignore"]), [expected]);
    assert_eq!(env.run(&["job", "edit", "photos"]).code, 2);
}

#[test]
fn a_removed_location_has_to_be_replaced() {
    let env = disks();
    add_images(&env);
    env.ok(&["location", "remove", "disk3", "--yes"]);
    let root = env.tree("other", &[]);
    env.ok(&["location", "add", "disk3", root.to_str().unwrap()]);
    let shown = env.ok(&["job", "show", "images"]);
    assert!(shown.contains("disk3 (removed)"), "{shown}");
    let record = jobs(&env, &["show", "images"]).remove(0);
    assert_eq!(record["backups"], "disk2:copy, disk3");
    assert_eq!(record["removed"], "disk3");

    let run = env.run(&["job", "edit", "images", "--nfc"]);
    assert_eq!(run.code, 3);
    assert!(run.stderr.contains("disk3"), "{}", run.stderr);
    env.ok(&[
        "job", "edit", "images", "--source", "disk1", "--backup", "disk3",
    ]);
    assert_eq!(jobs(&env, &["show", "images"])[0]["backups"], "disk3");
}

#[test]
fn what_cannot_be_saved_is_explained() {
    let env = disks();
    let two = [
        "--source", "disk1", "--source", "disk2", "--backup", "disk3",
    ];
    let run = env.run(&[&["job", "add", "images"], &two[..]].concat());
    assert_eq!(run.code, 3);
    assert!(run.stderr.contains("not supported yet"), "{}", run.stderr);
    // Comparing makes no plans, so what plans list means nothing.
    let compare = [
        "job",
        "add",
        "cmp",
        "--compare",
        "disk1",
        "--compare",
        "disk2",
    ];
    for option in [
        "--new=omit",
        "--changed=omit",
        "--extra=omit",
        "--permissions",
    ] {
        let run = env.run(&[&compare[..], &[option]].concat());
        assert_eq!(run.code, 3, "{option}");
        assert!(run.stderr.contains("--backup"), "{}", run.stderr);
    }
    add_images(&env);
    let run = env.run(&["job", "edit", "images", "--backup", "disk3"]);
    assert_eq!(run.code, 3);
    assert!(run.stderr.contains("replace all"), "{}", run.stderr);
    env.ok(&["job", "remove", "images"]);
    for command in ["show", "remove"] {
        let run = env.run(&["job", command, "nope"]);
        assert_eq!(run.code, 3);
        assert!(run.stderr.contains("nope"), "{}", run.stderr);
    }
    let empty = env.run(&["job", "list"]);
    assert_eq!((empty.code, empty.stdout.as_str()), (0, ""));
    assert!(
        empty.stderr.contains("symbolon job add"),
        "{}",
        empty.stderr
    );
}

/// `images` from `disk1`, which has two photos, to `disk2` and `disk3`.
fn images() -> Env {
    let env = disks();
    env.tree("disk1", &[("a.jpg", "photo a"), ("b.jpg", "photo b!")]);
    env.tree("disk2", &[("old.jpg", "an old photo")]);
    env.tree("disk3", &[("old.jpg", "an old photo")]);
    let sides = [
        "--source", "disk1", "--backup", "disk2", "--backup", "disk3",
    ];
    env.ok(&[&["job", "add", "images"], &sides[..]].concat());
    env
}

/// What `job run images` reports, and its exit code.
fn run_images(env: &Env) -> (Value, i32) {
    let run = env.run(&["job", "run", "images", "--json"]);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    (value["runs"][0].clone(), run.code)
}

/// As if the disk was unplugged, which leaves an empty mount point.
fn empty_root(env: &Env, label: &str) {
    std::fs::rename(env.path(label), env.path("drawer")).unwrap();
    std::fs::create_dir(env.path(label)).unwrap();
}

#[test]
fn run_review_and_apply_by_name() {
    let env = images();
    let run = env.run(&["job", "run", "images"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stderr.contains("`symbolon plan show images`")
            && run.stderr.contains("`symbolon plan apply images --apply`"),
        "{}",
        run.stderr
    );
    settings(true).bind(|| {
        insta::assert_snapshot!("job_run_table", run.stdout);
        insta::assert_snapshot!("job_run_plan_list_table", env.ok(&["plan", "list"]));
    });
    assert_eq!(jobs(&env, &["list"])[0]["waiting_plan"], 1);
    assert_eq!(jobs(&env, &["list"])[0]["outcome"], "planned");

    assert!(env.ok(&["plan", "show", "images"]).contains("a.jpg"));
    env.ok(&["plan", "tick", "images", "--under", "old.jpg"]);
    env.ok(&["plan", "untick", "images", "--under", "old.jpg"]);
    env.ok(&["plan", "apply", "images"]);
    assert!(!env.path("disk2/a.jpg").exists());
    env.ok(&["plan", "apply", "images", "--apply", "--yes"]);
    assert!(env.path("disk2/a.jpg").exists() && env.path("disk3/b.jpg").exists());

    let (report, code) = run_images(&env);
    assert_eq!((report["outcome"].as_str(), code), (Some("up_to_date"), 0));
    // The newest plan has only leftovers; undoing means the one that was applied.
    assert_eq!(report["plan"], 2);
    env.ok(&["plan", "undo", "images", "--yes"]);
    assert!(!env.path("disk2/a.jpg").exists());
    env.ok(&["plan", "discard", "images"]);
}

#[test]
fn a_skipped_backup_is_a_warning_and_exit_0() {
    let env = images();
    env.ok(&["scan", "disk2"]);
    empty_root(&env, "disk2");
    let (report, code) = run_images(&env);
    assert_eq!(code, 0);
    assert_eq!(report["outcome"], "planned");
    assert_eq!(report["skipped"], "disk2");
    let run = env.run(&["job", "run", "images"]);
    assert_eq!(run.code, 0);
    assert!(
        run.stderr.contains("disk2: skipped, looks unmounted"),
        "{}",
        run.stderr
    );
    let detail = jobs(&env, &["show", "images"])[0]["detail"].clone();
    assert!(detail.as_str().unwrap().contains("disk2"), "{detail}");
    let list = env.ok(&["job", "list"]);
    assert!(list.contains(", disk2 not available"), "{list}");
}

#[test]
fn a_compared_location_that_is_away_says_when_it_was_scanned() {
    let env = images();
    let sides = [
        "--source",
        "disk1",
        "--backup",
        "disk2",
        "--compare",
        "disk3",
    ];
    env.ok(&[&["job", "edit", "images"], &sides[..]].concat());
    env.ok(&["scan", "disk3"]);
    empty_root(&env, "disk3");
    let (report, code) = run_images(&env);
    assert_eq!(code, 0);
    assert_eq!(report["skipped"], "");
    assert_eq!(report["recorded"], "disk3");
    let run = env.run(&["job", "run", "images"]);
    assert!(
        run.stderr.contains("disk3: compared as scanned at 20"),
        "{}",
        run.stderr
    );
}

#[test]
fn states_that_scan_asks_about_stop_a_run_without_a_question() {
    let env = images();
    env.ok(&["scan", "disk1"]);
    empty_root(&env, "disk1");
    // Also with --quiet, as from a schedule: this is an error, not a warning.
    let run = env.run(&["job", "run", "images", "--quiet"]);
    assert_eq!(run.code, 4);
    assert!(
        run.stderr.contains("disk1") && run.stderr.contains("unmounted"),
        "{}",
        run.stderr
    );
    let (report, code) = run_images(&env);
    assert_eq!((report["outcome"].as_str(), code), (Some("stopped"), 4));
    assert_eq!(report["plan"], Value::Null);
}

#[test]
fn quiet_prints_only_the_result() {
    let env = images();
    let run = env.run(&["job", "run", "images", "--quiet"]);
    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
}

#[test]
fn a_run_that_only_compares_prints_totals() {
    let env = disks();
    env.tree("disk1", &[("a.jpg", "photo a")]);
    env.ok(&[
        "job",
        "add",
        "images",
        "--compare",
        "disk1",
        "--compare",
        "disk2",
    ]);
    settings(true).bind(|| {
        insta::assert_snapshot!("job_run_compare_table", env.ok(&["job", "run", "images"]));
    });
    let value: Value = serde_json::from_str(&env.ok(&["job", "run", "images", "--json"])).unwrap();
    assert_eq!(value["runs"][0]["outcome"], "compared");
    assert_eq!(value["summary"]["only_in"]["entries"], 1);
}

#[test]
fn a_name_without_a_plan_is_an_error() {
    let env = images();
    for (name, expected) in [("images", "symbolon job run images"), ("nope", "nope")] {
        let run = env.run(&["plan", "show", name]);
        assert_eq!(run.code, 3);
        assert!(run.stderr.contains(expected), "{}", run.stderr);
    }
    env.ok(&["job", "run", "images"]);
    let run = env.run(&["plan", "undo", "images", "--yes"]);
    assert_eq!(run.code, 3);
    assert!(
        run.stderr.contains("no plan that was started"),
        "{}",
        run.stderr
    );
}

#[test]
fn an_untick_stays_over_runs_until_the_file_changes() {
    let env = images();
    env.ok(&["job", "run", "images"]);
    env.ok(&["plan", "untick", "images", "--under", "a.jpg"]);
    let ticked = |env: &Env| run_images(env).0["ticked"].clone();
    assert_eq!(ticked(&env), 2);
    assert_eq!(ticked(&env), 2);
    env.tree("disk1", &[("a.jpg", "photo a, edited")]);
    assert_eq!(ticked(&env), 4);
}

#[test]
fn a_saved_comparison_runs_again_after_closing_its_plan() {
    let env = images();
    env.ok(&["job", "run", "images"]);
    // The program dies while it writes to disk3, once disk2 has a file.
    let (copied, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let options = ExecOptions::default()
        .confirmed("disk2")
        .confirmed("disk3")
        .checkpoint(move |label, step| {
            if label == "disk2" && step == Checkpoint::Published {
                copied.send(()).ok();
            }
            if label == "disk3" && step == Checkpoint::TempVerified {
                wait.lock().unwrap().recv().unwrap();
                return Err(Fault::Crash);
            }
            Ok(())
        });
    let run = Executor::start(&env.open_catalog(), PlanId::from_i64(1), options).unwrap();
    run.wait().unwrap_err();
    for args in [&["job", "run", "images"][..], &["job", "remove", "images"]] {
        let run = env.run(args);
        assert_eq!(run.code, 4, "{}", run.stderr);
        assert!(
            run.stderr.contains("`symbolon plan close 1`"),
            "{}",
            run.stderr
        );
    }
    std::fs::rename(env.path("disk3"), env.path("drawer")).unwrap();
    assert_eq!(env.run(&["plan", "undo", "images", "--yes"]).code, 4);

    let run = env.run(&["plan", "close", "images"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let plans: Value = serde_json::from_str(&env.ok(&["plan", "list", "--json"])).unwrap();
    assert_eq!(plans["plans"][0]["closed"], true);
    assert_eq!(env.run(&["job", "run", "images"]).code, 0);
    assert!(env.ok(&["plan", "list"]).contains("(closed)"));

    // The drive that is there can be undone, and it says what is left out.
    let run = env.run(&["plan", "undo", "images", "--yes"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.contains("disk3"), "{}", run.stderr);
    let left: Vec<_> = std::fs::read_dir(env.path("disk2"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|name| name != ".symbolon")
        .collect();
    assert_eq!(left, ["old.jpg"]);
}
