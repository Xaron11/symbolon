# Catalog schema

The catalog is one SQLite database. Its schema is a public contract: the CLI, the app, `.symbolon` exports and third-party tools read it. This page describes the current version (**v7**) and the rules for changing it. The DDL lives in `crates/symbolon-core/src/catalog/schema.rs`.

## Versioning policy

- `PRAGMA user_version` holds the schema version (`SCHEMA_VERSION` in code). `PRAGMA application_id = 0x53594D42` (ASCII `SYMB`) identifies Symbolon files ([ADR-0005](adr/0005-export-format-and-import-conflicts.md)).
- Migrations are forward-only and numbered. The backup and all missing migrations run under one `BEGIN IMMEDIATE` transaction: an upgrade happens completely or not at all, and other processes opening the same old catalog wait for it and then go on.
- Before migrating an existing catalog, Symbolon writes a copy next to it: `<file>.v<old version>.bak` (`VACUUM INTO`). It is written as `<file>.v<old version>.bak.tmp` and renamed when complete. An existing backup is never overwritten: the next one is `<file>.v<old version>.2.bak`, then `.3.bak`.
- A build refuses a catalog with a newer `user_version` than it knows, and any SQLite file without Symbolon's `application_id`.
- Every released schema version has a fixture, `crates/symbolon-core/tests/fixtures/schema/vN.sqlite`. Tests open each fixture with the current code and check that its data survives migration. After adding a migration, run `just schema-fixture` once; never regenerate a released fixture.
- Never edit a released migration; fix forward with a new one.
- The database runs in WAL mode with `synchronous = NORMAL` and short write transactions, so `Query` reads committed data while `Scanner` writes.

## Conventions

- Tables are `STRICT`. Timestamps are milliseconds since the Unix epoch (`*_at`); file modification times are nanoseconds (`mtime_ns`).
- Paths are stored as raw bytes plus a matching key ([ADR-0004](adr/0004-raw-path-encoding.md)). Relative paths use `/` between components; the location root is the empty path.
- Digests are raw bytes. The algorithm is a property of the location, not of each digest: every digest of a location uses `locations.hash_algo`.
- Enumerations are lowercase text with a `CHECK` constraint.

## Tables (v7)

### `meta`

Key/value facts about the file: `kind` (`catalog` or `export`), `created_at`, `created_by` (app version), and `last_plan`, the highest number of a deleted plan, which no later plan gets. Exports add `exported_at`, `exported_by`, and the exported location's `label`, `hash_algo`, `path_encoding` and `fingerprint` (when known).

### `locations`

