//! Plans stored in the catalog: reading, ticking and discarding them (ADR-0028).

#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

use rusqlite::Connection;
use symbolon_core::catalog::{Catalog, NewLocation};
use symbolon_core::plan::{
    Action, ActionFilter, ActionKind, ActionStatus, Note, PlanError, PlanId, PlanStatus, Plans,
    Role, Selection,
};
use symbolon_core::query::Page;

const PLAN: PlanId = PlanId::from_i64(1);

struct Stored {
    dir: tempfile::TempDir,
    catalog: Catalog,
    plans: Plans,
}

/// A plan from `laptop` to `disk:backup` with one action of most kinds, inserted as rows.
fn stored() -> Stored {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
    for label in ["laptop", "disk"] {
        let root = dir.path().join(label);
        std::fs::create_dir(&root).unwrap();
        catalog
            .add_location(NewLocation::local(label, root))
            .unwrap();
    }
    sql(
        &catalog,
        "INSERT INTO plans (id, created_at, status, hash_algo) VALUES (1, 1795000000000, 'draft', 'blake3');
         INSERT INTO plan_sides (plan_id, side_index, location_id, label, root_raw, path_encoding, subpath_raw, role)
             SELECT 1, id - 1, id, label, CAST('/data/' || label AS BLOB), 'posix',
                 CASE label WHEN 'disk' THEN CAST('backup' AS BLOB) ELSE x'' END,
                 CASE label WHEN 'disk' THEN 'backup' ELSE 'source' END
             FROM locations;
         INSERT INTO plan_actions (id, plan_id, seq, kind, ticked, note, src_side, src_path_raw, src_size, src_digest, dst_side, dst_path_raw, old_size) VALUES
             (1, 1, 0, 'copy', 1, NULL, 0, CAST('a.jpg' AS BLOB), 100, zeroblob(32), 1, CAST('backup/a.jpg' AS BLOB), NULL),
             (2, 1, 1, 'copy', 1, NULL, 0, CAST('trip/b.jpg' AS BLOB), 20, NULL, 1, CAST('backup/trip/b.jpg' AS BLOB), NULL),
             (3, 1, 2, 'copy', 1, NULL, 0, CAST('trip-2/c.jpg' AS BLOB), 3, NULL, 1, CAST('backup/trip-2/c.jpg' AS BLOB), NULL),
             (4, 1, 3, 'quarantine', 0, NULL, NULL, NULL, NULL, NULL, 1, CAST('backup/trip/old.jpg' AS BLOB), 7),
             (5, 1, 4, 'problem', 0, 'kind_clash', 0, CAST('x' AS BLOB), 0, NULL, 1, CAST('backup/x' AS BLOB), 0);",
    );
    let plans = Plans::open(&catalog).unwrap();
    Stored {
        dir,
        catalog,
        plans,
    }
}

fn sql(catalog: &Catalog, text: &str) {
    let conn = Connection::open(catalog.path()).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute_batch(text).unwrap();
}

fn everything() -> Selection {
    Selection::Matching(ActionFilter::default())
}

impl Stored {
    fn actions(&self, filter: &ActionFilter) -> Vec<Action> {
        self.plans
            .actions(PLAN, filter, &Page::first(100))
            .unwrap()
            .items
    }

    fn ticked(&self) -> Vec<i64> {
        self.actions(&ActionFilter::default().ticked(true))
            .iter()
            .map(|a| a.id)
            .collect()
    }
}

#[test]
fn a_plan_is_read_with_its_sides_totals_and_actions() {
    let s = stored();
    let info = s.plans.get(PLAN).unwrap();
    assert_eq!(info.status, PlanStatus::Draft);
    let disk = &info.sides[1];
    assert_eq!(
        (disk.label.as_str(), disk.root.as_str(), disk.role),
        ("disk", "/data/disk", Role::Backup)
    );
    assert_eq!(disk.subpath.key().as_str(), "backup");
    let copies = info.totals.iter().find(|t| t.kind == ActionKind::Copy);
    let copies = copies.unwrap();
    assert_eq!(copies.side, 1);
    assert_eq!((copies.totals.actions, copies.totals.bytes), (3, 123));
    assert_eq!((copies.totals.ticked, copies.totals.ticked_bytes), (3, 123));
    let removed = info
        .totals
        .iter()
        .find(|t| t.kind == ActionKind::Quarantine);
    let removed = removed.unwrap().totals;
    assert_eq!((removed.bytes, removed.ticked), (7, 0));

    let actions = s.actions(&ActionFilter::default());
    let first = &actions[0];
    assert_eq!(first.status, ActionStatus::Planned);
    let source = first.source.as_ref().unwrap();
    assert_eq!((source.side, source.path.key().as_str()), (0, "a.jpg"));
    let state = source.state.as_ref().unwrap();
    assert_eq!((state.size, state.digest.is_some()), (100, true));
    assert_eq!(first.target.path.key().as_str(), "backup/a.jpg");
    assert_eq!(first.old, None);
    assert_eq!(actions[3].source, None);
    assert_eq!(actions[3].old.as_ref().unwrap().size, 7);
    assert_eq!(actions[4].note, Some(Note::KindClash));

    let listed = s.plans.list(&Page::first(10)).unwrap().items;
    assert_eq!(listed, [info]);
    let missing = s.plans.get(PlanId::from_i64(9));
    assert!(matches!(missing, Err(PlanError::NotFound(id)) if id.get() == 9));
}

