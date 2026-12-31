//! Saved comparisons, called jobs in the CLI (ADR-0029).
//!
//! A [`Job`] keeps what to compare and how: its sides with their roles, and settings. [`Jobs`]
//! stores them in the catalog. Saving checks that the sides fit together, but scans nothing and
//! needs no drive to be connected.

mod run;

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use rusqlite::{
    Connection, ErrorCode, OptionalExtension as _, Row, Transaction, TransactionBehavior,
    named_params, params,
};

use crate::catalog::{
    Catalog, CatalogError, LocationRoot, ms_to_system_time, now_ms, validate_label,
};
use crate::compare::{CompareError, CompareOptions, MAX_SIDES, Side};
use crate::ignore_set::IgnoreSet;
use crate::pathkey::{KeyOptions, RelPath, raw_from_escaped};
use crate::plan::{PlanError, PlanId, PlanOptions, Role, delete_drafts, names, overlapping};
use crate::scan::{ScanError, lock};

pub use self::run::{JobEvent, JobReport, Unavailable};

/// Errors from saving, reading or removing saved comparisons.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum JobError {
    /// The catalog cannot be read, holds an invalid value or does not have a location.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// A database error.
    #[error("catalog database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The sides cannot be compared with each other, or an ignore pattern is not valid.
    #[error(transparent)]
    Compare(#[from] CompareError),
    /// Reading or making a plan failed.
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// A name that a location could not have either, or one of digits only, which would look like
    /// a plan's number.
    #[error(
        "invalid name {0:?}: use 1-64 characters without ':', '/', '\\' or surrounding spaces, and not only digits"
    )]
    InvalidName(String),
    /// Another saved comparison has this name.
    #[error("a saved comparison named {0:?} already exists")]
    NameTaken(String),
    /// No saved comparison has this name.
    #[error("no saved comparison named {0:?}")]
    NotFound(String),
    /// The sides and their roles do not make a comparison that can be saved.
    #[error("cannot save the comparison: {0}")]
    Shape(String),
    /// A plan of the saved comparison is only partly applied or undone.
    #[error("plan {plan} of {name:?} is not finished; continue, undo or close it first")]
    UnfinishedPlan {
        /// The saved comparison's name.
        name: String,
        /// The plan.
        plan: PlanId,
    },
    /// A location of the saved comparison was removed from the catalog.
    #[error("location {label:?} of {name:?} was removed; edit the saved comparison to replace it")]
    SideRemoved {
        /// The saved comparison's name.
        name: String,
        /// The last label the location had.
        label: String,
    },
    /// Scanning failed for a reason that is not about one location.
    #[error(transparent)]
    Scan(#[from] ScanError),
    /// The saved comparison is being run, in this process or another one.
    #[error("{0:?} is already running")]
    Running(String),
    /// The lock file of the saved comparison could not be created or locked.
    #[error("could not lock the saved comparison: {0}")]
    Lock(#[source] std::io::Error),
}

/// Database id of a saved comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(i64);

impl JobId {
    /// The raw id.
    pub const fn get(self) -> i64 {
        self.0
    }

    /// An id from [`JobId::get`].
    pub const fn from_i64(id: i64) -> Self {
        Self(id)
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// How a saved comparison compares, and what its plans list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct JobSettings {
    /// How plans treat each group of differences.
    pub plan: PlanOptions,
    /// How the sides are compared. [`CompareOptions::duplicates`] is not kept, and the tolerance
    /// of the fast mode is kept in whole milliseconds.
    pub compare: CompareOptions,
}

/// A comparison to save with [`Jobs::add`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJob {
    /// Its name.
    pub name: String,
    /// The sides in order, each with what it is for.
    pub sides: Vec<(Side, Role)>,
    /// Its settings.
    pub settings: JobSettings,
}

/// One side of a saved comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobSide {
    /// The location, by its current label, and the folder in it.
    pub side: Side,
    /// What the side is for.
    pub role: Role,
    /// The location was removed from the catalog; the label is the last one it had.
    pub removed: bool,
}