| Column            | Type    | Notes                                                                                                                                                                                                                                             |
| ----------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`              | INTEGER | Primary key.                                                                                                                                                                                                                                      |
| `label`           | TEXT    | Unique; 1–64 characters, no `:`, `/`, `\`, control characters or surrounding spaces. The location's identity.                                                                                                                                     |
| `root_kind`       | TEXT    | `local`. Imported locations have an `imported_locations` row, and phone locations an `adb_locations` row.                                                                                                                                         |
| `root_raw`        | BLOB    | Absolute root path in `path_encoding`.                                                                                                                                                                                                            |
| `path_encoding`   | TEXT    | `posix` or `wtf8`; applies to the root and all entry paths.                                                                                                                                                                                       |
| `fingerprint`     | TEXT    | Best-effort device identity: `fs:<filesystem UUID>:<path inside the filesystem>` ([ADR-0016](adr/0016-device-fingerprints.md)), or `adb:<ro.serialno>:<path>` for phones ([ADR-0017](adr/0017-android-over-adb.md)); NULL when none was detected. |
| `hash_algo`       | TEXT    | `blake3`, `xxh3` or `sha256`.                                                                                                                                                                                                                     |
| `hash_policy`     | TEXT    | `lazy` or `eager`.                                                                                                                                                                                                                                |
| `ignore_patterns` | TEXT    | `.gitignore`-style patterns, one per line.                                                                                                                                                                                                        |
| `created_at`      | INTEGER |                                                                                                                                                                                                                                                   |
| `marker`          | TEXT    | ID that `.symbolon/location.json` in the root should hold ([ADR-0028](adr/0028-safe-writes.md)); NULL until a plan is applied to the location. Never exported. Added in v5.                                                                       |

### `imported_locations` (v2)

Locations created by importing a `.symbolon` file ([ADR-0013](adr/0013-imported-locations.md)); their files are on another computer, so they are compared but never scanned. `location_id` (primary key, cascades on delete), `exported_at`, `exported_by` (app version that wrote the file), `imported_at`.

### `adb_locations` (v3)

Locations on Android phones ([ADR-0017](adr/0017-android-over-adb.md)). They have two columns: `location_id`, the primary key, which cascades on delete, and `serial`, the connection serial that `adb -s` takes. The path on the phone is in `locations.root_raw`, with `posix` encoding. Such a location is shown as `adb:<serial>:<path>`.

### `scans`

One row per scan of a location. `status` is `running`, `completed`, `cancelled`, `failed` or `interrupted` (a `running` scan found by a later scan, after a crash or unplug). Counters: `files`, `dirs`, `symlinks`, `bytes`, `hashed_files`, `hashed_bytes`, `reused_hashes`, `warnings`; `error` holds the reason for `failed`. Deleting a location deletes its scans.

### `entries`

One row per file, directory, symlink or other object of a location.

| Column         | Type    | Notes                                                                                                                                                                                                  |
| -------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`           | INTEGER | Primary key.                                                                                                                                                                                           |
| `location_id`  | INTEGER | References `locations`; cascades on delete.                                                                                                                                                            |
| `rel_path_raw` | BLOB    | Raw relative path; unique per location.                                                                                                                                                                |
| `path_key`     | TEXT    | Matching key of `rel_path_raw`.                                                                                                                                                                        |
| `parent_key`   | TEXT    | `path_key` of the parent directory (`''` at the root), for tree browsing.                                                                                                                              |
| `kind`         | TEXT    | `file`, `dir`, `symlink` or `other`.                                                                                                                                                                   |
| `size`         | INTEGER | Bytes; 0 for directories.                                                                                                                                                                              |
| `mtime_ns`     | INTEGER | Modification time; nullable when unavailable.                                                                                                                                                          |
| `hash_partial` | BLOB    | Partial digest (size + first and last 64 KiB); nullable. Pruning only.                                                                                                                                 |
| `hash_full`    | BLOB    | Full-content digest; nullable.                                                                                                                                                                         |
| `seen_scan_id` | INTEGER | Last scan that saw the entry.                                                                                                                                                                          |
| `flags`        | INTEGER | Reserved, 0.                                                                                                                                                                                           |
| `link_target`  | BLOB    | Symlink target as raw bytes in `path_encoding`, exactly as `readlink` returns it ([ADR-0019](adr/0019-directories-and-symlinks-in-comparisons.md)); NULL for other kinds or when unknown. Added in v4. |

The hash state shown to users is derived: `verified` when `hash_full` is set, `partial` when only `hash_partial` is, `unhashed` otherwise. Hashes are cleared whenever `kind`, `size`, `mtime_ns` or `link_target` change. Every scan rereads each symlink's `link_target`, because retargeting a link need not change its mtime. Entries not seen by a completed scan are deleted at its end.

Indexes: `(location_id, rel_path_raw)` unique, `(location_id, path_key)`, `(location_id, parent_key, path_key)`, `(size)` for files, `(hash_full)` and `(hash_partial)` where not null.

### `scan_warnings`

Per-entry problems found during a scan (permission denied, vanished, changed while hashing, I/O errors): `scan_id`, `rel_path_raw` (nullable for scan-wide warnings), `kind`, `message`.

### `plans` (v5)

One row per plan ([ADR-0028](adr/0028-safe-writes.md)): `created_at`, `status`, `run_id`, `finished_at` and `hash_algo`, the algorithm of the plan's digests. `status` is `draft`, `applying`, `applied`, `undoing`, `undone` or `discarded`; only a `draft` can be edited. `run_id` names the plan's folder in the quarantine of each backup and is NULL until the plan is applied. A discarded plan has no actions. `permissions` (v6) is 1 if copies get the permissions of the source file. `job_id` (v7) is the saved comparison that made the plan, NULL for other plans and once that comparison is deleted. `closed` (v7) is 1 if the plan was ended before it was finished. Exports contain no plans.

### `plan_sides` (v5)

The sides of a plan, in the order of the comparison it was made from. The primary key is `plan_id` and `side_index`. `role` is `source`, `backup` or `compare`. `label`, `root_raw`, `path_encoding` and `subpath_raw` are copies, so a plan stays readable after its location is removed, which sets `location_id` to NULL.

### `plan_actions` (v5)

One row per change, in the order of `seq`. These rows are also the journal: each `status` is written before the step it describes.

