//! Every released catalog schema version keeps a fixture in `tests/fixtures/schema/`; each must
//! still open (migrating forward) with its data intact. See `docs/schema.md`.

#![expect(clippy::unwrap_used, reason = "test helpers fail loudly by design")]

use std::path::{Path, PathBuf};
use std::sync::Barrier;

use rusqlite::Connection;
use symbolon_core::catalog::{Catalog, SCHEMA_VERSION};
use symbolon_core::hash::HashAlgo;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/schema")
}

fn fixture_versions() -> Vec<u32> {
    let mut versions: Vec<u32> = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_prefix('v')?
                .strip_suffix(".sqlite")?
                .parse()
                .ok()
        })
        .collect();
    versions.sort_unstable();
    versions
}

#[test]
fn current_schema_version_has_a_fixture() {
    assert!(
        fixture_versions().contains(&SCHEMA_VERSION),
        "add tests/fixtures/schema/v{SCHEMA_VERSION}.sqlite with `just schema-fixture`"
    );
}

#[test]
fn every_fixture_opens_and_keeps_its_data() {
    for version in fixture_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        std::fs::copy(fixtures_dir().join(format!("v{version}.sqlite")), &path).unwrap();

        let catalog = Catalog::open(&path).unwrap_or_else(|e| panic!("v{version}: {e}"));
        let location = catalog.location("fixture").unwrap();
        assert_eq!(location.hash_algo, HashAlgo::Blake3, "v{version}");

        let conn = Connection::open(&path).unwrap();
        let user_version: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(user_version, SCHEMA_VERSION, "v{version} was not migrated");
        let (entries, hashed): (i64, i64) = conn
            .query_row(
                "SELECT count(*), count(hash_full) FROM entries
                 WHERE location_id = ?1 AND kind != 'symlink'",
                [location.id.get()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((entries, hashed), (3, 1), "v{version} lost entries");
        if version >= 4 {
            let target: Vec<u8> = conn
                .query_row(
                    "SELECT link_target FROM entries WHERE rel_path_raw = x'6c6174657374'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(target, b"a.jpg", "v{version} lost a link target");
        }

        let plans: i64 = conn
            .query_row("SELECT count(*) FROM plan_actions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(plans, i64::from(version >= 5), "v{version} lost its plan");

        if version >= 6 {
            let folders: i64 = conn
                .query_row("SELECT count(*) FROM plan_folders", [], |r| r.get(0))
                .unwrap();
            assert_eq!(folders, 1, "v{version} lost a plan's folder");
        }

        if version >= 7 {
            let saved: (i64, i64, i64, i64) = conn
                .query_row(
                    "SELECT (SELECT count(*) FROM jobs), (SELECT count(*) FROM job_sides),
                            (SELECT count(*) FROM job_choices),
                            (SELECT count(*) FROM plans WHERE job_id = 1)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert_eq!(saved, (1, 2, 1, 1), "v{version} lost a saved comparison");
        }

        let backup = dir.path().join(format!("catalog.db.v{version}.bak"));
        assert_eq!(
            backup.exists(),
            version < SCHEMA_VERSION,
            "v{version} backup"
        );
    }
}

/// A copy of the newest fixture that still needs a migration, and its version.
fn old_catalog(dir: &Path) -> (PathBuf, u32) {
    let version = SCHEMA_VERSION - 1;
    let path = dir.join("catalog.db");
    std::fs::copy(fixtures_dir().join(format!("v{version}.sqlite")), &path).unwrap();
    (path, version)
}

fn user_version(path: &Path) -> u32 {
    Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn a_restored_backup_is_upgraded_again_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (path, version) = old_catalog(dir.path());
    Catalog::open(&path).unwrap();
    let backup = dir.path().join(format!("catalog.db.v{version}.bak"));
    let saved = std::fs::read(&backup).unwrap();

    for _ in 0..2 {
        std::fs::copy(&backup, &path).unwrap();
        let catalog = Catalog::open(&path).unwrap();
        catalog.location("fixture").unwrap();
        assert_eq!(user_version(&path), SCHEMA_VERSION);
    }

    assert_eq!(std::fs::read(&backup).unwrap(), saved);
    assert_eq!(
        file_names(dir.path()),
        [
            "catalog.db".to_owned(),
            format!("catalog.db.v{version}.2.bak"),
            format!("catalog.db.v{version}.3.bak"),
            format!("catalog.db.v{version}.bak"),
        ]
    );
}

#[test]
fn leftovers_of_an_interrupted_backup_do_not_block_the_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let (path, version) = old_catalog(dir.path());
    let partial = dir.path().join(format!("catalog.db.v{version}.bak"));
    std::fs::write(&partial, b"cut short").unwrap();
    std::fs::write(
        dir.path().join(format!("catalog.db.v{version}.bak.tmp")),
        b"cut short",
    )
    .unwrap();

    Catalog::open(&path).unwrap();

    assert_eq!(user_version(&path), SCHEMA_VERSION);
    assert_eq!(std::fs::read(&partial).unwrap(), b"cut short");
    let backup = dir.path().join(format!("catalog.db.v{version}.2.bak"));
    assert_eq!(user_version(&backup), version);
    assert_eq!(
        file_names(dir.path()),
        [
            "catalog.db".to_owned(),
            format!("catalog.db.v{version}.2.bak"),
            format!("catalog.db.v{version}.bak"),
        ]
    );
}

/// Opens `path` from several threads at once. Each has its own connection, which SQLite locks
/// against the others as if they were processes.
fn open_at_once(path: &Path) {
    let barrier = Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                barrier.wait();
                Catalog::open(path).unwrap();
            });
        }
    });
}