/// How a run of a saved comparison ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// It left a plan with something to review.
    Planned,
    /// There is nothing to do.
    UpToDate,
    /// It only compares, so it makes no plan.
    Compared,
    /// It could not go on without a side that is not available.
    Stopped,
    /// It was interrupted.
    Interrupted,
    /// An error ended it.
    Failed,
}

names!(Outcome, "outcome",
    Planned => "planned",
    UpToDate => "up_to_date",
    Compared => "compared",
    Stopped => "stopped",
    Interrupted => "interrupted",
    Failed => "failed",
);

/// The last run of a saved comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastRun {
    /// When it ended.
    pub at: SystemTime,
    /// How it ended.
    pub outcome: Outcome,
    /// What was skipped or went wrong, one reason per line.
    pub detail: Option<String>,
}

/// A saved comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Job {
    /// Database id.
    pub id: JobId,
    /// Its name, unique among saved comparisons.
    pub name: String,
    /// The sides, in the order given when it was saved.
    pub sides: Vec<JobSide>,
    /// Its settings.
    pub settings: JobSettings,
    /// The last run; `None` before the first one.
    pub last_run: Option<LastRun>,
}

/// The saved comparisons of a catalog.
#[derive(Debug)]
pub struct Jobs {
    catalog: Catalog,
    conn: Connection,
}

const JOB_COLUMNS: &str = "id, name, new_files, changed, extra, permissions, nfc, \
     case_insensitive, fast_ms, ignore_patterns, last_run_at, last_outcome, last_detail";

impl Jobs {
    /// Opens the saved comparisons of `catalog` on their own connection.
    ///
    /// # Errors
    ///
    /// A database error if the catalog cannot be opened.
    pub fn open(catalog: &Catalog) -> Result<Self, JobError> {
        Ok(Self {
            catalog: catalog.clone(),
            conn: catalog.connect()?,
        })
    }

    /// Saves a comparison. Either all sides are [`Role::CompareOnly`], or there is one
    /// [`Role::Source`] and at least one [`Role::Backup`].
    ///
    /// # Errors
    ///
    /// - [`JobError::InvalidName`] or [`JobError::NameTaken`].
    /// - [`JobError::Shape`] if the roles do not fit, a source or backup is not on this computer,
    ///   or two of them overlap.
    /// - [`JobError::Catalog`] for an unknown location.
    /// - [`JobError::Compare`] if the locations use different hash algorithms, or for an invalid
    ///   folder or ignore pattern.
    pub fn add(&self, new: &NewJob) -> Result<Job, JobError> {
        self.save(None, new)
    }

    /// Replaces the name, sides and settings of a saved comparison. This changes its next run, not
    /// a plan that waits for review.
    ///
    /// # Errors
    ///
    /// Like [`Jobs::add`], and [`JobError::NotFound`].
    pub fn update(&self, id: JobId, new: &NewJob) -> Result<Job, JobError> {
        self.save(Some(id), new)
    }

