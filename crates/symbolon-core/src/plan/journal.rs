//! The journal of a plan being applied: its actions' statuses, each written to the disk before
//! the step it describes (ADR-0028).

use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::{
    ActionStatus, ActionTotals, FileRef, FileState, PlanError, PlanId, PlanStatus, PlanTotals,
};
use crate::catalog::{Catalog, LocationId, now_ms};
use crate::hash::Digest;
use crate::pathkey::{PathEncoding, RelPath};
use crate::source::EntryKind;

/// Whether the side in column `$side` of a row in `$table` is a backup that is still in the
/// catalog. Nothing can be done for others.
macro_rules! reachable {
    ($table:literal, $side:literal) => {
        concat!(
            $side,
            " IN (SELECT s.side_index FROM plan_sides s WHERE s.plan_id = ",
            $table,
            ".plan_id AND s.location_id IS NOT NULL)"
        )
    };
}

/// Ticked actions of a plan that are not finished.
const UNFINISHED: &str = concat!(
    "ticked = 1 AND status IN ('planned', 'started', 'copied', 'displacing', 'publishing') AND ",
    reachable!("plan_actions", "dst_side")
);

/// An entry the catalog did not list yet, as of the location's last scan.
const ADD_ENTRY: &str = "\
INSERT INTO entries (location_id, rel_path_raw, path_key, parent_key, kind, size, mtime_ns,
    hash_full, seen_scan_id)
SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, CASE WHEN hash_algo = ?9 THEN ?8 END,
    (SELECT coalesce(max(s.id), 0) FROM scans s WHERE s.location_id = locations.id)
FROM locations WHERE id = ?1";

/// Actions of a plan that undoing it still has to look at.
pub(super) const UNDOABLE: &str = concat!(
    "status IN ('done', 'started', 'copied', 'displacing', 'publishing') AND ",
    reachable!("plan_actions", "dst_side")
);

/// Folders that the plan created and that undoing it has not looked at yet.
const FOLDERS: &str = reachable!("plan_folders", "plan_folders.side_index");

/// Whether a plan is being carried out or taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Apply,
    Undo,
}

impl Mode {
    /// Condition for the actions that are left.
    const fn left(self) -> &'static str {
        match self {
            Self::Apply => UNFINISHED,
            Self::Undo => UNDOABLE,
        }
    }

    /// Condition for the created folders that are left.
    const fn folders_left(self) -> &'static str {
        match self {
            Self::Apply => "0",
            Self::Undo => FOLDERS,
        }
    }
}

/// Why the actions of a closed plan were skipped.
pub(crate) const CLOSED: &str = "the plan was closed";

/// End of the name of the run that holds what undoing a plan removed.
pub(crate) const UNDO_SUFFIX: &str = "-undo";