#[test]
fn an_old_catalog_opened_several_times_at_once_is_upgraded_once() {
    for _ in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let (path, version) = old_catalog(dir.path());
        open_at_once(&path);
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        let backup = format!("catalog.db.v{version}.bak");
        assert_eq!(user_version(&dir.path().join(&backup)), version);
        assert_eq!(file_names(dir.path()), ["catalog.db".to_owned(), backup]);
    }
}

#[test]
fn a_new_catalog_can_be_created_several_times_at_once() {
    for _ in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        open_at_once(&path);
        assert_eq!(user_version(&path), SCHEMA_VERSION);
        assert_eq!(file_names(dir.path()), ["catalog.db"]);
    }
}

/// Writes the fixture for the current schema version. Run once after adding a migration
/// (`just schema-fixture`); never regenerate a released version's fixture.
#[test]
#[ignore = "writes a new fixture file"]
fn write_fixture() {
    let path = fixtures_dir().join(format!("v{SCHEMA_VERSION}.sqlite"));
    assert!(!path.exists(), "{} already exists", path.display());
    Catalog::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "INSERT INTO locations (id, label, root_kind, root_raw, path_encoding, hash_algo, hash_policy, ignore_patterns, created_at)
             VALUES (1, 'fixture', 'local', CAST('/fixture/photos' AS BLOB), 'posix', 'blake3', 'eager', '*.tmp', 1795000000000);
         INSERT INTO scans (id, location_id, started_at, finished_at, status, files, dirs, symlinks, bytes, hashed_files, hashed_bytes)
             VALUES (1, 1, 1795000000000, 1795000001000, 'completed', 2, 1, 1, 2048, 1, 1024);
         INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns, hash_partial, hash_full, seen_scan_id)
             VALUES
             (1, CAST('2024' AS BLOB), '2024', '', 'dir', 0, 1795000000000000000, NULL, NULL, 1),
             (1, CAST('2024/a.jpg' AS BLOB), '2024/a.jpg', '2024', 'file', 1024, 1795000000000000000,
                 zeroblob(32), x'6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85', 1),
             (1, x'322f62ff2e6a7067', '2/b%FF.jpg', '2', 'file', 1024, 1795000000000000000, NULL, NULL, 1);
         INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns, seen_scan_id, link_target)
             VALUES (1, CAST('latest' AS BLOB), 'latest', '', 'symlink', 5, 1795000000000000000, 1, CAST('a.jpg' AS BLOB));
         INSERT INTO scan_warnings (scan_id, rel_path_raw, kind, message)
             VALUES (1, CAST('2024/locked' AS BLOB), 'permission', 'Permission denied (os error 13)');
         UPDATE locations SET marker = '00000000000000000000000000000001';
         INSERT INTO plans (id, created_at, status, hash_algo) VALUES (1, 1795000000000, 'draft', 'blake3');
         INSERT INTO plan_sides (plan_id, side_index, location_id, label, root_raw, path_encoding, subpath_raw, role)
             VALUES (1, 0, 1, 'fixture', CAST('/fixture/photos' AS BLOB), 'posix', x'', 'backup');
         INSERT INTO plan_actions (plan_id, seq, kind, ticked, dst_side, dst_path_raw, old_size)
             VALUES (1, 0, 'quarantine', 0, 0, CAST('2024/a.jpg' AS BLOB), 1024);
         INSERT INTO plan_folders (plan_id, side_index, path_raw) VALUES (1, 0, CAST('2024' AS BLOB));
         INSERT INTO jobs (id, name, created_at, new_files, changed, extra, permissions, nfc, case_insensitive, ignore_patterns, last_run_at, last_outcome)
             VALUES (1, 'images', 1795000000000, 'ticked', 'ticked', 'unticked', 0, 0, 0, '*.tmp', 1795000000000, 'planned');
         INSERT INTO job_sides (job_id, side_index, location_id, label, subpath, role)
             VALUES (1, 0, NULL, 'gone', '', 'source'), (1, 1, 1, 'fixture', '2024', 'backup');
         INSERT INTO job_choices (job_id, kind, dst_location_id, dst_path_raw, old_size, ticked)
             VALUES (1, 'quarantine', 1, CAST('2024/a.jpg' AS BLOB), 1024, 1);
         UPDATE plans SET job_id = 1;
         PRAGMA journal_mode = DELETE;
         VACUUM;",
    )
    .unwrap();
}
