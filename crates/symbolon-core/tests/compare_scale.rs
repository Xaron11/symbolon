//! Spec §11: comparing two 200k-entry locations from the catalog in well under a few seconds.
//! Ignored by default (it builds a large catalog); `just test-acceptance` runs it.

#![expect(clippy::expect_used, reason = "test setup fails loudly by design")]

use std::time::Instant;

use rusqlite::{Connection, params};
use symbolon_core::catalog::{Catalog, NewLocation};
use symbolon_core::compare::{
    Category, CompareOptions, Comparison, Direction, RowFilter, RowOrder, Side,
};
use symbolon_core::hash::{HashAlgo, hash_bytes};
use symbolon_core::pathkey::RelPath;
use symbolon_core::plan::{ActionFilter, ActionKind, PlanOptions, Plans, Role, Selection};
use symbolon_core::query::Page;

const FILES: u64 = 200_000;
const PER_DIR: u64 = 100;
/// Empty directories only on a: each one is checked for anything beneath it.
const EMPTY_DIRS: u64 = 20_000;

/// Writes `FILES` file entries per location straight into the catalog, plus their directories:
/// on b, every 50th file has different content, every 100th exists only on one side, and every
/// 200th was moved; a also has `EMPTY_DIRS` empty directories.
fn populate(dir: &std::path::Path) -> Catalog {
    let catalog = Catalog::open(dir.join("catalog.db")).expect("open");
    let mut conn = Connection::open(catalog.path()).expect("connect");
    for label in ["a", "b"] {
        let root = dir.join(label);
        std::fs::create_dir(&root).expect("root");
        let location = catalog
            .add_location(NewLocation::local(label, &root))
            .expect("location");
        let tx = conn.transaction().expect("tx");
        let mut dirs = std::collections::BTreeSet::new();
        if label == "a" {
            dirs.extend((0..EMPTY_DIRS).map(|i| format!("empty{i:05}")));
        }
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns, hash_full, seen_scan_id)
                     VALUES (?1, ?2, ?3, ?4, 'file', ?5, 0, ?6, 1)",
                )
                .expect("prepare");
            for i in 0..FILES {
                let (mut path, mut content) = (
                    format!("d{:05}/f{i:07}.jpg", i / PER_DIR),
                    format!("content {i}"),
                );
                if label == "b" {
                    if i % 200 == 0 {
                        path = format!("moved/f{i:07}.jpg");
                    } else if i % 100 == 0 {
                        path = format!("only_b/f{i:07}.jpg");
                        content = format!("new {i}");
                    } else if i % 50 == 0 {
                        content = format!("changed {i}");
                    }
                }
                let rel = RelPath::from_path(path.as_ref()).expect("path");
                let key = rel.key();
                dirs.insert(key.parent().to_owned());
                let digest = hash_bytes(HashAlgo::Blake3, content.as_bytes());
                insert
                    .execute(params![
                        location.id.get(),
                        rel.as_bytes(),
                        key.as_str(),
                        key.parent(),
                        content.len() as u64,
                        digest.as_bytes()
                    ])
                    .expect("insert");
            }
            let mut insert_dir = tx
                .prepare(
                    "INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns, seen_scan_id)
                     VALUES (?1, CAST(?2 AS BLOB), ?2, '', 'dir', 0, 0, 1)",
                )
                .expect("prepare");
            for dir in &dirs {
                insert_dir
                    .execute(params![location.id.get(), dir])
                    .expect("insert dir");
            }
        }
        tx.commit().expect("commit");
    }
    catalog
}

#[test]
#[ignore = "builds two 200k-entry locations; run with `just test-acceptance`"]
fn compares_two_200k_entry_locations_quickly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let started = Instant::now();
    let catalog = populate(dir.path());
    let populated = started.elapsed();

    let started = Instant::now();
    let cmp = Comparison::new(
        &catalog,
        &[Side::location("a"), Side::location("b")],
        CompareOptions::default(),
    )
    .expect("compare");
    let compared = started.elapsed();

    let started = Instant::now();
    let summary = cmp.summary().expect("summary");
    let page = cmp
        .rows(
            &RowFilter::categories([Category::Different]),
            RowOrder::default(),
            &Page::first(500),
        )
        .expect("rows");
    let read = started.elapsed();

    assert_eq!(summary.entries(), 2 * FILES + EMPTY_DIRS);
    assert_eq!(summary.get(Category::Moved).rows, FILES / 200);
    assert_eq!(
        summary.get(Category::OnlyIn).rows,
        2 * (FILES / 100 - FILES / 200) + EMPTY_DIRS
    );
    assert_eq!(
        summary.get(Category::Different).rows,
        FILES / 50 - FILES / 100
    );
    assert_eq!(page.items.len(), 500);
    // Timing only means something in optimized builds; CI runs this instrumented for coverage.
    if !cfg!(debug_assertions) {
        assert!(compared.as_secs_f64() < 3.0, "comparison took {compared:?}");
    }
    eprintln!(
        "200k × 2: catalog built in {populated:.1?}, compared in {compared:.2?}, summary + first page in {read:.0?}"
    );
}