/// See [`Journal::stamp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp([u8; 32]);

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

    /// Plans that are being applied or undone and were not closed, newest first.
    pub(crate) fn unfinished(&self) -> Result<Vec<PlanId>, PlanError> {
        self.finish()?;
        let mut stmt = self.conn.prepare(
            "SELECT id FROM plans WHERE status IN ('applying', 'undoing') AND NOT closed
             ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get(0).map(PlanId))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The backups with actions or, when undoing, folders left.
    pub(crate) fn pending(&self, plan: PlanId, mode: Mode) -> Result<Vec<Pending>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT side, sum(actions), sum(bytes) FROM (
                 SELECT dst_side AS side, 1 AS actions,
                     CASE WHEN kind IN ('copy', 'replace') THEN src_size ELSE 0 END AS bytes
                 FROM plan_actions WHERE plan_id = ?1 AND {}
                 UNION ALL
                 SELECT side_index, 0, 0 FROM plan_folders WHERE plan_id = ?1 AND {})
             GROUP BY side ORDER BY side",
            mode.left(),
            mode.folders_left()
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

    /// What is left to do, by backup and kind.
    pub(crate) fn left(&self, plan: PlanId, mode: Mode) -> Result<Vec<PlanTotals>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT dst_side, kind, count(*), sum(coalesce(src_size, old_size, 0))
             FROM plan_actions WHERE plan_id = ?1 AND {}
             GROUP BY dst_side, kind ORDER BY dst_side, min(seq)",
            mode.left()
        ))?;
        let rows = stmt.query_map([plan.0], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })?;
        rows.map(|row| {
            let (side, kind, actions, bytes) = row?;
            Ok(PlanTotals {
                side,
                kind: kind.parse()?,
                totals: ActionTotals {
                    actions,
                    bytes,
                    ticked: actions,
                    ticked_bytes: bytes,
                    ..ActionTotals::default()
                },
            })
        })
        .collect()
    }

    /// Identifies which actions are left to apply.
    pub(crate) fn stamp(&self, plan: PlanId) -> Result<Stamp, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id FROM plan_actions WHERE plan_id = ?1 AND {UNFINISHED} ORDER BY id"
        ))?;
        let mut rows = stmt.query([plan.0])?;
        let mut hasher = blake3::Hasher::new();
        while let Some(row) = rows.next()? {
            hasher.update(&row.get::<_, i64>(0)?.to_le_bytes());
        }
        Ok(Stamp(*hasher.finalize().as_bytes()))
    }

    /// The other sides that the unfinished actions read from.
    pub(crate) fn sources(&self, plan: PlanId) -> Result<Vec<usize>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT src_side FROM plan_actions
             WHERE plan_id = ?1 AND {UNFINISHED} AND src_side IS NOT NULL AND src_side != dst_side"
        ))?;
        let rows = stmt.query_map([plan.0], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Marks the plan as being applied or undone and returns the name of its run, which stays the
    /// same from the first start on. `None` if `agreed` is given and other actions are left by now;
    /// once the plan has begun, they can no longer be changed.
    pub(crate) fn begin(
        &self,
        plan: PlanId,
        mode: Mode,
        agreed: Option<&Stamp>,
    ) -> Result<Option<String>, PlanError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(agreed) = agreed
            && self.stamp(plan)? != *agreed
        {
            return Ok(None);
        }
        let update = match mode {
            Mode::Apply => {
                "UPDATE plans SET status = 'applying', run_id = coalesce(run_id,
                     strftime('%Y%m%d-%H%M%S-', 'now') || lower(hex(randomblob(4))))
                 WHERE id = ?1 AND status IN ('draft', 'applying')
                 RETURNING run_id"
            }
            Mode::Undo => {
                "UPDATE plans SET status = 'undoing'
                 WHERE id = ?1 AND status IN ('applying', 'applied', 'undoing')
                 RETURNING run_id"
            }
        };
        let run = tx
            .query_row(update, [plan.0], |row| row.get(0))
            .optional()?
            .ok_or(PlanError::NotDraft(plan))?;
        tx.commit()?;
        Ok(Some(run))
    }

    /// Marks plans as applied or undone when nothing is left to do, including those whose run died
    /// just before that. A run that is still going has something left.
    pub(crate) fn finish(&self) -> Result<(), PlanError> {
        for (mode, from, to) in [
            (Mode::Apply, PlanStatus::Applying, PlanStatus::Applied),
            (Mode::Undo, PlanStatus::Undoing, PlanStatus::Undone),
        ] {
            self.conn.execute(
                &format!(
                    "UPDATE plans SET status = ?2, finished_at = ?3
                     WHERE status = ?1 AND NOT EXISTS (
                         SELECT 1 FROM plan_actions WHERE plan_id = plans.id AND {})
                       AND NOT EXISTS (
                         SELECT 1 FROM plan_folders WHERE plan_id = plans.id AND {})",
                    mode.left(),
                    mode.folders_left()
                ),
                params![from.name(), to.name(), now_ms()],
            )?;
        }
        Ok(())
    }

    /// Gives up on finishing the plan. What was not started is skipped; an action that is halfway
    /// keeps its status, as its files are on a drive that may not be here.
    pub(crate) fn close(&self, plan: PlanId) -> Result<(), PlanError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE plan_actions SET status = 'skipped', detail = ?2
             WHERE plan_id = ?1 AND ticked = 1 AND status = 'planned'
               AND (SELECT status FROM plans WHERE id = ?1) = 'applying'",
            params![plan.0, CLOSED],
        )?;
        tx.execute("UPDATE plans SET closed = 1 WHERE id = ?1", [plan.0])?;
        tx.commit()?;
        self.finish()
    }

    /// Closed plans that left an action halfway in `location`, with the side that it is.
    pub(crate) fn closed_halfway(
        &self,
        location: LocationId,
    ) -> Result<Vec<(PlanId, usize)>, PlanError> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id, s.side_index FROM plans p JOIN plan_sides s ON s.plan_id = p.id
             WHERE p.closed AND p.status IN ('applying', 'undoing') AND s.location_id = ?1
               AND EXISTS (SELECT 1 FROM plan_actions a
                   WHERE a.plan_id = p.id AND a.dst_side = s.side_index
                     AND a.status IN ('started', 'copied', 'displacing', 'publishing'))
             ORDER BY p.id",
        )?;
        let rows = stmt.query_map([location.get()], |row| {
            Ok((PlanId(row.get(0)?), row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The plan created these folders on the backup `side`.
    pub(crate) fn created(
        &self,
        plan: PlanId,
        side: usize,
        folders: &[RelPath],
    ) -> Result<(), PlanError> {
        for folder in folders {
            self.conn
                .prepare_cached("INSERT OR IGNORE INTO plan_folders VALUES (?1, ?2, ?3)")?
                .execute(params![plan.0, side, folder.as_bytes()])?;
        }
        Ok(())
    }

    /// The folders that the plan created on the backup `side`, the innermost first. There are none
    /// while actions are left to undo, which may still have files in them.
    pub(crate) fn folders(
        &self,
        plan: PlanId,
        side: usize,
        encoding: PathEncoding,
    ) -> Result<Vec<RelPath>, PlanError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT path_raw FROM plan_folders
             WHERE plan_id = ?1 AND side_index = ?2 AND NOT EXISTS (
                 SELECT 1 FROM plan_actions WHERE plan_id = ?1 AND dst_side = ?2 AND {UNDOABLE})
             ORDER BY path_raw DESC"
        ))?;
        let rows = stmt.query_map(params![plan.0, side], |row| row.get(0))?;
        rows.map(|raw| Ok(super::stored_path(encoding, raw?)?))
            .collect()
    }

    /// Undoing the plan dealt with a folder it had created: it was `removed`, or it stays.
    pub(crate) fn folder_settled(
        &mut self,
        plan: PlanId,
        side: usize,
        location: LocationId,
        folder: &RelPath,
        removed: bool,
    ) -> Result<(), PlanError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM plan_folders WHERE plan_id = ?1 AND side_index = ?2 AND path_raw = ?3",
            params![plan.0, side, folder.as_bytes()],
        )?;
        if removed {
            let effect = Effect {
                removed: Some(folder),
                ..Effect::default()
            };
            update_entries(&tx, location, &effect)?;
        }
        tx.commit()?;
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

    /// The action could not be undone, so what it did is still there.
    pub(crate) fn kept(
        &self,
        action: i64,
        status: ActionStatus,
        detail: &str,
    ) -> Result<(), PlanError> {
        self.conn
            .prepare_cached("UPDATE plan_actions SET status = ?2, detail = ?3 WHERE id = ?1")?
            .execute(params![action, status.name(), detail])?;
        Ok(())
    }

    /// The unfinished plan with files in the quarantine of `run` in `location`. The run is the
    /// plan's own or the one that undoing it makes. A closed plan only counts while something is
    /// open in this location, because another one may never come back.
    pub(crate) fn unfinished_run(
        &self,
        location: LocationId,
        run: &str,
    ) -> Result<Option<PlanId>, PlanError> {
        self.finish()?;
        let run = run.strip_suffix(UNDO_SUFFIX).unwrap_or(run);
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT p.id FROM plans p JOIN plan_sides s ON s.plan_id = p.id
                     WHERE p.run_id = ?1 AND s.location_id = ?2 AND s.role = 'backup'
                       AND p.status IN ('applying', 'undoing')
                       AND (NOT p.closed
                         OR EXISTS (SELECT 1 FROM plan_actions
                             WHERE plan_id = p.id AND dst_side = s.side_index
                               AND ((p.status = 'applying' AND {})
                                 OR (p.status = 'undoing' AND {})))
                         OR (p.status = 'undoing' AND EXISTS (SELECT 1 FROM plan_folders
                             WHERE plan_id = p.id AND plan_folders.side_index = s.side_index
                               AND {})))",
                    Mode::Apply.left(),
                    Mode::Undo.left(),
                    Mode::Undo.folders_left()
                ),
                params![run, location.get()],
                |row| row.get(0).map(PlanId),
            )
            .optional()?)
    }

    /// The effect of finishing the action was taken back.
    pub(crate) fn undone(
        &mut self,
        action: i64,
        location: LocationId,
        effect: &Effect<'_>,
    ) -> Result<(), PlanError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        finish(&tx, action, ActionStatus::Undone)?;
        update_entries(&tx, location, effect)?;
        tx.commit()?;
        Ok(())
    }

    /// Brings the catalog's list of the location's files up to date, without an action.
    pub(crate) fn changed(
        &mut self,
        location: LocationId,
        effect: &Effect<'_>,
    ) -> Result<(), PlanError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        update_entries(&tx, location, effect)?;
        tx.commit()?;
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
            finish(&tx, action, ActionStatus::Done)?;
        }
        update_entries(&tx, location, effect)?;
        tx.commit()?;
        Ok(())
    }
}