#[test]
fn actions_are_filtered_and_paged_by_cursor_and_offset() {
    let s = stored();
    let copies = ActionFilter::default().kinds([ActionKind::Copy]);
    let first = s.plans.actions(PLAN, &copies, &Page::first(2)).unwrap();
    assert_eq!(first.items.iter().map(|a| a.id).collect::<Vec<_>>(), [1, 2]);
    let second = s
        .plans
        .actions(PLAN, &copies, &Page::after(first.next.unwrap(), 2))
        .unwrap();
    assert_eq!(second.items.iter().map(|a| a.id).collect::<Vec<_>>(), [3]);
    assert_eq!(second.next, None);
    let jumped = s.plans.actions(PLAN, &copies, &Page::at(1, 1)).unwrap();
    assert_eq!(jumped.items[0].id, 2);
    let none = ActionFilter::default().statuses([ActionStatus::Done]);
    assert_eq!(s.actions(&none), []);
    assert_eq!(s.actions(&ActionFilter::default().side(0)), []);
    let under = |prefix: &str| s.actions(&ActionFilter::default().under(prefix)).len();
    // `trip-2` is not beneath `trip`, and nothing has a key with a broken escape.
    assert_eq!((under("backup/trip"), under("backup/tri")), (2, 0));
    assert_eq!(
        (under(""), under("%zz")),
        (s.actions(&ActionFilter::default()).len(), 0)
    );
}

#[test]
fn roots_are_shown_without_the_windows_prefix() {
    let s = stored();
    sql(
        &s.catalog,
        r"UPDATE plan_sides SET path_encoding = 'wtf8', root_raw = CAST('\\?\C:\data' AS BLOB)",
    );
    assert_eq!(s.plans.get(PLAN).unwrap().sides[0].root, r"C:\data");
}

#[test]
fn ticking_changes_only_the_selection() {
    let s = stored();
    let under = |kind: Option<ActionKind>, prefix: &str| {
        Selection::Matching(ActionFilter::default().kinds(kind).under(prefix))
    };
    // `trip-2` and `trip/` differ only after the folder's name.
    let changed = s.plans.tick(PLAN, &under(None, "backup/trip"), false);
    assert_eq!(changed.unwrap(), 1);
    assert_eq!(s.ticked(), [1, 3]);
    let removed = under(Some(ActionKind::Quarantine), "backup/trip");
    assert_eq!(s.plans.tick(PLAN, &removed, true).unwrap(), 1);
    assert_eq!(s.ticked(), [1, 3, 4]);
    let copies = Selection::Matching(ActionFilter::default().kinds([ActionKind::Copy]));
    assert_eq!(s.plans.tick(PLAN, &copies, false).unwrap(), 2);
    assert_eq!(s.ticked(), [4]);
    let single = Selection::Actions(vec![3, 99]);
    assert_eq!(s.plans.tick(PLAN, &single, true).unwrap(), 1);
    assert_eq!(s.ticked(), [3, 4]);
    assert_eq!(s.plans.tick(PLAN, &under(None, ""), false).unwrap(), 2);
    assert_eq!(s.ticked(), Vec::<i64>::new());
}

#[test]
fn count_agrees_with_the_actions_listed() {
    let s = stored();
    let all = ActionFilter::default;
    for (filter, expected) in [
        (all(), 5),
        (all().kinds([ActionKind::Copy]), 3),
        (all().ticked(true), 3),
        (all().under("backup/trip"), 2),
        (all().noted(true), 1),
        (all().noted(false), 4),
        (all().under("%zz"), 0),
    ] {
        assert_eq!(s.actions(&filter).len(), expected, "{filter:?}");
        let count = s.plans.count(PLAN, &filter).unwrap();
        assert_eq!(count, expected as u64, "{filter:?}");
    }
    let missing = s.plans.count(PlanId::from_i64(9), &all());
    assert!(matches!(missing, Err(PlanError::NotFound(_))));
}

#[test]
fn ticking_a_filter_changes_only_what_it_shows() {
    let s = stored();
    let copies = |side| {
        let filter = ActionFilter::default().kinds([ActionKind::Copy]);
        Selection::Matching(filter.side(side))
    };
    assert_eq!(s.plans.tick(PLAN, &copies(0), false).unwrap(), 0);
    assert_eq!(s.plans.tick(PLAN, &copies(1), false).unwrap(), 3);
    assert_eq!(s.ticked(), Vec::<i64>::new());
    let unticked = Selection::Matching(ActionFilter::default().ticked(false));
    assert_eq!(s.plans.tick(PLAN, &unticked, true).unwrap(), 4);
}

