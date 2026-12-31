//! `symbolon job`.

use serde_json::{Value, json};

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
