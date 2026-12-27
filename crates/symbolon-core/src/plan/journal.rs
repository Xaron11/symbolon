//! The journal of a plan being applied: its actions' statuses, each written to the disk before
//! the step it describes (ADR-0028).

use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use super::{ActionStatus, FileState, PlanError, PlanId, PlanStatus};
use crate::catalog::{Catalog, LocationId, now_ms};
use crate::pathkey::RelPath;
use crate::source::EntryKind;

/// Ticked actions of the plan `?1` that are not finished.
const UNFINISHED: &str = "plan_id = ?1 AND ticked = 1 \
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

    /// Plans that are being applied or undone, newest first.
    pub(crate) fn unfinished(&self) -> Result<Vec<PlanId>, PlanError> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM plans WHERE status IN ('applying', 'undoing') ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get(0).map(PlanId))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The backups with unfinished ticked actions.
    pub(crate) fn pending(&self, plan: PlanId) -> Result<Vec<Pending>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT dst_side, count(*), 
                 sum(CASE WHEN kind IN ('copy', 'replace') THEN src_size ELSE 0 END)
             FROM plan_actions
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

    /// Finishes the action and brings the catalog's list of the location's files up to date.
    pub(crate) fn done(
        &mut self,
        action: i64,
        location: LocationId,
        effect: &Effect<'_>,
    ) -> Result<(), PlanError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((_, new)) = effect.written {
            store_new(&tx, action, ActionStatus::Done, new)?;
        } else {
            tx.execute(
                "UPDATE plan_actions SET status = ?2, detail = NULL WHERE id = ?1",
                params![action, ActionStatus::Done.name()],
            )?;
        }
        if let Some(path) = effect.removed {
            tx.execute(
                "DELETE FROM entries WHERE location_id = ?1 AND rel_path_raw = ?2",
                params![location.get(), path.as_bytes()],
            )?;
        }
        let folders = effect
            .written
            .map(|(path, _)| path)
            .into_iter()
            .chain(effect.folder);
        for folder in folders
            .flat_map(RelPath::ancestors)
            .chain(effect.folder.cloned())
        {
            add_entry(&tx, location, &folder, EntryKind::Dir, None)?;
        }
        if let Some((path, new)) = effect.written {
            add_entry(&tx, location, path, EntryKind::File, Some(new))?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// What a finished action changed in the backup.
#[derive(Debug, Default)]
pub(crate) struct Effect<'a> {
    /// A file that is no longer at this path.
    pub(crate) removed: Option<&'a RelPath>,
    /// A file that is at this path now.
    pub(crate) written: Option<(&'a RelPath, &'a FileState)>,
    /// A folder that exists now.
    pub(crate) folder: Option<&'a RelPath>,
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