/// What a finished action changed in the backup.
#[derive(Debug, Default)]
pub(crate) struct Effect<'a> {
    /// A file or folder that is no longer at this path.
    pub(crate) removed: Option<&'a RelPath>,
    /// A file that is at this path now.
    pub(crate) written: Option<(&'a RelPath, &'a FileState)>,
    /// A source file that was read in full to write it, with the digest that this gave.
    pub(crate) read: Option<(LocationId, &'a FileRef, &'a Digest)>,
    /// A folder that exists now.
    pub(crate) folder: Option<&'a RelPath>,
}

fn finish(conn: &Connection, action: i64, status: ActionStatus) -> Result<(), PlanError> {
    conn.prepare_cached("UPDATE plan_actions SET status = ?2, detail = NULL WHERE id = ?1")?
        .execute(params![action, status.name()])?;
    Ok(())
}

fn update_entries(
    conn: &Connection,
    location: LocationId,
    effect: &Effect<'_>,
) -> Result<(), PlanError> {
    if let Some(path) = effect.removed {
        conn.execute(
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
        add_entry(conn, location, &folder, EntryKind::Dir, None)?;
    }
    if let Some((path, new)) = effect.written {
        add_entry(conn, location, path, EntryKind::File, Some(new))?;
    }
    if let Some((location, file, digest)) = effect.read {
        keep_digest(conn, location, file, digest)?;
    }
    Ok(())
}

/// Records the digest of a file that is still listed as it was read, so that comparing it with
/// its copy does not read it again.
fn keep_digest(
    conn: &Connection,
    location: LocationId,
    file: &FileRef,
    digest: &Digest,
) -> Result<(), PlanError> {
    let Some(state) = &file.state else {
        return Ok(());
    };
    conn.prepare_cached(
        "UPDATE entries SET hash_full = ?5
         WHERE location_id = ?1 AND rel_path_raw = ?2 AND kind = 'file' AND size = ?3
             AND mtime_ns = ?4 AND hash_full IS NULL
             AND (SELECT hash_algo FROM locations WHERE id = ?1) = ?6",
    )?
    .execute(params![
        location.get(),
        file.path.as_bytes(),
        state.size,
        state.mtime_ns,
        digest.as_bytes(),
        digest.algo().name(),
    ])?;
    Ok(())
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
        new.digest.as_ref().map(Digest::as_bytes),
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
        digest.map(Digest::as_bytes),
        digest.map(|d| d.algo().name()),
    ])?;
    Ok(())
}
