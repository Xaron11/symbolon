//! Forward-only schema migrations. Migration `n` (1-based) upgrades `user_version` `n - 1` to `n`.
//!
//! Never edit a released migration; add a new one and a fixture (`docs/schema.md`).

pub(crate) const MIGRATIONS: &[&str] = &[V1, V2, V3, V4, V5, V6];

/// Schema version this build creates and understands.
#[expect(
    clippy::cast_possible_truncation,
    reason = "there will never be 2^32 migrations"
)]
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

const V1: &str = r"
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE locations (
    id INTEGER PRIMARY KEY,
    label TEXT NOT NULL UNIQUE,
    root_kind TEXT NOT NULL CHECK (root_kind IN ('local')),
    root_raw BLOB NOT NULL,
    path_encoding TEXT NOT NULL CHECK (path_encoding IN ('posix', 'wtf8')),
    fingerprint TEXT,
    hash_algo TEXT NOT NULL CHECK (hash_algo IN ('blake3', 'xxh3', 'sha256')),
    hash_policy TEXT NOT NULL CHECK (hash_policy IN ('lazy', 'eager')),
    ignore_patterns TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE scans (
    id INTEGER PRIMARY KEY,
    location_id INTEGER NOT NULL REFERENCES locations (id) ON DELETE CASCADE,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    status TEXT NOT NULL
        CHECK (status IN ('running', 'completed', 'cancelled', 'failed', 'interrupted')),
    files INTEGER NOT NULL DEFAULT 0,
    dirs INTEGER NOT NULL DEFAULT 0,
    symlinks INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    hashed_files INTEGER NOT NULL DEFAULT 0,
    hashed_bytes INTEGER NOT NULL DEFAULT 0,
    reused_hashes INTEGER NOT NULL DEFAULT 0,
    warnings INTEGER NOT NULL DEFAULT 0,
    error TEXT
) STRICT;

CREATE INDEX scans_location ON scans (location_id, id);

CREATE TABLE entries (
    id INTEGER PRIMARY KEY,
    location_id INTEGER NOT NULL REFERENCES locations (id) ON DELETE CASCADE,
    rel_path_raw BLOB NOT NULL,
    path_key TEXT NOT NULL,
    parent_key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'dir', 'symlink', 'other')),
    size INTEGER NOT NULL,
    mtime_ns INTEGER,
    hash_partial BLOB,
    hash_full BLOB,
    seen_scan_id INTEGER NOT NULL,
    flags INTEGER NOT NULL DEFAULT 0,
    UNIQUE (location_id, rel_path_raw)
) STRICT;

CREATE INDEX entries_key ON entries (location_id, path_key);
CREATE INDEX entries_parent ON entries (location_id, parent_key, path_key);
CREATE INDEX entries_size ON entries (size) WHERE kind = 'file';
CREATE INDEX entries_hash_full ON entries (hash_full) WHERE hash_full IS NOT NULL;
CREATE INDEX entries_hash_partial ON entries (hash_partial) WHERE hash_partial IS NOT NULL;

CREATE TABLE scan_warnings (
    id INTEGER PRIMARY KEY,
    scan_id INTEGER NOT NULL REFERENCES scans (id) ON DELETE CASCADE,
    rel_path_raw BLOB,
    kind TEXT NOT NULL,
    message TEXT NOT NULL
) STRICT;

CREATE INDEX scan_warnings_scan ON scan_warnings (scan_id);
";

/// Locations imported from `.symbolon` files (ADR-0013): their files are on another computer.
const V2: &str = r"
CREATE TABLE imported_locations (
    location_id INTEGER PRIMARY KEY REFERENCES locations (id) ON DELETE CASCADE,
    exported_at INTEGER NOT NULL,
    exported_by TEXT NOT NULL,
    imported_at INTEGER NOT NULL
) STRICT;
";

/// Locations on Android phones (ADR-0017): reached through `adb` by the device serial, with
/// the path on the phone in `locations.root_raw`.
const V3: &str = r"
CREATE TABLE adb_locations (
    location_id INTEGER PRIMARY KEY REFERENCES locations (id) ON DELETE CASCADE,
    serial TEXT NOT NULL
) STRICT;
";

/// Symlink targets (ADR-0019): raw bytes in the location's `path_encoding`, exactly as
/// `readlink` returns them. NULL for other kinds and for targets not read yet.
const V4: &str = r"
ALTER TABLE entries ADD COLUMN link_target BLOB;
";

/// Plans and their actions, which are also the journal of applying them (ADR-0028). Plans outlive
/// their locations, so sides keep a copy of what identifies them. `marker` is the location ID
/// that a location's root is expected to hold.
const V5: &str = r"
ALTER TABLE locations ADD COLUMN marker TEXT;

CREATE TABLE plans (
    id INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    status TEXT NOT NULL
        CHECK (status IN ('draft', 'applying', 'applied', 'undoing', 'undone', 'discarded')),
    run_id TEXT,
    finished_at INTEGER,
    hash_algo TEXT NOT NULL CHECK (hash_algo IN ('blake3', 'xxh3', 'sha256'))
) STRICT;

CREATE TABLE plan_sides (
    plan_id INTEGER NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    side_index INTEGER NOT NULL,
    location_id INTEGER REFERENCES locations (id) ON DELETE SET NULL,
    label TEXT NOT NULL,
    root_raw BLOB NOT NULL,
    path_encoding TEXT NOT NULL CHECK (path_encoding IN ('posix', 'wtf8')),
    subpath_raw BLOB NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('source', 'backup', 'compare')),
    PRIMARY KEY (plan_id, side_index)
) STRICT;

CREATE TABLE plan_actions (
    id INTEGER PRIMARY KEY,
    plan_id INTEGER NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('mkdir', 'copy', 'replace', 'move', 'quarantine', 'problem')),
    ticked INTEGER NOT NULL CHECK (ticked IN (0, 1)),
    note TEXT,
    src_side INTEGER,
    src_path_raw BLOB,
    src_size INTEGER,
    src_mtime_ns INTEGER,
    src_digest BLOB,
    dst_side INTEGER NOT NULL,
    dst_path_raw BLOB NOT NULL,
    old_size INTEGER,
    old_mtime_ns INTEGER,
    old_digest BLOB,
    status TEXT NOT NULL DEFAULT 'planned'
        CHECK (status IN ('planned', 'started', 'copied', 'displacing', 'publishing', 'done',
            'skipped', 'failed', 'undone')),
    temp_name TEXT,
    new_size INTEGER,
    new_mtime_ns INTEGER,
    new_digest BLOB,
    detail TEXT,
    UNIQUE (plan_id, seq),
    CHECK (kind != 'problem' OR ticked = 0)
) STRICT;

CREATE INDEX plan_actions_status ON plan_actions (plan_id, status);
CREATE INDEX plan_actions_target ON plan_actions (dst_path_raw);
";

const V6: &str = r"
ALTER TABLE plans ADD COLUMN permissions INTEGER NOT NULL DEFAULT 0 CHECK (permissions IN (0, 1));

CREATE TABLE plan_folders (
    plan_id INTEGER NOT NULL REFERENCES plans (id) ON DELETE CASCADE,
    side_index INTEGER NOT NULL,
    path_raw BLOB NOT NULL,
    PRIMARY KEY (plan_id, side_index, path_raw)
) STRICT, WITHOUT ROWID;
";