    fn save(&self, id: Option<JobId>, new: &NewJob) -> Result<Job, JobError> {
        let sides = self.check(new)?;
        let (plan, compare) = (&new.settings.plan, &new.settings.compare);
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(id) = id {
            self.name(id)?;
        }
        tx.execute(
            "INSERT INTO jobs (id, name, created_at, new_files, changed, extra, permissions, nfc,
                 case_insensitive, fast_ms, ignore_patterns)
             VALUES (:id, :name, :now, :new_files, :changed, :extra, :permissions, :nfc,
                 :case_insensitive, :fast_ms, :ignore)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, new_files = excluded.new_files,
                 changed = excluded.changed, extra = excluded.extra,
                 permissions = excluded.permissions, nfc = excluded.nfc,
                 case_insensitive = excluded.case_insensitive, fast_ms = excluded.fast_ms,
                 ignore_patterns = excluded.ignore_patterns",
            named_params! {
                ":id": id.map(JobId::get),
                ":name": new.name,
                ":now": now_ms(),
                ":new_files": plan.new_files.name(),
                ":changed": plan.changed.name(),
                ":extra": plan.extra.name(),
                ":permissions": plan.permissions,
                ":nfc": compare.keys.nfc,
                ":case_insensitive": compare.keys.case_insensitive,
                ":fast_ms": compare.assume_equal_within.map(|tolerance| {
                    i64::try_from(tolerance.as_millis()).unwrap_or(i64::MAX)
                }),
                ":ignore": compare.ignore.join("\n"),
            },
        )
        .map_err(|e| name_taken(e, &new.name))?;
        let id = id.unwrap_or_else(|| JobId(tx.last_insert_rowid()));
        tx.execute("DELETE FROM job_sides WHERE job_id = ?1", [id.0])?;
        insert_sides(&tx, id, &sides)?;
        tx.execute(
            "DELETE FROM job_choices WHERE job_id = ?1 AND dst_location_id NOT IN
                 (SELECT location_id FROM job_sides
                  WHERE job_id = ?1 AND role = 'backup' AND location_id IS NOT NULL)",
            [id.0],
        )?;
        tx.commit()?;
        self.get(&new.name)
    }

    /// Every saved comparison, by name.
    ///
    /// # Errors
    ///
    /// A database error, or [`CatalogError::Corrupt`] for unreadable rows.
    pub fn list(&self) -> Result<Vec<Job>, JobError> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {JOB_COLUMNS} FROM jobs ORDER BY name"))?;
        let rows = stmt.query_map([], RawJob::from_row)?;
        rows.map(|raw| self.read(raw?)).collect()
    }

    /// The saved comparison `name`.
    ///
    /// # Errors
    ///
    /// [`JobError::NotFound`], or like [`Jobs::list`].
    pub fn get(&self, name: &str) -> Result<Job, JobError> {
        let raw = self
            .conn
            .prepare_cached(&format!("SELECT {JOB_COLUMNS} FROM jobs WHERE name = ?1"))?
            .query_row([name], RawJob::from_row)
            .optional()?
            .ok_or_else(|| JobError::NotFound(name.to_owned()))?;
        self.read(raw)
    }

    /// Removes a saved comparison and its plan that waits for review. Plans that were applied
    /// stay, so they can still be undone.
    ///
    /// # Errors
    ///
    /// - [`JobError::NotFound`].
    /// - [`JobError::Running`] while it is being run.
    /// - [`JobError::UnfinishedPlan`] while a plan of it is only partly applied or undone.
    /// - A database error.
    pub fn remove(&self, id: JobId) -> Result<(), JobError> {
        let name = self.name(id)?;
        let _lock = self.lock(id, &name)?;
        #[cfg(feature = "exec")]
        finish_plans(&self.catalog)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if let Some(plan) = unfinished_plan(&tx, id)? {
            return Err(JobError::UnfinishedPlan { name, plan });
        }
        delete_drafts(&tx, id, None)?;
        tx.execute("DELETE FROM jobs WHERE id = ?1", [id.0])?;
        tx.commit()?;
        Ok(())
    }

    fn name(&self, id: JobId) -> Result<String, JobError> {
        self.conn
            .query_row("SELECT name FROM jobs WHERE id = ?1", [id.0], |r| r.get(0))
            .optional()?
            .ok_or_else(|| JobError::NotFound(id.to_string()))
    }

    /// Keeps other runs and removals of the saved comparison out while it is held.
    fn lock(&self, id: JobId, name: &str) -> Result<std::fs::File, JobError> {
        lock::try_lock(&self.catalog, &format!("job-{id}"))
            .map_err(JobError::Lock)?
            .ok_or_else(|| JobError::Running(name.to_owned()))
    }

    /// Checks a comparison before it is saved, and finds its locations.
    fn check<'n>(&self, new: &'n NewJob) -> Result<Vec<CheckedSide<'n>>, JobError> {
        let number = new.name.strip_prefix(['+', '-']).unwrap_or(&new.name);
        if number.bytes().all(|b| b.is_ascii_digit()) || validate_label(&new.name).is_err() {
            return Err(JobError::InvalidName(new.name.clone()));
        }
        check_shape(&new.sides)?;
        let locations = new
            .sides
            .iter()
            .map(|(side, _)| self.catalog.location(&side.label))
            .collect::<Result<Vec<_>, _>>()?;
        let mut checked = Vec::with_capacity(new.sides.len());
        let mut dirs = Vec::new();
        for ((side, role), location) in new.sides.iter().zip(&locations) {
            let subpath = raw_from_escaped(&side.subpath)
                .and_then(|raw| RelPath::from_raw(location.path_encoding, raw).ok())
                .ok_or_else(|| CompareError::InvalidSide(side.to_string()))?;
            if *role != Role::CompareOnly {
                let dir = match &location.root {
                    LocationRoot::Local(root) => subpath.to_native(root).ok(),
                    _ => None,
                };
                let dir: PathBuf = dir.ok_or_else(|| {
                    JobError::Shape(format!(
                        "the files of {side} are not on this computer, so it can only be compared"
                    ))
                })?;
                dirs.push((side.to_string(), dir));
            }
            checked.push(CheckedSide {
                side,
                role: *role,
                location: location.id.get(),
            });
        }
        let algos: Vec<_> = locations
            .iter()
            .map(|location| (location.label.clone(), location.hash_algo))
            .collect();
        if algos.windows(2).any(|pair| pair[0].1 != pair[1].1) {
            return Err(CompareError::AlgorithmMismatch(algos).into());
        }
        if let Some((a, b)) = overlapping(&dirs) {
            return Err(JobError::Shape(format!("{a} and {b} overlap")));
        }
        let compare = &new.settings.compare;
        // They are stored one per line.
        if let Some(pattern) = compare.ignore.iter().find(|p| p.contains(['\n', '\r'])) {
            return Err(CompareError::InvalidPattern {
                pattern: pattern.clone(),
                message: "it contains a line break".to_owned(),
            }
            .into());
        }
        IgnoreSet::new(&compare.ignore, compare.keys).map_err(CompareError::from)?;
        Ok(checked)
    }

    fn read(&self, raw: RawJob) -> Result<Job, JobError> {
        let id = JobId(raw.id);
        let mut compare = CompareOptions::default()
            .keys(KeyOptions {
                nfc: raw.nfc,
                case_insensitive: raw.case_insensitive,
            })
            .ignore(raw.ignore_patterns.lines().filter(|line| !line.is_empty()));
        compare.assume_equal_within = raw.fast_ms.map(Duration::from_millis);
        let last_run = match (raw.last_run_at, raw.last_outcome) {
            (Some(at), Some(outcome)) => Some(LastRun {
                at: ms_to_system_time(at),
                outcome: outcome.parse()?,
                detail: raw.last_detail,
            }),
            _ => None,
        };
        Ok(Job {
            id,
            name: raw.name,
            sides: self.sides(id)?,
            settings: JobSettings {
                plan: PlanOptions {
                    new_files: raw.new_files.parse()?,
                    changed: raw.changed.parse()?,
                    extra: raw.extra.parse()?,
                    permissions: raw.permissions,
                },
                compare,
            },
            last_run,
        })
    }

    fn sides(&self, id: JobId) -> Result<Vec<JobSide>, JobError> {
        // The current label, so a renamed location is found under its new name.
        let mut stmt = self.conn.prepare_cached(
            "SELECT coalesce(l.label, s.label), s.subpath, s.role, l.id IS NULL
             FROM job_sides s LEFT JOIN locations l ON l.id = s.location_id
             WHERE s.job_id = ?1 ORDER BY s.side_index",
        )?;
        let rows = stmt.query_map([id.0], |row| {
            let side = Side {
                label: row.get(0)?,
                subpath: row.get(1)?,
            };
            Ok((side, row.get::<_, String>(2)?, row.get(3)?))
        })?;
        rows.map(|row| {
            let (side, role, removed) = row?;
            Ok(JobSide {
                side,
                role: role.parse()?,
                removed,
            })
        })
        .collect()
    }
}

