//! Property tests of plans on generated trees (ADR-0028): what a plan may write to.

#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use rusqlite::{Connection, params};
use symbolon_core::catalog::{Catalog, NewLocation};
use symbolon_core::compare::{CompareOptions, Comparison, Side};
use symbolon_core::hash::{Digest, HashAlgo, hash_bytes};
use symbolon_core::pathkey::{KeyOptions, RelPath};
use symbolon_core::plan::{ActionFilter, ActionKind, PlanError, PlanOptions, Plans, Role};
use symbolon_core::query::Page;

/// Chosen to collide: case variants, moves, names that are a file in one tree and a folder in
/// another, and names Symbolon reserves.
const PATHS: [&str; 11] = [
    "a",
    "A",
    "d",
    "d/a",
    "d/A",
    "d/b",
    "e/a",
    "e/f/a",
    "E/b",
    ".symbolon/x",
    "e/.symbolon-tmp-1",
];
const CONTENTS: [&str; 3] = ["p", "q", "rr"];

/// Files by path; `None` is an empty directory.
type Tree = BTreeMap<&'static str, Option<&'static str>>;

fn tree() -> impl Strategy<Value = Tree> {
    let content = prop::option::weighted(0.85, prop::sample::select(&CONTENTS[..]));
    prop::collection::btree_map(prop::sample::select(&PATHS[..]), content, 0..7).prop_map(|tree| {
        // A path cannot be a file and a folder in one tree.
        let folders: BTreeSet<String> = tree.keys().flat_map(|path| parents(path)).collect();
        tree.into_iter()
            .filter(|(path, _)| !folders.contains(*path))
            .collect()
    })
}

fn parents(path: &str) -> Vec<String> {
    path.match_indices('/')
        .map(|(i, _)| path[..i].to_owned())
        .collect()
}

/// Writes the trees straight into a catalog, all below the folder `sub`.
fn catalog(trees: &[Tree]) -> (tempfile::TempDir, Catalog) {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(dir.path().join("catalog.db")).unwrap();
    let mut conn = Connection::open(catalog.path()).unwrap();
    for (index, tree) in trees.iter().enumerate() {
        let root = dir.path().join(format!("s{index}"));
        // An empty root would look unmounted.
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let location = catalog
            .add_location(NewLocation::local(format!("s{index}"), root))
            .unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO scans (location_id, started_at, status) VALUES (?1, 0, 'completed')",
            [location.id.get()],
        )
        .unwrap();
        let folders = tree
            .keys()
            .flat_map(|path| parents(path))
            .map(|f| (f, None));
        let entries: BTreeMap<String, Option<&str>> = tree
            .iter()
            .map(|(path, content)| ((*path).to_owned(), *content))
            .chain(folders)
            .collect();
        for (path, content) in entries {
            let rel = RelPath::from_path(format!("sub/{path}").as_ref()).unwrap();
            let digest = content.map(|c| hash_bytes(HashAlgo::Blake3, c.as_bytes()));
            tx.execute(
                "INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size,
                     mtime_ns, hash_full, seen_scan_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1000, ?7, 1)",
                params![
                    location.id.get(),
                    rel.as_bytes(),
                    rel.key().as_str(),
                    rel.key().parent(),
                    if content.is_some() { "file" } else { "dir" },
                    content.map_or(0, str::len),
                    digest.as_ref().map(Digest::as_bytes),
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    (dir, catalog)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn no_two_actions_write_to_one_path(
        trees in prop::collection::vec(tree(), 3),
        case_insensitive: bool,
    ) {
        let (_dir, catalog) = catalog(&trees);
        // The source's `sub` maps onto the first backup's `sub` and the second one's root.
        let sides: Vec<Side> = ["s0:sub", "s1:sub", "s2"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let keys = KeyOptions { case_insensitive, ..KeyOptions::default() };
        let cmp = Comparison::new(&catalog, &sides, CompareOptions::default().keys(keys)).unwrap();
        let plans = Plans::open(&catalog).unwrap();
        let roles = [Role::Source, Role::Backup, Role::Backup];
        let plan = match plans.create(&cmp, &roles, PlanOptions::default()) {
            Err(PlanError::SourceEmpty { .. }) if trees[0].is_empty() => return Ok(()),
            Err(PlanError::NothingToPlan) => return Ok(()),
            plan => plan.unwrap(),
        };
        let actions = plans
            .actions(plan, &ActionFilter::default(), &Page::first(1000))
            .unwrap()
            .items;

        // Folders the backups have, as they are spelled there.
        let prefixes = ["", "", "sub/"];
        let folders: Vec<BTreeSet<String>> = trees
            .iter()
            .zip(prefixes)
            .map(|(tree, prefix)| {
                let empty = tree.iter().filter(|(_, c)| c.is_none()).map(|(p, _)| (*p).to_owned());
                let held = tree.keys().flat_map(|path| parents(path));
                empty.chain(held).map(|path| format!("{prefix}{path}")).collect()
            })
            .collect();
        let mut touched = BTreeSet::new();
        for action in actions.iter().filter(|a| a.kind != ActionKind::Problem) {
            let target = &action.target;
            let key = target.path.key();
            prop_assert!(target.side == 1 || target.side == 2, "{action:?}");
            prop_assert!(target.side == 2 || key.as_str().starts_with("sub/"), "{action:?}");
            prop_assert!(!key.as_str().contains(".symbolon-tmp-"), "{action:?}");
            prop_assert!(!key.as_str().starts_with(".symbolon"), "{action:?}");
            prop_assert!(touched.insert((target.side, key.clone())), "twice: {action:?}");
            let path = key.as_str().strip_prefix("sub/").filter(|_| target.side == 1);
            let path = path.unwrap_or(key.as_str());
            for parent in parents(path) {
                let existing = &folders[target.side];
                let lookalike = existing.iter().any(|f| f.eq_ignore_ascii_case(&parent));
                prop_assert!(
                    !case_insensitive || !lookalike || existing.contains(&parent),
                    "second spelling of a folder: {action:?}"
                );
            }
            if action.kind == ActionKind::Move {
                let from = action.source.as_ref().unwrap();
                prop_assert_eq!(from.side, target.side);
                prop_assert!(touched.insert((from.side, from.path.key())), "twice: {:?}", action);
            }
        }
    }
}
