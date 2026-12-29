//! Plans of a saved comparison (ADR-0029): each run replaces the plan that waits for review, and
//! the ticks a person changed in it are kept.

use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::build::PlanRows;
use super::{PlanError, PlanId, PlanInfo, PlanOptions, PlanStatus, Plans, Role};
use crate::compare::Comparison;
use crate::job::{JobId, unfinished_plan};

/// What [`Plans::replace_for_job`] left.
pub(crate) struct JobPlan {
    /// The new plan; `None` if there is nothing to review.
    pub(crate) plan: Option<PlanId>,
    /// Differences that the plan could not settle.
    pub(crate) problems: u64,
}

impl PlanInfo {
    /// Whether it waits for review: a draft with something ticked.
    pub fn is_waiting(&self) -> bool {
        self.status == PlanStatus::Draft && self.totals.iter().any(|t| t.totals.ticked > 0)
    }
}

impl Plans {
    /// The newest plan of the saved comparison `job`.
    ///
    /// # Errors
    ///
    /// A database error.
    pub fn of_job(&self, job: JobId) -> Result<Option<PlanId>, PlanError> {
        let newest: Option<i64> = self.conn.query_row(
            "SELECT max(id) FROM plans WHERE job_id = ?1",
            [job.get()],
            |row| row.get(0),
        )?;
        Ok(newest.map(PlanId))
    }