/// A side whose location is known.
struct CheckedSide<'n> {
    side: &'n Side,
    role: Role,
    location: i64,
}

fn check_shape(sides: &[(Side, Role)]) -> Result<(), JobError> {
    let refuse = |why: &str| Err(JobError::Shape(why.to_owned()));
    let count = |role| sides.iter().filter(|(_, r)| *r == role).count();
    match (count(Role::Source), count(Role::Backup)) {
        _ if sides.len() > MAX_SIDES => refuse(&format!("more than {MAX_SIDES} sides")),
        (0, 0) if sides.len() < 2 => refuse("it needs at least two sides"),
        (0, 0) => Ok(()),
        (0, _) => refuse("a backup needs a source to copy from"),
        (_, 0) => refuse("a source needs at least one backup to copy to"),
        (1, _) => Ok(()),
        _ => refuse("several sources are not supported yet"),
    }
}

/// Marks plans that have nothing left as finished, so that they block nothing. Without this
/// feature no plan is ever started.
#[cfg(feature = "exec")]
fn finish_plans(catalog: &Catalog) -> Result<(), JobError> {
    Ok(crate::plan::journal::Journal::open(catalog)?.finish()?)
}

/// The plan of the saved comparison that is only partly applied or undone.
pub(crate) fn unfinished_plan(conn: &Connection, id: JobId) -> rusqlite::Result<Option<PlanId>> {
    conn.query_row(
        "SELECT id FROM plans
         WHERE job_id = ?1 AND status IN ('applying', 'undoing') AND NOT closed
         ORDER BY id DESC LIMIT 1",
        [id.0],
        |row| row.get(0).map(PlanId::from_i64),
    )
    .optional()
}