#[test]
fn noted_actions_can_be_left_out_of_a_tick() {
    let s = stored();
    sql(
        &s.catalog,
        "UPDATE plan_actions SET note = 'backup_newer', ticked = 0 WHERE id = 2",
    );
    let copies = ActionFilter::default().kinds([ActionKind::Copy]);
    let totals = || {
        let info = s.plans.get(PLAN).unwrap();
        let copies = info.totals.iter().find(|t| t.kind == ActionKind::Copy);
        copies.unwrap().totals
    };
    let plain = Selection::Matching(copies.clone().noted(false));
    s.plans.tick(PLAN, &plain, false).unwrap();
    assert_eq!(s.plans.tick(PLAN, &plain, true).unwrap(), 2);
    assert_eq!(s.ticked(), [1, 3]);
    assert_eq!((totals().noted, totals().noted_ticked), (1, 0));
    let noted = Selection::Matching(copies.noted(true));
    assert_eq!(s.plans.tick(PLAN, &noted, true).unwrap(), 1);
    assert_eq!((totals().noted, totals().noted_ticked), (1, 1));
}

#[test]
fn headers_list_plans_without_reading_their_actions() {
    let s = stored();
    let info = s.plans.get(PLAN).unwrap();
    let headers = s.plans.headers(&Page::first(10)).unwrap().items;
    let [header] = headers.as_slice() else {
        panic!("one plan, not {headers:?}");
    };
    assert_eq!((header.id, header.status), (info.id, info.status));
    assert_eq!(
        (header.created_at, header.finished_at),
        (info.created_at, info.finished_at)
    );
    assert_eq!(header.sides, info.sides);
    assert_eq!(s.plans.total().unwrap(), 1);
}

#[test]
fn problems_cannot_be_ticked() {
    let s = stored();
    assert_eq!(s.plans.tick(PLAN, &everything(), true).unwrap(), 1);
    let one = Selection::Actions(vec![5]);
    assert_eq!(s.plans.tick(PLAN, &one, true).unwrap(), 0);
    assert_eq!(s.ticked(), [1, 2, 3, 4]);
}

#[test]
fn an_applied_plan_cannot_be_edited() {
    let s = stored();
    sql(&s.catalog, "UPDATE plans SET status = 'applied'");
    let ticked = s.plans.tick(PLAN, &everything(), false);
    assert!(matches!(ticked, Err(PlanError::NotDraft(PLAN))));
    assert!(matches!(
        s.plans.discard(PLAN),
        Err(PlanError::NotDraft(PLAN))
    ));
    assert_eq!(s.ticked(), [1, 2, 3]);
}

#[test]
fn a_discarded_plan_keeps_no_actions() {
    let s = stored();
    s.plans.discard(PLAN).unwrap();
    assert_eq!(s.plans.get(PLAN).unwrap().status, PlanStatus::Discarded);
    assert_eq!(s.actions(&ActionFilter::default()), []);
}

#[test]
fn removing_a_location_keeps_its_plans() {
    let s = stored();
    s.catalog.remove_location("disk").unwrap();
    let info = s.plans.get(PLAN).unwrap();
    let disk = &info.sides[1];
    assert_eq!(disk.location, None);
    assert_eq!(
        (disk.label.as_str(), disk.root.as_str()),
        ("disk", "/data/disk")
    );
    assert!(info.sides[0].location.is_some());
    assert_eq!(s.actions(&ActionFilter::default()).len(), 5);
    drop(s.dir);
}

#[cfg(feature = "local")]
mod create {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use rusqlite::{Connection, params};
    use symbolon_core::catalog::{Catalog, HashPolicy, NewLocation};
    use symbolon_core::compare::{CompareOptions, Comparison, RowFilter, Side};
    use symbolon_core::pathkey::KeyOptions;
    use symbolon_core::plan::{
        Action, ActionFilter, PlanError, PlanId, PlanOptions, PlanRows, Plans, Role, Tick,
    };
    use symbolon_core::query::Page;
    use symbolon_core::scan::{ScanOptions, Scanner};

    use super::sql;

    const SOURCE_TO_BACKUP: [Role; 2] = [Role::Source, Role::Backup];

    struct Fixture {
        dir: tempfile::TempDir,
        catalog: Catalog,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
            Self { dir, catalog }
        }

        /// Locations `src` and `bak`, scanned with these files.
        fn pair(source: &[(&str, &str)], backup: &[(&str, &str)]) -> Self {
            let f = Self::new();
            f.location("src", source);
            f.location("bak", backup);
            f
        }

        fn root(&self, label: &str) -> PathBuf {
            self.dir.path().join(label)
        }