    /// Like [`Plans::create`], for a saved comparison: the new plan takes the place of the one that
    /// waits, with the ticks a person changed there. If anything fails, that one stays as it is.
    pub(crate) fn replace_for_job(
        &self,
        cmp: &Comparison,
        roles: &[Role],
        options: PlanOptions,
        job: JobId,
    ) -> Result<JobPlan, PlanError> {
        let planner = self.planner(cmp, roles, options)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Applying may have started since the run looked.
        if let Some(plan) = unfinished_plan(&tx, job)? {
            return Err(PlanError::NotDraft(plan));
        }
        keep_choices(&tx, job)?;
        let plan = planner.store(&tx, cmp, &PlanRows::All, Some(job))?;
        apply_choices(&tx, job, plan)?;
        let (actions, problems): (u64, u64) = tx.query_row(
            "SELECT count(*), count(*) FILTER (WHERE kind = 'problem')
             FROM plan_actions WHERE plan_id = ?1",
            [plan.get()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let kept = (actions > problems).then_some(plan);
        delete_drafts(&tx, job, kept)?;
        tx.commit()?;
        Ok(JobPlan {
            plan: kept,
            problems,
        })
    }
}

/// Deletes the drafts of a saved comparison except `keep`. The highest number is remembered, so
/// no later plan gets one that someone may be about to approve.
pub(crate) fn delete_drafts(
    tx: &Transaction<'_>,
    job: JobId,
    keep: Option<PlanId>,
) -> rusqlite::Result<()> {
    let keep = keep.map(PlanId::get);
    tx.execute(
        "INSERT INTO meta (key, value)
         SELECT 'last_plan', max(id) FROM plans
         WHERE job_id = ?1 AND status = 'draft' AND id IS NOT ?2
         HAVING max(id) IS NOT NULL
         ON CONFLICT (key) DO UPDATE
             SET value = max(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
        params![job.get(), keep],
    )?;
    tx.execute(
        "DELETE FROM plans WHERE job_id = ?1 AND status = 'draft' AND id IS NOT ?2",
        params![job.get(), keep],
    )?;
    Ok(())
}

/// Stores what a person ticked or unticked in the newest plan of `job`. Setting an action back to
/// what the planner proposed forgets the choice.
fn keep_choices(tx: &Transaction<'_>, job: JobId) -> rusqlite::Result<()> {
    let plan: Option<i64> = tx
        .query_row(
            "SELECT id FROM plans WHERE job_id = ?1 ORDER BY id DESC LIMIT 1",
            [job.get()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(plan) = plan else {
        return Ok(());
    };
    // The cross join looks up each action's choice by index, not each choice's action.
    tx.execute(
        "DELETE FROM job_choices WHERE id IN (
             SELECT c.id FROM plan_actions a
             JOIN plan_sides d ON d.plan_id = a.plan_id AND d.side_index = a.dst_side
             CROSS JOIN job_choices c ON c.job_id = ?1 AND c.dst_location_id = d.location_id
                 AND c.dst_path_raw = a.dst_path_raw AND c.kind = a.kind
             WHERE a.plan_id = ?2 AND a.proposed IS NOT NULL)",
        params![job.get(), plan],
    )?;
    tx.execute(
        "INSERT INTO job_choices (job_id, kind, src_location_id, src_path_raw, src_size,
             src_mtime_ns, dst_location_id, dst_path_raw, old_size, old_mtime_ns, ticked)
         SELECT ?1, a.kind, s.location_id, a.src_path_raw, a.src_size, a.src_mtime_ns,
             d.location_id, a.dst_path_raw, a.old_size, a.old_mtime_ns, a.ticked
         FROM plan_actions a
         JOIN plan_sides d ON d.plan_id = a.plan_id AND d.side_index = a.dst_side
         LEFT JOIN plan_sides s ON s.plan_id = a.plan_id AND s.side_index = a.src_side
         WHERE a.plan_id = ?2 AND a.proposed IS NOT NULL AND a.ticked != a.proposed
             AND d.location_id IN
                 (SELECT location_id FROM job_sides WHERE job_id = ?1 AND role = 'backup')",
        params![job.get(), plan],
    )?;
    // Once is enough: later choices must not be overwritten by those of an old applied plan.
    tx.execute(
        "UPDATE plan_actions SET proposed = NULL WHERE plan_id = ?1
         AND (SELECT status FROM plans WHERE id = ?1) != 'draft'",
        [plan],
    )?;
    Ok(())
}

/// Ticks the actions of the new `plan` as chosen before, where the files are still the same, and
/// forgets choices for its backups that fit nothing any more.
fn apply_choices(tx: &Transaction<'_>, job: JobId, plan: PlanId) -> rusqlite::Result<()> {
    tx.execute_batch(
        "DROP TABLE IF EXISTS temp.chosen;
         CREATE TEMP TABLE chosen
             (action INTEGER PRIMARY KEY, choice INTEGER NOT NULL, ticked INTEGER NOT NULL);",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO temp.chosen
         SELECT a.id, c.id, c.ticked FROM plan_actions a
         JOIN plan_sides d ON d.plan_id = a.plan_id AND d.side_index = a.dst_side
         LEFT JOIN plan_sides s ON s.plan_id = a.plan_id AND s.side_index = a.src_side
         CROSS JOIN job_choices c ON c.job_id = ?1 AND c.dst_location_id = d.location_id
             AND c.dst_path_raw = a.dst_path_raw AND c.kind = a.kind
         WHERE a.plan_id = ?2 AND a.proposed IS NOT NULL
             AND c.src_location_id IS s.location_id AND c.src_path_raw IS a.src_path_raw
             AND c.src_size IS a.src_size AND c.src_mtime_ns IS a.src_mtime_ns
             AND c.old_size IS a.old_size AND c.old_mtime_ns IS a.old_mtime_ns",
        params![job.get(), plan.get()],
    )?;
    tx.execute_batch(
        "UPDATE plan_actions
             SET ticked = (SELECT ticked FROM temp.chosen WHERE action = plan_actions.id)
             WHERE id IN (SELECT action FROM temp.chosen);",
    )?;
    tx.execute(
        "DELETE FROM job_choices WHERE job_id = ?1
             AND dst_location_id IN
                 (SELECT location_id FROM plan_sides WHERE plan_id = ?2 AND role = 'backup')
             AND id NOT IN (SELECT choice FROM temp.chosen)",
        params![job.get(), plan.get()],
    )?;
    tx.execute_batch("DROP TABLE temp.chosen")
}