fn insert_sides(
    tx: &Transaction<'_>,
    id: JobId,
    sides: &[CheckedSide<'_>],
) -> Result<(), JobError> {
    let mut insert = tx.prepare_cached(
        "INSERT INTO job_sides (job_id, side_index, location_id, label, subpath, role)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (index, checked) in sides.iter().enumerate() {
        insert.execute(params![
            id.0,
            index,
            checked.location,
            checked.side.label,
            checked.side.subpath,
            checked.role.name(),
        ])?;
    }
    Ok(())
}

fn name_taken(error: rusqlite::Error, name: &str) -> JobError {
    match error {
        rusqlite::Error::SqliteFailure(e, _) if e.code == ErrorCode::ConstraintViolation => {
            JobError::NameTaken(name.to_owned())
        }
        other => other.into(),
    }
}

struct RawJob {
    id: i64,
    name: String,
    new_files: String,
    changed: String,
    extra: String,
    permissions: bool,
    nfc: bool,
    case_insensitive: bool,
    fast_ms: Option<u64>,
    ignore_patterns: String,
    last_run_at: Option<i64>,
    last_outcome: Option<String>,
    last_detail: Option<String>,
}

impl RawJob {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            new_files: row.get(2)?,
            changed: row.get(3)?,
            extra: row.get(4)?,
            permissions: row.get(5)?,
            nfc: row.get(6)?,
            case_insensitive: row.get(7)?,
            fast_ms: row.get(8)?,
            ignore_patterns: row.get(9)?,
            last_run_at: row.get(10)?,
            last_outcome: row.get(11)?,
            last_detail: row.get(12)?,
        })
    }
}