#[test]
#[ignore = "builds two 200k-entry locations; run with `just test-acceptance`"]
fn last_offset_page_is_fast() {
    let dir = tempfile::tempdir().expect("tempdir");
    let catalog = populate(dir.path());
    let cmp = Comparison::new(
        &catalog,
        &[Side::location("a"), Side::location("b")],
        CompareOptions::default(),
    )
    .expect("compare");
    let started = Instant::now();
    let roots = cmp
        .children(&RowFilter::default(), "", &Page::at(0, 100))
        .expect("children");
    let root_count = cmp.child_count(&RowFilter::default(), "").expect("count");
    let took = started.elapsed();
    assert_eq!(roots.items.len(), 100);
    eprintln!("tree root of {root_count} children, first page and count: {took:.1?}");
    if !cfg!(debug_assertions) {
        assert!(took.as_millis() < 1000, "tree root took {took:?}");
    }
    let identical = RowFilter::categories([Category::Identical]);
    for (name, filter, order) in [
        ("all, path", RowFilter::default(), RowOrder::default()),
        (
            "all, size desc",
            RowFilter::default(),
            RowOrder::Size(Direction::Desc),
        ),
        ("identical, path", identical.clone(), RowOrder::default()),
        (
            "identical, size desc",
            identical,
            RowOrder::Size(Direction::Desc),
        ),
    ] {
        let count: u64 = cmp
            .filtered_summary(&filter)
            .expect("summary")
            .categories
            .values()
            .map(|t| t.rows)
            .sum();
        // The first page in a size order builds that order's index once.
        let started = Instant::now();
        cmp.rows(&filter, order, &Page::at(0, 100)).expect("first");
        let first = started.elapsed();
        let started = Instant::now();
        let page = cmp
            .rows(&filter, order, &Page::at(count - 100, 100))
            .expect("rows");
        let took = started.elapsed();
        assert_eq!(page.items.len(), 100, "{name}");
        eprintln!("last page of {count} rows ({name}): {took:.1?} (first page {first:.1?})");
        if !cfg!(debug_assertions) {
            assert!(took.as_millis() < 50, "{name}: last page took {took:?}");
        }
    }
}

#[test]
#[ignore = "builds two 200k-entry locations; run with `just test-acceptance`"]
fn cursor_walk_is_linear() {
    let dir = tempfile::tempdir().expect("tempdir");
    let catalog = populate(dir.path());
    let cmp = Comparison::new(
        &catalog,
        &[Side::location("a"), Side::location("b")],
        CompareOptions::default(),
    )
    .expect("compare");
    // What `symbolon diff` does: every row, a page of 1000 after another.
    let started = Instant::now();
    let (mut rows, mut page) = (0, Page::first(1000));
    loop {
        let result = cmp
            .rows(&RowFilter::default(), RowOrder::default(), &page)
            .expect("rows");
        rows += result.items.len();
        match result.next {
            Some(cursor) => page = Page::after(cursor, 1000),
            None => break,
        }
    }
    let took = started.elapsed();
    assert_eq!(rows, 221_000);
    eprintln!("cursor walk over {rows} rows: {took:.2?}");
    if !cfg!(debug_assertions) {
        assert!(took.as_secs_f64() < 1.5, "cursor walk took {took:?}");
    }
}

#[test]
#[ignore = "builds two 200k-entry locations; run with `just test-acceptance`"]
fn plans_with_200k_actions_can_be_paged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let catalog = populate(dir.path());
    // Everything in a is new in an empty backup.
    let root = dir.path().join("c");
    std::fs::create_dir(&root).expect("root");
    catalog
        .add_location(NewLocation::local("c", &root))
        .expect("location");
    let conn = Connection::open(catalog.path()).expect("connect");
    // Planning needs completed scans, and something at the source's root.
    conn.execute_batch(
        "INSERT INTO scans (location_id, started_at, finished_at, status)
             SELECT id, 0, 0, 'completed' FROM locations",
    )
    .expect("scans");
    std::fs::write(dir.path().join("a/file"), "").expect("file");
    let cmp = Comparison::new(
        &catalog,
        &[Side::location("a"), Side::location("c")],
        CompareOptions::default(),
    )
    .expect("compare");

    let plans = Plans::open(&catalog).expect("plans");
    let started = Instant::now();
    let plan = plans
        .create(&cmp, &[Role::Source, Role::Backup], PlanOptions::default())
        .expect("plan");
    let planned = started.elapsed();
    let count = FILES + EMPTY_DIRS;
    let filter = ActionFilter::default();
    let started = Instant::now();
    let page = plans
        .actions(plan, &filter, &Page::at(count - 100, 100))
        .expect("last page");
    let read = started.elapsed();
    assert_eq!((page.items.len(), page.next), (100, None));
    let copies = ActionFilter::default().kinds([ActionKind::Copy]);
    let started = Instant::now();
    assert_eq!(plans.count(plan, &copies).expect("count"), FILES);
    let counted = started.elapsed();
    let started = Instant::now();
    let changed = plans
        .tick(plan, &Selection::Matching(ActionFilter::default()), false)
        .expect("untick");
    let ticked = started.elapsed();
    assert_eq!(changed, count);
    eprintln!(
        "{count} actions: planned in {planned:.2?}, last page in {read:.1?}, copies counted in {counted:.1?}, unticked in {ticked:.2?}"
    );
}