| Columns                                                              | Notes                                                                                                                   |
| -------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `plan_id`, `seq`                                                     | Unique together; cascades on delete.                                                                                    |
| `kind`                                                               | `mkdir`, `copy`, `replace`, `move`, `quarantine` or `problem`.                                                          |
| `ticked`                                                             | Whether applying the plan includes the action. Always 0 for `problem`.                                                  |
| `proposed`                                                           | The tick the planner chose (v7); NULL if it was not kept.                                                               |
| `note`                                                               | Why it is unticked, or what the problem is; NULL otherwise.                                                             |
| `src_side`, `src_path_raw`, `src_size`, `src_mtime_ns`, `src_digest` | The file to copy, as the catalog knew it. For `move`, the file's current path in the backup. NULL when nothing is read. |
| `dst_side`, `dst_path_raw`                                           | The path in the backup that changes.                                                                                    |
| `old_size`, `old_mtime_ns`, `old_digest`                             | The file at that path when the plan was made; NULL when there was none.                                                 |
| `status`                                                             | `planned`, `started`, `copied`, `displacing`, `publishing`, `done`, `skipped`, `failed` or `undone`.                    |
| `temp_name`                                                          | Name of the temporary file, while there may be one.                                                                     |
| `new_size`, `new_mtime_ns`, `new_digest`                             | The file that applying the action left there.                                                                           |
| `detail`                                                             | Why the action was skipped or failed.                                                                                   |

Paths are relative to the location's root, not to the side's `subpath_raw`. Indexes: `(plan_id, status)`, `(dst_path_raw)`.

### `plan_folders` (v6)

Folders that applying a plan created in a backup: `plan_id`, `side_index` and `path_raw`, relative to the location's root; together they are the primary key. Undoing the plan removes the empty ones and deletes every row it dealt with.

### `jobs` (v7)

One row per saved comparison ([ADR-0029](adr/0029-saved-comparisons.md)): `name` (unique), `created_at` and its settings. `new_files`, `changed` and `extra` say what a plan does with each group of differences: `ticked`, `unticked` or `omit`. `permissions`, `nfc` and `case_insensitive` are 0 or 1. `fast_ms` is the tolerance of the fast mode, NULL when it is off, and `ignore_patterns` has one pattern per line. `last_run_at`, `last_outcome` (`planned`, `up_to_date`, `compared`, `stopped`, `interrupted` or `failed`) and `last_detail` describe the last run. Exports contain no saved comparisons.

### `job_sides` (v7)

The sides of a saved comparison, in order. The primary key is `job_id` and `side_index`. `role` is `source`, `backup`, `compare` or `sync`, and `subpath` is a path key. `label` stays readable after the location is removed, which sets `location_id` to NULL.

### `job_choices` (v7)

Ticks that the user changed in a plan of a saved comparison. They apply to the same change in its next plan: `kind`, the source file (`src_location_id`, `src_path_raw`, `src_size`, `src_mtime_ns`), the path in the backup (`dst_location_id`, `dst_path_raw`) and the file that was there (`old_size`, `old_mtime_ns`). `ticked` is the choice. Index: `(job_id, dst_location_id, dst_path_raw)`.

## `.symbolon` export files

An export is a database with the same schema, `meta.kind = 'export'` and exactly one location: its newest completed scan and its entries, all marked as seen by that scan. It uses `journal_mode = DELETE`, so it is one self-contained file. `Catalog::export` writes it and `Catalog::import` reads it; the conflict rules are in [ADR-0005](adr/0005-export-format-and-import-conflicts.md) and [ADR-0013](adr/0013-imported-locations.md). Exports contain full paths and hashes of private files: treat them as sensitive.

An export comes from another catalog, so `Catalog::import` does not trust it. It opens the file read-only, with SQLite's defensive mode on and the schema untrusted. The header's `hash_algo` and `path_encoding` must match the location row. Every entry is checked before anything is written:

- `rel_path_raw` must be a valid relative path in its encoding. For `wtf8`, this also means no `\` or `:`, which on Windows would be a separator, a drive or a stream.
- `path_key` and `parent_key` must be the keys derived from it.
- Each digest must have its algorithm's length.
- `link_target` may be set only on `symlink` entries, is not empty, holds at most 4,096 bytes and no NUL, and must be valid in its encoding. Exports from schema v3 have no `link_target` and import with unknown targets.

A file that fails a check is refused with `TransferError::InvalidEntry`.