        fn write(&self, label: &str, path: &str, contents: &str, mtime: u64) {
            let path = self.root(label).join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
                .unwrap();
        }

        /// Paths ending in `/` are empty directories.
        fn location(&self, label: &str, files: &[(&str, &str)]) {
            self.location_with(label, HashPolicy::Eager, files);
        }

        fn location_with(&self, label: &str, policy: HashPolicy, files: &[(&str, &str)]) {
            fs::create_dir_all(self.root(label)).unwrap();
            for (path, contents) in files {
                if path.ends_with('/') {
                    fs::create_dir_all(self.root(label).join(path)).unwrap();
                } else {
                    self.write(label, path, contents, 1_000);
                }
            }
            self.catalog
                .add_location(NewLocation::local(label, self.root(label)).hash_policy(policy))
                .unwrap();
            self.scan(label);
        }

        fn scan(&self, label: &str) {
            Scanner::start(&self.catalog, label, ScanOptions::default())
                .unwrap()
                .wait()
                .unwrap();
        }

        fn create_with(
            &self,
            sides: &[&str],
            roles: &[Role],
            options: PlanOptions,
            compare: CompareOptions,
        ) -> Result<PlanId, PlanError> {
            let sides: Vec<Side> = sides.iter().map(|s| s.parse().unwrap()).collect();
            let cmp = Comparison::new(&self.catalog, &sides, compare).unwrap();
            Plans::open(&self.catalog)?.create(&cmp, roles, options)
        }

        fn create(&self, sides: &[&str], roles: &[Role]) -> Result<PlanId, PlanError> {
            self.create_with(
                sides,
                roles,
                PlanOptions::default(),
                CompareOptions::default(),
            )
        }

        fn actions(&self, plan: PlanId) -> Vec<Action> {
            Plans::open(&self.catalog)
                .unwrap()
                .actions(plan, &ActionFilter::default(), &Page::first(1000))
                .unwrap()
                .items
        }

        fn planned(&self, sides: &[&str], roles: &[Role]) -> Vec<String> {
            let plan = self.create(sides, roles).unwrap();
            self.actions(plan).iter().map(shape).collect()
        }

        /// What a plan from `src` to `bak` of only these rows does.
        fn planned_rows(&self, rows: &PlanRows) -> Result<Vec<String>, PlanError> {
            let sides = ["src", "bak"].map(Side::location);
            let cmp = Comparison::new(&self.catalog, &sides, CompareOptions::default()).unwrap();
            let plan = Plans::open(&self.catalog)?.create_from(
                &cmp,
                rows,
                &SOURCE_TO_BACKUP,
                PlanOptions::default(),
            )?;
            Ok(self.actions(plan).iter().map(shape).collect())
        }