/// Location `label` with `FILES` files, every other one with the size and content that `shared`
/// gives, the rest all different.
fn add_same_size(catalog: &Catalog, dir: &std::path::Path, label: &str, shared: Shared) {
    let root = dir.join(label);
    std::fs::create_dir(&root).expect("root");
    let location = catalog
        .add_location(NewLocation::local(label, &root))
        .expect("location");
    let mut conn = Connection::open(catalog.path()).expect("connect");
    let tx = conn.transaction().expect("tx");
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns, hash_partial, hash_full, seen_scan_id)
                 VALUES (?1, CAST(?2 AS BLOB), ?2, ?3, 'file', ?4, 0, ?5, ?6, 1)",
            )
            .expect("prepare");
        for i in 0..FILES {
            let parent = format!("{label}{:05}", i / PER_DIR);
            let same = i % 2 == 0;
            let digest = |text: String| hash_bytes(HashAlgo::Blake3, text.as_bytes());
            let own = digest(format!("content {i}"));
            let (size, partial, full) = match shared {
                Shared::Nothing => (1_000_000 + i, None, None),
                _ if !same => (1_000_000 + i, None, None),
                Shared::Size => (500_000, None, None),
                // Half with a partial digest, as after cancelled hashing.
                Shared::SizeSomePartial => (500_000, (i % 4 == 0).then_some(own), None),
                Shared::Content => (500_000, None, Some(digest("same".to_owned()))),
            };
            insert
                .execute(params![
                    location.id.get(),
                    format!("{parent}/f{i:07}"),
                    parent,
                    size,
                    partial.as_ref().map(symbolon_core::hash::Digest::as_bytes),
                    full.as_ref().map(symbolon_core::hash::Digest::as_bytes),
                ])
                .expect("insert");
        }
    }
    tx.commit().expect("commit");
}

/// What half the files of a location have in common.
#[derive(Debug, Clone, Copy)]
enum Shared {
    Nothing,
    Size,
    SizeSomePartial,
    Content,
}

#[test]
#[ignore = "builds 200k-entry locations; run with `just test-acceptance`"]
fn large_groups_of_one_size_are_planned_quickly() {
    // A search of the whole group for each file would take minutes, in any build.
    let limit = if cfg!(debug_assertions) { 60.0 } else { 5.0 };
    for (left, right, duplicates) in [
        (Shared::Nothing, None, false),
        (Shared::Size, None, false),
        (Shared::SizeSomePartial, None, false),
        (Shared::SizeSomePartial, None, true),
        (Shared::Content, None, true),
        (Shared::Content, Some(Shared::Content), false),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let catalog = Catalog::open(dir.path().join("catalog.db")).expect("open");
        add_same_size(&catalog, dir.path(), "a", left);
        if let Some(right) = right {
            add_same_size(&catalog, dir.path(), "b", right);
        } else {
            let root = dir.path().join("b");
            std::fs::create_dir(&root).expect("root");
            catalog
                .add_location(NewLocation::local("b", &root))
                .expect("location");
        }
        let started = Instant::now();
        let cmp = Comparison::new(
            &catalog,
            &[Side::location("a"), Side::location("b")],
            CompareOptions::default().duplicates(duplicates),
        )
        .expect("compare");
        let compared = started.elapsed();
        let started = Instant::now();
        let needs = cmp.hash_needs().expect("needs");
        let planned = started.elapsed();
        let files: u64 = needs.iter().map(|n| n.partial_files + n.full_files).sum();
        let name = format!("{left:?} against {right:?}, duplicates {duplicates}");
        eprintln!(
            "{name}: compared in {compared:.2?}, {files} files to hash found in {planned:.2?}"
        );
        let took = (compared + planned).as_secs_f64();
        assert!(took < limit, "{name}: took {took:.1} s");
    }
}
