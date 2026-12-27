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
}

#[test]
fn ticking_changes_only_the_selection() {
    let s = stored();
    let under = |kind, prefix: &str| Selection::Under {
        kind,
        prefix: prefix.to_owned(),
    };
    // `trip-2` and `trip/` differ only after the folder's name.
    let changed = s.plans.tick(PLAN, &under(None, "backup/trip"), false);
    assert_eq!(changed.unwrap(), 1);
    assert_eq!(s.ticked(), [1, 3]);
    let removed = under(Some(ActionKind::Quarantine), "backup/trip");
    assert_eq!(s.plans.tick(PLAN, &removed, true).unwrap(), 1);
    assert_eq!(s.ticked(), [1, 3, 4]);
    let copies = Selection::Kind(ActionKind::Copy);
    assert_eq!(s.plans.tick(PLAN, &copies, false).unwrap(), 2);
    assert_eq!(s.ticked(), [4]);
    let single = Selection::Actions(vec![3, 99]);
    assert_eq!(s.plans.tick(PLAN, &single, true).unwrap(), 1);
    assert_eq!(s.ticked(), [3, 4]);
    assert_eq!(s.plans.tick(PLAN, &under(None, ""), false).unwrap(), 2);
    assert_eq!(s.ticked(), Vec::<i64>::new());
}

#[test]
fn problems_cannot_be_ticked() {
    let s = stored();
    assert_eq!(s.plans.tick(PLAN, &Selection::All, true).unwrap(), 1);
    let one = Selection::Actions(vec![5]);
    assert_eq!(s.plans.tick(PLAN, &one, true).unwrap(), 0);
    assert_eq!(s.ticked(), [1, 2, 3, 4]);
}

#[test]
fn an_applied_plan_cannot_be_edited() {
    let s = stored();
    sql(&s.catalog, "UPDATE plans SET status = 'applied'");
    let ticked = s.plans.tick(PLAN, &Selection::All, false);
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