        fn planned_pair(&self) -> Vec<String> {
            self.planned(&["src", "bak"], &SOURCE_TO_BACKUP)
        }
    }

    /// `+ copy 0:a -> 1:a (note)`: `+` when ticked, the source left out when there is none.
    fn shape(action: &Action) -> String {
        let tick = if action.ticked { '+' } else { '-' };
        let source = action
            .source
            .as_ref()
            .map_or_else(String::new, |s| format!("{}:{} -> ", s.side, s.path));
        let note = action.note.map_or_else(String::new, |n| format!(" ({n})"));
        let target = &action.target;
        format!(
            "{tick} {} {source}{}:{}{note}",
            action.kind, target.side, target.path
        )
    }

    #[test]
    fn new_files_are_copied() {
        let f = Fixture::pair(&[("a", "1"), ("d/b", "2")], &[("a", "1")]);
        let plan = f.create(&["src", "bak"], &SOURCE_TO_BACKUP).unwrap();
        let actions = f.actions(plan);
        assert_eq!(shape(&actions[0]), "+ copy 0:d/b -> 1:d/b");
        assert_eq!(actions.len(), 1);
        let source = actions[0].source.as_ref().unwrap().state.as_ref().unwrap();
        assert_eq!((source.size, source.mtime_ns), (1, Some(1_000_000_000_000)));
        assert!(source.digest.is_some());
        assert_eq!(actions[0].old, None);
    }

    #[test]
    fn changed_files_are_replaced() {
        let f = Fixture::pair(&[("a", "new"), ("same-size", "x")], &[("a", "1")]);
        f.write("bak", "same-size", "y", 1_000);
        f.scan("bak");
        let plan = f.create(&["src", "bak"], &SOURCE_TO_BACKUP).unwrap();
        let actions = f.actions(plan);
        assert_eq!(
            actions.iter().map(shape).collect::<Vec<_>>(),
            [
                "+ replace 0:a -> 1:a",
                "+ replace 0:same-size -> 1:same-size"
            ]
        );
        assert_eq!(actions[0].old.as_ref().unwrap().size, 1);
    }

    #[test]
    fn a_newer_backup_file_is_not_replaced_unasked() {
        let f = Fixture::pair(&[("a", "old")], &[]);
        f.write("bak", "a", "edited", 2_000);
        f.scan("bak");
        assert_eq!(f.planned_pair(), ["- replace 0:a -> 1:a (backup_newer)"]);
    }

    #[test]
    fn backup_files_edited_since_the_last_copy_are_marked() {
        let f = Fixture::pair(&[("a", "source"), ("same", "source")], &[]);
        // As if an earlier plan had written `a`, `gone` and `same` with the content `copied`.
        let copied =
            symbolon_core::hash::hash_bytes(symbolon_core::hash::HashAlgo::Blake3, b"copied");
        let first = f.create(&["src", "bak"], &SOURCE_TO_BACKUP).unwrap();
        let conn = Connection::open(f.catalog.path()).unwrap();
        for (seq, path) in ["a", "gone", "same"].iter().enumerate() {
            conn.execute(
                "INSERT INTO plan_actions (plan_id, seq, kind, ticked, dst_side, dst_path_raw,
                     status, new_size, new_mtime_ns, new_digest)
                 VALUES (?1, ?2, 'copy', 1, 1, ?3, 'done', 6, 1000000000000, ?4)",
                params![first.get(), 100 + seq, path.as_bytes(), copied.as_bytes()],
            )
            .unwrap();
        }
        for (path, contents) in [("a", "edited"), ("gone", "edited"), ("same", "copied")] {
            f.write("bak", path, contents, 500);
        }
        f.scan("bak");
        assert_eq!(
            f.planned_pair(),
            [
                "- replace 0:a -> 1:a (backup_edited)",
                "+ replace 0:same -> 1:same",
                "- quarantine 1:gone (backup_edited)",
            ]
        );
    }

    #[test]
    fn an_edited_duplicate_stays_unticked() {
        let f = Fixture::pair(&[("a", "1"), ("b", "1")], &[("c", "1")]);
        let first = f.create(&["src", "bak"], &SOURCE_TO_BACKUP).unwrap();
        let conn = Connection::open(f.catalog.path()).unwrap();
        conn.execute(
            "INSERT INTO plan_actions (plan_id, seq, kind, ticked, dst_side, dst_path_raw, status,
                 new_size, new_digest)
             VALUES (?1, 100, 'copy', 1, 1, CAST('c' AS BLOB), 'done', 1, zeroblob(32))",
            [first.get()],
        )
        .unwrap();
        let options = PlanOptions {
            extra: Tick::Ticked,
            ..PlanOptions::default()
        };
        let compare = CompareOptions::default();
        let plan = f
            .create_with(&["src", "bak"], &SOURCE_TO_BACKUP, options, compare)
            .unwrap();
        assert_eq!(
            shape(&f.actions(plan)[2]),
            "- quarantine 1:c (backup_edited)"
        );
    }

    #[test]
    fn files_only_in_the_backup_are_listed_unticked() {
        let f = Fixture::pair(&[("a", "1")], &[("a", "1"), ("old", "2")]);
        assert_eq!(f.planned_pair(), ["- quarantine 1:old"]);
    }

    #[test]
    fn one_file_at_another_path_is_moved_within_the_backup() {
        let f = Fixture::pair(&[("new/a", "1")], &[("old/a", "1")]);
        assert_eq!(f.planned_pair(), ["+ move 1:old/a -> 1:new/a"]);
    }

    #[test]
    fn several_files_with_one_content_are_copied_not_moved() {
        let f = Fixture::pair(&[("a", "1"), ("b", "1")], &[("c", "1")]);
        assert_eq!(
            f.planned_pair(),
            [
                "+ copy 0:a -> 1:a",
                "+ copy 0:b -> 1:b",
                "- quarantine 1:c (several_matches)",
            ]
        );
    }

    #[test]
    fn empty_directories_are_created_but_never_removed() {
        let f = Fixture::pair(&[("d/e/", "")], &[("only-here/", "")]);
        assert_eq!(f.planned_pair(), ["+ mkdir 0:d/e -> 1:d/e"]);
    }

    fn keys(keys: &[&str]) -> PlanRows {
        PlanRows::Keys(keys.iter().map(|&key| key.to_owned()).collect())
    }

    #[test]
    fn only_picked_rows_are_planned() {
        let f = Fixture::pair(&[("a", "1"), ("b", "2"), ("c", "3")], &[]);
        assert_eq!(
            f.planned_rows(&keys(&["b"])).unwrap(),
            ["+ copy 0:b -> 1:b"]
        );
    }

    #[test]
    fn only_rows_matching_a_filter_are_planned() {
        let f = Fixture::pair(&[("a.jpg", "1"), ("b.txt", "2")], &[]);
        let photos = PlanRows::Matching(RowFilter::default().extension("jpg"));
        assert_eq!(
            f.planned_rows(&photos).unwrap(),
            ["+ copy 0:a.jpg -> 1:a.jpg"]
        );
    }

    #[test]
    fn a_picked_file_below_a_clash_is_a_problem() {
        let f = Fixture::pair(&[("x/y", "1")], &[("x", "2")]);
        assert_eq!(
            f.planned_rows(&keys(&["x/y"])).unwrap(),
            ["- problem 0:x/y -> 1:x/y (kind_clash)"]
        );
    }

    #[test]
    fn picking_nothing_that_differs_is_nothing_to_plan() {
        let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[("a", "1")]);
        for rows in [keys(&["a"]), keys(&[]), keys(&["gone"])] {
            let planned = f.planned_rows(&rows);
            assert!(matches!(planned, Err(PlanError::NothingToPlan)));
        }
        assert_eq!(Plans::open(&f.catalog).unwrap().total().unwrap(), 0);
    }

    #[test]
    fn clashing_kinds_are_problems_with_everything_beneath() {
        let f = Fixture::pair(
            &[("d/x", "1"), ("d-1", "2"), ("e", "3")],
            &[("d", "4"), ("e/y", "5")],
        );
        assert_eq!(
            f.planned_pair(),
            [
                "+ copy 0:d-1 -> 1:d-1",
                "- quarantine 1:e/y",
                "- problem 0:d -> 1:d (kind_clash)",
                "- problem 0:d/x -> 1:d/x (kind_clash)",
                "- problem 0:e -> 1:e (kind_clash)",
            ]
        );
    }

    #[test]
    fn files_that_may_be_equal_are_problems_until_hashed() {
        let f = Fixture::new();
        f.location_with("src", HashPolicy::Lazy, &[("a", "1")]);
        f.location_with("bak", HashPolicy::Lazy, &[("a", "1")]);
        assert_eq!(f.planned_pair(), ["- problem 0:a -> 1:a (unverified)"]);
        let fast = CompareOptions::default().assume_equal_within(Duration::ZERO);
        let plan = f.create_with(
            &["src", "bak"],
            &SOURCE_TO_BACKUP,
            PlanOptions::default(),
            fast,
        );
        assert!(matches!(plan, Err(PlanError::NothingToPlan)));
        // Nor is an empty plan left in the catalog.
        let plans = Plans::open(&f.catalog).unwrap();
        assert_eq!(plans.list(&Page::first(10)).unwrap().items.len(), 1);
    }

    #[test]
    fn source_files_sharing_a_matched_path_are_problems() {
        let f = Fixture::pair(&[], &[]);
        for path in ["A", "a"] {
            f.write("src", path, path, 1_000);
        }
        f.scan("src");
        if fs::read_dir(f.root("src")).unwrap().count() < 2 {
            return; // The filesystem ignores case.
        }
        let keys = KeyOptions {
            case_insensitive: true,
            ..KeyOptions::default()
        };
        let plan = f
            .create_with(
                &["src", "bak"],
                &SOURCE_TO_BACKUP,
                PlanOptions::default(),
                CompareOptions::default().keys(keys),
            )
            .unwrap();
        assert_eq!(
            f.actions(plan).iter().map(shape).collect::<Vec<_>>(),
            [
                "- problem 0:A -> 1:A (collision)",
                "- problem 0:a -> 1:a (collision)"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_problems_unless_equal() {
        use std::os::unix::fs::symlink;
        let f = Fixture::pair(&[], &[]);
        for (label, path, target) in [
            ("src", "equal", "x"),
            ("bak", "equal", "x"),
            ("src", "new", "x"),
            ("src", "other", "x"),
            ("bak", "other", "y"),
            ("bak", "extra", "x"),
        ] {
            symlink(target, f.root(label).join(path)).unwrap();
        }
        f.scan("src");
        f.scan("bak");
        assert_eq!(
            f.planned_pair(),
            [
                "- problem 1:extra (symlink)",
                "- problem 0:new -> 1:new (symlink)",
                "- problem 0:other -> 1:other (symlink)",
            ]
        );
    }

    #[test]
    fn each_backup_gets_its_own_actions() {
        let f = Fixture::pair(&[("a", "1"), ("b", "2")], &[("a", "1")]);
        f.location("usb", &[("b", "2"), ("moved", "1")]);
        assert_eq!(
            f.planned(
                &["src", "bak", "usb"],
                &[Role::Source, Role::Backup, Role::Backup]
            ),
            ["+ move 2:moved -> 2:a", "+ copy 0:b -> 1:b"]
        );
    }

    #[test]
    fn compare_only_sides_are_never_targets() {
        let f = Fixture::pair(&[("a", "1")], &[]);
        f.location("usb", &[("z", "3"), ("a", "other")]);
        let roles = [Role::Source, Role::Backup, Role::CompareOnly];
        assert_eq!(
            f.planned(&["src", "bak", "usb"], &roles),
            ["+ copy 0:a -> 1:a"]
        );
    }

    #[test]
    fn subpaths_map_onto_each_other() {
        let f = Fixture::pair(
            &[("Photos/a.jpg", "1"), ("Photos/t/b", "2"), ("other", "3")],
            &[("2026/old", "4"), ("else", "5")],
        );
        assert_eq!(
            f.planned(&["src:Photos", "bak:2026"], &SOURCE_TO_BACKUP),
            [
                "+ copy 0:Photos/a.jpg -> 1:2026/a.jpg",
                "+ copy 0:Photos/t/b -> 1:2026/t/b",
                "- quarantine 1:2026/old",
            ]
        );
    }

    #[test]
    fn omit_leaves_the_group_out() {
        let f = Fixture::pair(
            &[("new", "1"), ("changed", "2"), ("to", "5"), ("dir/", "")],
            &[("changed", "3"), ("extra", "4"), ("from", "5")],
        );
        let kinds = |new_files, changed, extra| {
            let options = PlanOptions {
                new_files,
                changed,
                extra,
                permissions: false,
            };
            let plan = f
                .create_with(
                    &["src", "bak"],
                    &SOURCE_TO_BACKUP,
                    options,
                    CompareOptions::default(),
                )
                .unwrap();
            f.actions(plan)
                .iter()
                .map(|a| format!("{}{}", if a.ticked { '+' } else { '-' }, a.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(Tick::Unticked, Tick::Omit, Tick::Omit),
            ["-mkdir", "-copy"]
        );
        assert_eq!(
            kinds(Tick::Omit, Tick::Unticked, Tick::Omit),
            ["-move", "-replace"]
        );
        assert_eq!(kinds(Tick::Omit, Tick::Omit, Tick::Ticked), ["+quarantine"]);
    }

    #[test]
    fn symbolons_own_files_are_not_planned() {
        let f = Fixture::pair(
            &[("disk/.symbolon/location.json", "1"), ("disk/a", "2")],
            &[],
        );
        assert_eq!(
            f.planned(&["src:disk", "bak"], &SOURCE_TO_BACKUP),
            ["+ copy 0:disk/a -> 1:a"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn files_the_source_scan_could_not_read_are_not_taken_for_deleted() {
        use std::os::unix::fs::PermissionsExt as _;
        let both = [("p/a", "1"), ("p/b", "2"), ("p-2", "3")];
        let f = Fixture::pair(&both, &both);
        f.write("src", "copy-of-a", "1", 1_000);
        fs::remove_file(f.root("src").join("p-2")).unwrap();
        let locked = f.root("src").join("p");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(&locked).is_ok();
        f.scan("src");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            return; // Running as root.
        }
        let options = PlanOptions {
            extra: Tick::Ticked,
            ..PlanOptions::default()
        };
        let planned = |sides: &[&str]| -> Vec<String> {
            let plan = f
                .create_with(sides, &SOURCE_TO_BACKUP, options, CompareOptions::default())
                .unwrap();
            f.actions(plan).iter().map(shape).collect()
        };
        assert_eq!(
            planned(&["src", "bak"]),
            [
                "+ copy 0:copy-of-a -> 1:copy-of-a",
                "+ quarantine 1:p-2",
                "- problem 1:p/a (source_unread)",
                "- problem 1:p/b (source_unread)",
            ]
        );
        // A warning without a path could be about anything.
        sql(&f.catalog, "UPDATE scan_warnings SET rel_path_raw = NULL");
        assert_eq!(
            planned(&["src", "bak"])[1],
            "- problem 1:p-2 (source_unread)"
        );
    }

    #[test]
    fn an_empty_source_cannot_be_planned() {
        let f = Fixture::pair(
            &[("Photos/a", "1"), ("mnt/", "")],
            &[("a", "1"), ("b", "2")],
        );
        for side in ["src:Fotos", "src:mnt"] {
            let result = f.create(&[side, "bak"], &SOURCE_TO_BACKUP);
            assert!(
                matches!(&result, Err(PlanError::SourceEmpty { side: s }) if s == side),
                "{result:?}"
            );
        }
        // A folder the backup does not have yet is fine.
        assert_eq!(
            f.planned(&["src:Photos", "bak:new"], &SOURCE_TO_BACKUP),
            ["+ copy 0:Photos/a -> 1:new/a"]
        );
    }

    #[test]
    fn copies_go_into_the_backups_spelling_of_a_folder() {
        let f = Fixture::pair(
            &[("Photos/a", "1"), ("Photos/new", "2"), ("Photos/T/to", "3")],
            &[("photos/a", "1"), ("photos/from", "3")],
        );
        let keys = KeyOptions {
            case_insensitive: true,
            ..KeyOptions::default()
        };
        let planned = || -> Vec<String> {
            let plan = f
                .create_with(
                    &["src", "bak"],
                    &SOURCE_TO_BACKUP,
                    PlanOptions::default(),
                    CompareOptions::default().keys(keys),
                )
                .unwrap();
            f.actions(plan).iter().map(shape).collect()
        };
        assert_eq!(
            planned(),
            [
                "+ move 1:photos/from -> 1:photos/T/to",
                "+ copy 0:Photos/new -> 1:photos/new",
            ]
        );
        // Two spellings, neither of them the source's: which one is meant is not clear.
        fs::create_dir_all(f.root("bak").join("PHOTOS")).unwrap();
        if fs::read_dir(f.root("bak")).unwrap().count() < 2 {
            return; // The filesystem ignores case.
        }
        f.scan("bak");
        assert_eq!(
            planned(),
            [
                "- problem 1:photos/from -> 1:Photos/T/to (collision)",
                "- problem 0:Photos/new -> 1:Photos/new (collision)",
            ]
        );
        fs::create_dir_all(f.root("bak").join("Photos")).unwrap();
        f.scan("bak");
        assert_eq!(
            planned(),
            [
                "+ move 1:photos/from -> 1:Photos/T/to",
                "+ copy 0:Photos/new -> 1:Photos/new",
            ]
        );
    }

    #[test]
    fn empty_files_are_not_matched_as_moves() {
        let f = Fixture::pair(&[("pkg/__init__.py", "")], &[("album/.nomedia", "")]);
        assert_eq!(
            f.planned_pair(),
            [
                "+ copy 0:pkg/__init__.py -> 1:pkg/__init__.py",
                "- quarantine 1:album/.nomedia",
            ]
        );
    }

    #[test]
    fn a_location_never_scanned_cannot_be_planned() {
        let f = Fixture::pair(&[("a", "1")], &[]);
        fs::create_dir(f.root("new")).unwrap();
        f.catalog
            .add_location(NewLocation::local("new", f.root("new")))
            .unwrap();
        for sides in [["src", "new"], ["new", "src"]] {
            let result = f.create(&sides, &SOURCE_TO_BACKUP);
            assert!(
                matches!(&result, Err(PlanError::NeverScanned { label }) if label == "new"),
                "{sides:?}: {result:?}"
            );
        }
        sql(
            &f.catalog,
            "UPDATE scans SET status = 'cancelled' WHERE location_id = 2",
        );
        let cancelled = f.create(&["src", "bak"], &SOURCE_TO_BACKUP);
        assert!(matches!(cancelled, Err(PlanError::NeverScanned { .. })));
    }

    #[test]
    fn an_unmounted_location_cannot_be_planned() {
        let f = Fixture::pair(&[("a", "1")], &[("b", "2")]);
        fs::remove_file(f.root("bak").join("b")).unwrap();
        sql(&f.catalog, "UPDATE locations SET fingerprint = NULL");
        let result = f.create(&["src", "bak"], &SOURCE_TO_BACKUP);
        assert!(matches!(result, Err(PlanError::LooksUnmounted { label, .. }) if label == "bak"));
    }

    #[test]
    fn locations_elsewhere_cannot_be_planned() {
        let f = Fixture::pair(&[("a", "1")], &[]);
        for table in [
            "INSERT INTO imported_locations VALUES (2, 0, '0.8.0', 0)",
            "DELETE FROM imported_locations; INSERT INTO adb_locations VALUES (2, 'PHONE1')",
        ] {
            sql(&f.catalog, table);
            let written = f.create(&["src", "bak"], &SOURCE_TO_BACKUP);
            assert!(
                matches!(&written, Err(PlanError::CannotWrite { label }) if label == "bak"),
                "{written:?}"
            );
            let read = f.create(&["bak", "src"], &SOURCE_TO_BACKUP);
            assert!(
                matches!(&read, Err(PlanError::CannotRead { label }) if label == "bak"),
                "{read:?}"
            );
        }
    }

    #[test]
    fn roles_that_make_no_sense_are_refused() {
        let f = Fixture::pair(&[("a", "1"), ("sub/b", "2")], &[]);
        f.location("nested", &[]);
        let inside = f.root("src").join("sub");
        f.catalog
            .add_location(NewLocation::local("inside", inside))
            .unwrap();
        f.scan("inside");
        let refused = |sides: &[&str], roles: &[Role]| {
            let result = f.create(sides, roles);
            assert!(
                matches!(result, Err(PlanError::Roles(_))),
                "{sides:?} {roles:?}: {result:?}"
            );
        };
        refused(&["src", "bak"], &[Role::Source]);
        refused(&["src", "bak"], &[Role::Source, Role::CompareOnly]);
        refused(&["src", "bak"], &[Role::Backup, Role::Backup]);
        refused(
            &["src", "nested", "bak"],
            &[Role::Source, Role::Source, Role::Backup],
        );
        // One side within another.
        refused(&["src", "src:sub"], &SOURCE_TO_BACKUP);
        refused(&["src", "inside"], &SOURCE_TO_BACKUP);
        refused(
            &["src", "bak", "bak:x"],
            &[Role::Source, Role::Backup, Role::Backup],
        );
        assert!(
            f.create(&["src:sub", "src:subway"], &SOURCE_TO_BACKUP)
                .is_ok()
        );
    }
}
