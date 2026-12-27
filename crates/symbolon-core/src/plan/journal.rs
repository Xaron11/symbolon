//! The journal of a plan being applied: its actions' statuses, each written to the disk before
//! the step it describes (ADR-0028).

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use super::{ActionStatus, FileState, PlanError, PlanId, PlanStatus};
use crate::catalog::{Catalog, LocationId, now_ms};
use crate::pathkey::RelPath;
use crate::source::EntryKind;

/// Ticked actions of the plan `?1` that are not finished.
const UNFINISHED: &str = "plan_id = ?1 AND ticked = 1 AND kind IN ('copy') \
     AND status IN ('planned', 'started', 'copied', 'displacing', 'publishing')";

/// An entry the catalog did not list yet, as of the location's last scan.
const ADD_ENTRY: &str = "\
INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns,
    hash_full, seen_scan_id)
SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, CASE WHEN hash_algo = ?9 THEN ?8 END,
    (SELECT coalesce(max(s.id), 0) FROM scans s WHERE s.location_id = locations.id)
FROM locations WHERE id = ?1";

#[derive(Debug)]
pub(crate) struct Journal {
    conn: Connection,
}

/// What is left to do on one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) side: usize,
    pub(crate) actions: u64,
    pub(crate) bytes: u64,
}

impl Journal {
    pub(crate) fn open(catalog: &Catalog) -> Result<Self, PlanError> {
        let conn = catalog.connect()?;
        // The usual NORMAL can lose the last commits when the power fails.
        conn.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self { conn })
    }

    /// The backups with unfinished ticked actions.
    pub(crate) fn pending(&self, plan: PlanId) -> Result<Vec<Pending>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT dst_side, count(*), sum(coalesce(src_size, 0)) FROM plan_actions
             WHERE {UNFINISHED} GROUP BY dst_side ORDER BY dst_side"
        ))?;
        let rows = stmt.query_map([plan.0], |row| {
            Ok(Pending {
                side: row.get(0)?,
                actions: row.get(1)?,
                bytes: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The other sides that the unfinished actions read from.
    pub(crate) fn sources(&self, plan: PlanId) -> Result<Vec<usize>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT src_side FROM plan_actions
             WHERE {UNFINISHED} AND src_side IS NOT NULL AND src_side != dst_side"
        ))?;
        let rows = stmt.query_map([plan.0], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Marks the plan as being applied and returns the name of its run. A plan that is continued
    /// keeps the name.
    pub(crate) fn begin(&self, plan: PlanId) -> Result<String, PlanError> {
        self.conn
            .query_row(
                "UPDATE plans SET status = 'applying', run_id = coalesce(run_id,
                     strftime('%Y%m%d-%H%M%S-', 'now') || lower(hex(randomblob(4))))
                 WHERE id = ?1 AND status IN ('draft', 'applying')
                 RETURNING run_id",
                [plan.0],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(PlanError::NotDraft(plan))
    }

    /// Marks the plan as applied if no ticked action is left.
    pub(crate) fn finish(&self, plan: PlanId) -> Result<(), PlanError> {
        self.conn.execute(
            &format!(
                "UPDATE plans SET status = ?2, finished_at = ?3
                 WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM plan_actions WHERE {UNFINISHED})"
            ),
            params![plan.0, PlanStatus::Applied.name(), now_ms()],
        )?;
        Ok(())
    }

    /// The action is about to write a temporary file called `temp`.
    pub(crate) fn started(&self, action: i64, temp: &str) -> Result<(), PlanError> {
        self.conn
            .prepare_cached("UPDATE plan_actions SET status = ?2, temp_name = ?3 WHERE id = ?1")?
            .execute(params![action, ActionStatus::Started.name(), temp])?;
        Ok(())
    }

    /// The temporary file is complete; it and the final file have the state `new`.
    pub(crate) fn copied(&self, action: i64, new: &FileState) -> Result<(), PlanError> {
        store_new(&self.conn, action, ActionStatus::Copied, new)
    }

    /// The next step of the action is `status`.
    pub(crate) fn step(&self, action: i64, status: ActionStatus) -> Result<(), PlanError> {
        self.conn
            .prepare_cached("UPDATE plan_actions SET status = ?2 WHERE id = ?1")?
            .execute(params![action, status.name()])?;
        Ok(())
    }

    /// The action ended with nothing changed: skipped, failed, or planned again.
    pub(crate) fn unchanged(
        &self,
        action: i64,
        status: ActionStatus,
        detail: Option<&str>,
    ) -> Result<(), PlanError> {
        self.conn
            .prepare_cached(
                "UPDATE plan_actions SET status = ?2, detail = ?3, temp_name = NULL,
                     new_size = NULL, new_mtime_ns = NULL, new_digest = NULL
                 WHERE id = ?1",
            )?
            .execute(params![action, status.name(), detail])?;
        Ok(())
    }

    /// The file at `path` was written: finishes the action and lists the file, with the folders
    /// above it, in the catalog.
    pub(crate) fn written(
        &mut self,
        action: i64,
        location: LocationId,
        path: &RelPath,
        new: &FileState,
    ) -> Result<(), PlanError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        store_new(&tx, action, ActionStatus::Done, new)?;
        for folder in path.ancestors() {
            add_entry(&tx, location, &folder, EntryKind::Dir, None)?;
        }
        add_entry(&tx, location, path, EntryKind::File, Some(new))?;
        tx.commit()?;
        Ok(())
    }
}

fn store_new(
    conn: &Connection,
    action: i64,
    status: ActionStatus,
    new: &FileState,
) -> Result<(), PlanError> {
    conn.prepare_cached(
        "UPDATE plan_actions
         SET status = ?2, detail = NULL, new_size = ?3, new_mtime_ns = ?4, new_digest = ?5
         WHERE id = ?1",
    )?
    .execute(params![
        action,
        status.name(),
        new.size,
        new.mtime_ns,
        new.digest.as_ref().map(crate::hash::Digest::as_bytes),
    ])?;
    Ok(())
}

/// Lists a folder if it is new, or a file in any case.
fn add_entry(
    conn: &Connection,
    location: LocationId,
    path: &RelPath,
    kind: EntryKind,
    state: Option<&FileState>,
) -> Result<(), PlanError> {
    let on_conflict = if state.is_some() {
        "DO UPDATE SET kind = excluded.kind, size = excluded.size, mtime_ns = excluded.mtime_ns,
             link_target = NULL, hash_partial = NULL, hash_full = excluded.hash_full"
    } else {
        "DO NOTHING"
    };
    let key = path.key();
    let digest = state.and_then(|s| s.digest.as_ref());
    conn.prepare_cached(&format!(
        "{ADD_ENTRY} ON CONFLICT (location_id, rel_path_raw) {on_conflict}"
    ))?
    .execute(params![
        location.get(),
        path.as_bytes(),
        key.as_str(),
        key.parent(),
        kind.name(),
        state.map_or(0, |s| s.size),
        state.and_then(|s| s.mtime_ns),
        digest.map(crate::hash::Digest::as_bytes),
        digest.map(|d| d.algo().name()),
    ])?;
    Ok(())
}
