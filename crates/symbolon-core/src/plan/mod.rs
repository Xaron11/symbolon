//! Plans: reviewed lists of changes that make backups match a source (ADR-0028).
//!
//! A plan is stored in the catalog. Each [`Action`] says what would be done to one path of a
//! backup and records the state its files had when the plan was made, so a file that changed
//! since then can be left alone. Nothing here touches the locations themselves: [`Plans`] makes a
//! plan from a [`Comparison`](crate::compare::Comparison), and reads, ticks and discards it.

mod build;
mod choices;
#[cfg(feature = "exec")]
pub(crate) mod journal;

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::SystemTime;

use rusqlite::types::Value;
use rusqlite::{
    Connection, OptionalExtension as _, Transaction, TransactionBehavior, params, params_from_iter,
};

use crate::catalog::{
    Catalog, CatalogError, LocationId, display_raw, ms_to_system_time, strip_verbatim,
};
use crate::compare::CompareError;
use crate::hash::{Digest, HashAlgo};
use crate::job::JobId;
use crate::pathkey::{PathEncoding, RelPath, raw_from_escaped};
use crate::query::{Cursor, Page, PageOf, next_cursor};

pub(crate) use self::build::overlapping;
pub use self::build::{PlanOptions, PlanRows, Tick};
pub(crate) use self::choices::delete_drafts;

/// Errors from making, reading or editing plans.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    /// The catalog cannot be read or holds an invalid value.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// A database error.
    #[error("catalog database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Reading the comparison failed.
    #[error(transparent)]
    Compare(#[from] CompareError),
    /// The roles do not fit the comparison's sides.
    #[error("cannot make a plan: {0}")]
    Roles(String),
    /// The location has no completed scan, so a plan would take it for empty.
    #[error("location {label:?} was never scanned completely; scan it first")]
    NeverScanned {
        /// The location's label.
        label: String,
    },
    /// The location's root is empty although files were recorded there.
    #[error("location {label:?} looks unmounted: {} is empty, but files were recorded there", root.display())]
    LooksUnmounted {
        /// The location's label.
        label: String,
        /// The stored root.
        root: PathBuf,
    },
    /// The catalog has nothing beneath the source side, so a plan could only remove files: a
    /// mistyped or renamed folder, or a drive that was not mounted there during the scan.
    #[error(
        "nothing is recorded under {side}; check the folder's name, or scan the location again"
    )]
    SourceEmpty {
        /// The side as given.
        side: String,
    },
    /// The source's files are not on this computer's filesystems.
    #[error("location {label:?} cannot be a source: its files are not on this computer")]
    CannotRead {
        /// The location's label.
        label: String,
    },
    /// The backup's files are not on this computer's filesystems.
    #[error("location {label:?} cannot be a backup: its files are not on this computer")]
    CannotWrite {
        /// The location's label.
        label: String,
    },
    /// The backups already match, as far as a plan could make them: what is ignored is not planned.
    #[error("there is nothing to do: the backups match the source, not counting ignored files")]
    NothingToPlan,
    /// No plan has this id.
    #[error("no plan {0}")]
    NotFound(PlanId),
    /// The plan was applied, is being applied or was discarded, so it cannot be edited.
    #[error("plan {0} can no longer be changed")]
    NotDraft(PlanId),
}

/// Database id of a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlanId(i64);

impl PlanId {
    /// The raw id.
    pub const fn get(self) -> i64 {
        self.0
    }

    /// An id from [`PlanId::get`], for example one typed by the user.
    pub const fn from_i64(id: i64) -> Self {
        Self(id)
    }
}

impl fmt::Display for PlanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable names of an enum's variants, as stored in the catalog.
macro_rules! names {
    ($type:ident, $what:literal, $($variant:ident => $name:literal),+ $(,)?) => {
        impl $type {
            /// Every value.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Stable name.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }

        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.name())
            }
        }

        impl FromStr for $type {
            type Err = CatalogError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($name => Ok(Self::$variant),)+
                    _ => Err(CatalogError::Corrupt(format!(concat!("unknown ", $what, " {:?}"), s))),
                }
            }
        }
    };
}

pub(crate) use names;

names!(Tick, "tick", Ticked => "ticked", Unticked => "unticked", Omit => "omit");

/// What a side of a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Its files are copied to the backups. Never written to.
    Source,
    /// Made to match the source. The only role that is written to.
    Backup,
    /// Only compared; the plan has no actions for it.
    CompareOnly,
}

names!(Role, "role", Source => "source", Backup => "backup", CompareOnly => "compare");

/// Where a plan is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanStatus {
    /// Being reviewed; the only state in which it can be edited.
    Draft,
    /// Being applied, or interrupted while it was.
    Applying,
    /// Every ticked action was handled.
    Applied,
    /// Being undone, or interrupted while it was.
    Undoing,
    /// Undone.
    Undone,
    /// Thrown away without being applied; it has no actions anymore.
    Discarded,
}

names!(PlanStatus, "plan status",
    Draft => "draft",
    Applying => "applying",
    Applied => "applied",
    Undoing => "undoing",
    Undone => "undone",
    Discarded => "discarded",
);

/// What an [`Action`] does to its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionKind {
    /// Create an empty directory.
    CreateDir,
    /// Copy a file to a path where the backup has none.
    Copy,
    /// Copy a file over an older version, which is quarantined first.
    Replace,
    /// Move or rename a file within the backup.
    Move,
    /// Move a file the source does not have into quarantine.
    Quarantine,
    /// Nothing: a difference that needs a person. Never ticked.
    Problem,
}

names!(ActionKind, "action kind",
    CreateDir => "mkdir",
    Copy => "copy",
    Replace => "replace",
    Move => "move",
    Quarantine => "quarantine",
    Problem => "problem",
);

/// How far an [`Action`] got. The states between [`ActionStatus::Started`] and
/// [`ActionStatus::Done`] are written before the step they name, for recovery after a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionStatus {
    /// Not begun.
    Planned,
    /// A temporary file may exist.
    Started,
    /// The temporary file is complete and verified.
    Copied,
    /// The old file is being quarantined.
    Displacing,
    /// The new file is being given its final name.
    Publishing,
    /// Finished.
    Done,
    /// Left alone, because a file was not as the plan recorded it.
    Skipped,
    /// Not done because of an error.
    Failed,
    /// Finished and then undone.
    Undone,
}

names!(ActionStatus, "action status",
    Planned => "planned",
    Started => "started",
    Copied => "copied",
    Displacing => "displacing",
    Publishing => "publishing",
    Done => "done",
    Skipped => "skipped",
    Failed => "failed",
    Undone => "undone",
);

#[cfg(feature = "exec")]
impl ActionStatus {
    /// The states of an action that applying the plan still has to deal with.
    pub const UNFINISHED: [Self; 5] = [
        Self::Planned,
        Self::Started,
        Self::Copied,
        Self::Displacing,
        Self::Publishing,
    ];

    /// Started and not finished: something of it may be on the disk.
    #[cfg(feature = "exec")]
    pub(crate) const HALFWAY: [Self; 4] = [
        Self::Started,
        Self::Copied,
        Self::Displacing,
        Self::Publishing,
    ];
}

/// What to know about an [`Action`]: why it is unticked, or what the problem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Note {
    /// The backup's version is newer than the source's.
    BackupNewer,
    /// The backup's version changed since Symbolon last wrote it.
    BackupEdited,
    /// A file, directory or symlink clashes with another kind at the same path.
    KindClash,
    /// Several files of one side share the path.
    Collision,
    /// Whether the files are equal is not known yet; they need hashing.
    Unverified,
    /// Symlinks are not written.
    Symlink,
    /// The content is at several paths, so which one moved is not clear.
    SeveralMatches,
    /// The source's last scan could not read this path, so it may still exist there.
    SourceUnread,
}

names!(Note, "note",
    BackupNewer => "backup_newer",
    BackupEdited => "backup_edited",
    KindClash => "kind_clash",
    Collision => "collision",
    Unverified => "unverified",
    Symlink => "symlink",
    SeveralMatches => "several_matches",
    SourceUnread => "source_unread",
);

/// What the catalog knew about a file when the plan was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    /// Size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: Option<i64>,
    /// Full digest, if known.
    pub digest: Option<Digest>,
}

/// A path on one side of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    /// Index of the side (into [`PlanInfo::sides`]).
    pub side: usize,
    /// Path within the location (not relative to the side's subpath).
    pub path: RelPath,
    /// The file's state: for a source, when the plan was made; for a target, what applying the
    /// plan left there.
    pub state: Option<FileState>,
}

/// One change of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Action {
    /// Database id, for [`Selection::Actions`].
    pub id: i64,
    /// What is done.
    pub kind: ActionKind,
    /// Whether applying the plan includes it.
    pub ticked: bool,
    /// Why it is unticked, or what else to know about it.
    pub note: Option<Note>,
    /// How far it got.
    pub status: ActionStatus,
    /// The file that is copied; for [`ActionKind::Move`], the file's path in the backup now.
    pub source: Option<FileRef>,
    /// The path in the backup that changes.
    pub target: FileRef,
    /// The file at `target` when the plan was made.
    pub old: Option<FileState>,
    /// Why it was skipped or failed.
    pub detail: Option<String>,
}

/// One side of a plan. It stays readable after its location is removed from the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlanSide {
    /// The location; `None` once it was removed.
    pub location: Option<LocationId>,
    /// The location's label.
    pub label: String,
    /// The location's root when the plan was made, for display.
    pub root: String,
    /// The compared directory within the location.
    pub subpath: RelPath,
    /// What the side is for.
    pub role: Role,
}

/// Counts and bytes of some actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ActionTotals {
    /// Actions.
    pub actions: u64,
    /// Bytes of their files: the new version for copies, the removed one for quarantine.
    pub bytes: u64,
    /// Ticked actions.
    pub ticked: u64,
    /// Bytes of the ticked actions.
    pub ticked_bytes: u64,
    /// Actions with a [`Note`]: they need a look before they are ticked.
    pub noted: u64,
    /// Ticked actions with a [`Note`].
    pub noted_ticked: u64,
}

/// The totals of one kind of action on one backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlanTotals {
    /// Index of the backup (into [`PlanInfo::sides`]).
    pub side: usize,
    /// Kind of action.
    pub kind: ActionKind,
    /// The totals.
    pub totals: ActionTotals,
}

/// A plan as a list shows it, read without looking at its actions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlanHeader {
    /// Database id.
    pub id: PlanId,
    /// When it was made.
    pub created_at: SystemTime,
    /// Where it is in its life.
    pub status: PlanStatus,
    /// When it was applied or undone.
    pub finished_at: Option<SystemTime>,
    /// The sides, in the order of the comparison it was made from.
    pub sides: Vec<PlanSide>,
    /// The saved comparison whose run made it, with its name.
    pub job: Option<(JobId, String)>,
    /// It was given up on before it was finished.
    pub closed: bool,
}

/// A plan without its actions.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlanInfo {
    /// Database id.
    pub id: PlanId,
    /// When it was made.
    pub created_at: SystemTime,
    /// Where it is in its life.
    pub status: PlanStatus,
    /// Name of its folder in the backups' quarantine; `None` until it is applied.
    pub run_id: Option<String>,
    /// When it was applied or undone.
    pub finished_at: Option<SystemTime>,
    /// Hash algorithm of its digests.
    pub hash_algo: HashAlgo,
    /// Whether copies get the permissions of the source file.
    pub permissions: bool,
    /// The sides, in the order of the comparison it was made from.
    pub sides: Vec<PlanSide>,
    /// Totals per backup and kind; kinds without actions are left out.
    pub totals: Vec<PlanTotals>,
    /// The saved comparison whose run made it, with its name.
    pub job: Option<(JobId, String)>,
    /// It was given up on before it was finished.
    pub closed: bool,
}

/// Which actions [`Plans::actions`], [`Plans::count`] and [`Plans::tick`] consider. The default is
/// all of them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ActionFilter {
    /// Only these kinds; empty for all.
    pub kinds: Vec<ActionKind>,
    /// Only these statuses; empty for all.
    pub statuses: Vec<ActionStatus>,
    /// Only actions on this backup (an index into [`PlanInfo::sides`]).
    pub side: Option<usize>,
    /// Only ticked or only unticked actions.
    pub ticked: Option<bool>,
    /// Only actions with a [`Note`], or only those without one.
    pub noted: Option<bool>,
    /// Only actions on this path key within the backup's location and beneath it, including files
    /// that move out of it.
    pub under: Option<String>,
}

impl ActionFilter {
    /// Sets [`ActionFilter::kinds`].
    #[must_use]
    pub fn kinds(mut self, kinds: impl IntoIterator<Item = ActionKind>) -> Self {
        self.kinds = kinds.into_iter().collect();
        self
    }

    /// Sets [`ActionFilter::statuses`].
    #[must_use]
    pub fn statuses(mut self, statuses: impl IntoIterator<Item = ActionStatus>) -> Self {
        self.statuses = statuses.into_iter().collect();
        self
    }

    /// Sets [`ActionFilter::side`].
    #[must_use]
    pub fn side(mut self, side: usize) -> Self {
        self.side = Some(side);
        self
    }

    /// Sets [`ActionFilter::ticked`].
    #[must_use]
    pub fn ticked(mut self, ticked: bool) -> Self {
        self.ticked = Some(ticked);
        self
    }

    /// Sets [`ActionFilter::noted`].
    #[must_use]
    pub fn noted(mut self, noted: bool) -> Self {
        self.noted = Some(noted);
        self
    }

    /// Sets [`ActionFilter::under`]; empty for everything.
    #[must_use]
    pub fn under(mut self, prefix: impl Into<String>) -> Self {
        self.under = Some(prefix.into()).filter(|prefix| !prefix.is_empty());
        self
    }
}

/// The actions [`Plans::tick`] changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// The actions that [`Plans::actions`] returns for this filter.
    Matching(ActionFilter),
    /// Single actions, by [`Action::id`]. Ids of other plans are ignored.
    Actions(Vec<i64>),
}

/// The plans of a catalog.
#[derive(Debug)]
pub struct Plans {
    catalog: Catalog,
    conn: Connection,
}

impl Plans {
    /// Opens the plans of `catalog` on their own connection.
    ///
    /// # Errors
    ///
    /// A database error if the catalog cannot be opened.
    pub fn open(catalog: &Catalog) -> Result<Self, PlanError> {
        Ok(Self {
            catalog: catalog.clone(),
            conn: catalog.connect()?,
        })
    }

    /// Plans, newest first.
    ///
    /// # Errors
    ///
    /// A database error, or [`CatalogError::Corrupt`] for an invalid cursor or unreadable rows.
    pub fn list(&self, page: &Page) -> Result<PageOf<PlanInfo>, PlanError> {
        let after = parse_cursor(page)?.unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM plans WHERE id < ?1 ORDER BY id DESC LIMIT ?2 OFFSET ?3",
        )?;
        let ids = stmt
            .query_map(
                params![after, page.effective_limit(), page.skip()?],
                |row| row.get(0),
            )?
            .collect::<Result<Vec<i64>, _>>()?;
        let items = ids
            .into_iter()
            .map(|id| self.get(PlanId(id)))
            .collect::<Result<Vec<_>, _>>()?;
        let next = next_cursor(&items, page, |plan| plan.id.to_string());
        Ok(PageOf { items, next })
    }

    /// Plans, newest first, without their totals: those take a while to add up for large plans.
    ///
    /// # Errors
    ///
    /// Like [`Plans::list`].
    pub fn headers(&self, page: &Page) -> Result<PageOf<PlanHeader>, PlanError> {
        let after = parse_cursor(page)?.unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare_cached(
            "SELECT p.id, p.created_at, status, finished_at, closed, j.id, j.name
             FROM plans p LEFT JOIN jobs j ON j.id = p.job_id
             WHERE p.id < ?1 ORDER BY p.id DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = stmt.query_map(
            params![after, page.effective_limit(), page.skip()?],
            |row| {
                Ok((
                    PlanId(row.get(0)?),
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get(4)?,
                    job_from_row(row, 5)?,
                ))
            },
        )?;
        let items = rows
            .map(|row| {
                let (id, created_at, status, finished_at, closed, job) = row?;
                Ok(PlanHeader {
                    id,
                    created_at: ms_to_system_time(created_at),
                    status: status.parse()?,
                    finished_at: finished_at.map(ms_to_system_time),
                    sides: self.sides(id)?,
                    job,
                    closed,
                })
            })
            .collect::<Result<Vec<_>, PlanError>>()?;
        let next = next_cursor(&items, page, |plan| plan.id.to_string());
        Ok(PageOf { items, next })
    }

    /// How many plans there are, whatever their status.
    ///
    /// # Errors
    ///
    /// A database error.
    pub fn total(&self) -> Result<u64, PlanError> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM plans", [], |row| row.get(0))?)
    }

    /// The plan `id` with its sides and totals.
    ///
    /// # Errors
    ///
    /// [`PlanError::NotFound`], a database error, or [`CatalogError::Corrupt`] for unreadable
    /// rows.
    pub fn get(&self, id: PlanId) -> Result<PlanInfo, PlanError> {
        let (created_at, status, run_id, finished_at, hash_algo, permissions, closed, job) = self
            .conn
            .prepare_cached(
                "SELECT p.created_at, status, run_id, finished_at, hash_algo, p.permissions, closed,
                     j.id, j.name
                 FROM plans p LEFT JOIN jobs j ON j.id = p.job_id WHERE p.id = ?1",
            )?
            .query_row([id.0], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    job_from_row(row, 7)?,
                ))
            })
            .optional()?
            .ok_or(PlanError::NotFound(id))?;
        Ok(PlanInfo {
            id,
            created_at: ms_to_system_time(created_at),
            status: status.parse()?,
            run_id,
            finished_at: finished_at.map(ms_to_system_time),
            hash_algo: parse_algo(id, &hash_algo)?,
            permissions,
            sides: self.sides(id)?,
            totals: self.totals(id)?,
            job,
            closed,
        })
    }

    /// A page of the actions of plan `id` matching `filter`, in the order they are applied.
    ///
    /// # Errors
    ///
    /// [`PlanError::NotFound`], a database error, or [`CatalogError::Corrupt`] for an invalid
    /// cursor, a page with both a cursor and an offset, or unreadable rows.
    pub fn actions(
        &self,
        id: PlanId,
        filter: &ActionFilter,
        page: &Page,
    ) -> Result<PageOf<Action>, PlanError> {
        let skip = page.skip()?;
        let after = parse_cursor(page)?.unwrap_or(-1);
        let context = self.context(id)?;
        let Some((condition, mut values)) = conditions(id, filter) else {
            return Ok(PageOf {
                items: Vec::new(),
                next: None,
            });
        };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ACTION_COLUMNS} FROM plan_actions
             WHERE {condition} AND seq > ? ORDER BY seq LIMIT ? OFFSET ?"
        ))?;
        values.extend([
            Value::from(after),
            Value::from(page.effective_limit()),
            Value::from(skip),
        ]);
        let raw = stmt
            .query_map(params_from_iter(values), RawAction::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let next = next_cursor(&raw, page, |action| action.seq.to_string());
        let items = raw
            .into_iter()
            .map(|action| action.into_action(&context))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PageOf { items, next })
    }

    /// How many actions of plan `id` match `filter`.
    ///
    /// # Errors
    ///
    /// [`PlanError::NotFound`] or a database error.
    pub fn count(&self, id: PlanId, filter: &ActionFilter) -> Result<u64, PlanError> {
        self.context(id)?;
        let Some((condition, values)) = conditions(id, filter) else {
            return Ok(0);
        };
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT count(*) FROM plan_actions WHERE {condition}"
            ))?
            .query_row(params_from_iter(values), |row| row.get(0))?)
    }

    /// Up to `limit` actions on one backup that undoing the plan has to look at, newest first,
    /// with their positions; only those before the position `before`.
    #[cfg(feature = "exec")]
    pub(crate) fn undoable(
        &self,
        id: PlanId,
        side: usize,
        before: i64,
        limit: u32,
    ) -> Result<Vec<(i64, Action)>, PlanError> {
        let context = self.context(id)?;
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ACTION_COLUMNS} FROM plan_actions
             WHERE plan_id = ?1 AND {} AND dst_side = ?2 AND seq < ?3 ORDER BY seq DESC LIMIT ?4",
            journal::UNDOABLE
        ))?;
        let rows = stmt.query_map(params![id.0, side, before, limit], RawAction::from_row)?;
        rows.map(|raw| {
            let raw = raw?;
            Ok((raw.seq, raw.into_action(&context)?))
        })
        .collect()
    }

    /// Ticks or unticks the `selection` of a draft and returns how many actions changed.
    /// [`ActionKind::Problem`] is never ticked.
    ///
    /// # Errors
    ///
    /// [`PlanError::NotFound`], [`PlanError::NotDraft`], or a database error.
    pub fn tick(&self, id: PlanId, selection: &Selection, ticked: bool) -> Result<u64, PlanError> {
        let tx = self.edit(id)?;
        let update = |condition: &str, values: Vec<Value>| -> Result<u64, PlanError> {
            let mut stmt = tx.prepare_cached(&format!(
                "UPDATE plan_actions SET ticked = ?
                 WHERE ticked != ? AND kind != 'problem' AND {condition}"
            ))?;
            let ticks = [Value::from(ticked), Value::from(ticked)];
            Ok(stmt.execute(params_from_iter(ticks.into_iter().chain(values)))? as u64)
        };
        let mut changed = 0;
        match selection {
            Selection::Matching(filter) => {
                if let Some((condition, values)) = conditions(id, filter) {
                    changed += update(&condition, values)?;
                }
            }
            Selection::Actions(ids) => {
                for &action in ids {
                    changed += update("plan_id = ? AND id = ?", vec![id.0.into(), action.into()])?;
                }
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Throws a draft away. The plan stays listed as [`PlanStatus::Discarded`], without actions.
    ///
    /// # Errors
    ///
    /// [`PlanError::NotFound`], [`PlanError::NotDraft`], or a database error.
    pub fn discard(&self, id: PlanId) -> Result<(), PlanError> {
        let tx = self.edit(id)?;
        tx.execute("DELETE FROM plan_actions WHERE plan_id = ?1", [id.0])?;
        tx.execute(
            "UPDATE plans SET status = ?2 WHERE id = ?1",
            params![id.0, PlanStatus::Discarded.name()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A write transaction in which plan `id` is a draft.
    fn edit(&self, id: PlanId) -> Result<Transaction<'_>, PlanError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let status: String = tx
            .query_row("SELECT status FROM plans WHERE id = ?1", [id.0], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(PlanError::NotFound(id))?;
        if status.parse::<PlanStatus>()? != PlanStatus::Draft {
            return Err(PlanError::NotDraft(id));
        }
        Ok(tx)
    }

    fn context(&self, id: PlanId) -> Result<Context, PlanError> {
        let algo: String = self
            .conn
            .prepare_cached("SELECT hash_algo FROM plans WHERE id = ?1")?
            .query_row([id.0], |row| row.get(0))
            .optional()?
            .ok_or(PlanError::NotFound(id))?;
        Ok(Context {
            hash_algo: parse_algo(id, &algo)?,
            encodings: self
                .sides(id)?
                .iter()
                .map(|side| side.subpath.encoding())
                .collect(),
        })
    }

    fn sides(&self, id: PlanId) -> Result<Vec<PlanSide>, PlanError> {
        // The current label, so a renamed location is found under its new name.
        let mut stmt = self.conn.prepare_cached(
            "SELECT location_id, coalesce(l.label, s.label), s.root_raw, s.path_encoding,
                 subpath_raw, role
             FROM plan_sides s LEFT JOIN locations l ON l.id = s.location_id
             WHERE plan_id = ?1 ORDER BY side_index",
        )?;
        let rows = stmt.query_map([id.0], |row| {
            Ok((
                row.get::<_, Option<i64>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Vec<u8>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        rows.map(|row| {
            let (location, label, root, encoding, subpath, role) = row?;
            let encoding: PathEncoding = encoding
                .parse()
                .map_err(|_| CatalogError::Corrupt(format!("path encoding in plan {id}")))?;
            Ok(PlanSide {
                location: location.map(LocationId),
                label,
                root: strip_verbatim(&display_raw(encoding, &root)).to_owned(),
                subpath: stored_path(encoding, subpath)?,
                role: role.parse()?,
            })
        })
        .collect()
    }

    fn totals(&self, id: PlanId) -> Result<Vec<PlanTotals>, PlanError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT dst_side, kind, count(*), sum(bytes), sum(ticked), sum(bytes * ticked),
                 count(note), count(note) FILTER (WHERE ticked)
             FROM (SELECT seq, dst_side, kind, ticked, note, coalesce(src_size, old_size, 0) AS bytes
                   FROM plan_actions WHERE plan_id = ?1)
             GROUP BY dst_side, kind ORDER BY dst_side, min(seq)",
        )?;
        let rows = stmt.query_map([id.0], |row| {
            Ok((
                row.get(0)?,
                row.get::<_, String>(1)?,
                ActionTotals {
                    actions: row.get(2)?,
                    bytes: row.get(3)?,
                    ticked: row.get(4)?,
                    ticked_bytes: row.get(5)?,
                    noted: row.get(6)?,
                    noted_ticked: row.get(7)?,
                },
            ))
        })?;
        rows.map(|row| {
            let (side, kind, totals) = row?;
            Ok(PlanTotals {
                side,
                kind: kind.parse()?,
                totals,
            })
        })
        .collect()
    }
}

/// The id and name of a saved comparison from two columns starting at `first`.
fn job_from_row(
    row: &rusqlite::Row<'_>,
    first: usize,
) -> rusqlite::Result<Option<(JobId, String)>> {
    let id: Option<i64> = row.get(first)?;
    let name: Option<String> = row.get(first + 1)?;
    Ok(id.map(JobId::from_i64).zip(name))
}

/// What is needed to read a plan's actions besides their rows.
struct Context {
    hash_algo: HashAlgo,
    encodings: Vec<PathEncoding>,
}

impl Context {
    fn path(&self, side: usize, raw: Vec<u8>) -> Result<RelPath, CatalogError> {
        let encoding = self
            .encodings
            .get(side)
            .ok_or_else(|| CatalogError::Corrupt(format!("plan side {side}")))?;
        stored_path(*encoding, raw)
    }

    fn state(&self, raw: RawState) -> Result<Option<FileState>, CatalogError> {
        let Some(size) = raw.size else {
            return Ok(None);
        };
        Ok(Some(FileState {
            size,
            mtime_ns: raw.mtime_ns,
            digest: raw
                .digest
                .map(|bytes| Digest::from_bytes(self.hash_algo, &bytes))
                .transpose()
                .map_err(|e| CatalogError::Corrupt(e.to_string()))?,
        }))
    }
}

const ACTION_COLUMNS: &str = "id, seq, kind, ticked, note, status, detail, \
     src_side, src_path_raw, src_size, src_mtime_ns, src_digest, \
     dst_side, dst_path_raw, new_size, new_mtime_ns, new_digest, \
     old_size, old_mtime_ns, old_digest";

struct RawState {
    size: Option<u64>,
    mtime_ns: Option<i64>,
    digest: Option<Vec<u8>>,
}

impl RawState {
    /// Reads size, modification time and digest from three columns starting at `first`.
    fn from_row(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            size: row.get(first)?,
            mtime_ns: row.get(first + 1)?,
            digest: row.get(first + 2)?,
        })
    }
}

struct RawAction {
    id: i64,
    seq: i64,
    kind: String,
    ticked: bool,
    note: Option<String>,
    status: String,
    detail: Option<String>,
    source: Option<(usize, Vec<u8>)>,
    source_state: RawState,
    target: (usize, Vec<u8>),
    target_state: RawState,
    old: RawState,
}

impl RawAction {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let source_side: Option<usize> = row.get(7)?;
        let source_path: Option<Vec<u8>> = row.get(8)?;
        Ok(Self {
            id: row.get(0)?,
            seq: row.get(1)?,
            kind: row.get(2)?,
            ticked: row.get(3)?,
            note: row.get(4)?,
            status: row.get(5)?,
            detail: row.get(6)?,
            source: source_side.zip(source_path),
            source_state: RawState::from_row(row, 9)?,
            target: (row.get(12)?, row.get(13)?),
            target_state: RawState::from_row(row, 14)?,
            old: RawState::from_row(row, 17)?,
        })
    }

    fn into_action(self, context: &Context) -> Result<Action, PlanError> {
        let source_state = context.state(self.source_state)?;
        let source = match self.source {
            Some((side, raw)) => Some(FileRef {
                side,
                path: context.path(side, raw)?,
                state: source_state,
            }),
            None => None,
        };
        let (side, raw) = self.target;
        Ok(Action {
            id: self.id,
            kind: self.kind.parse()?,
            ticked: self.ticked,
            note: self.note.map(|note| note.parse()).transpose()?,
            status: self.status.parse()?,
            source,
            target: FileRef {
                side,
                path: context.path(side, raw)?,
                state: context.state(self.target_state)?,
            },
            old: context.state(self.old)?,
            detail: self.detail,
        })
    }
}

/// The SQL condition for the actions of plan `id` that match `filter`, with its values; `None` if
/// none can match.
fn conditions(id: PlanId, filter: &ActionFilter) -> Option<(String, Vec<Value>)> {
    let mut sql = "plan_id = ?".to_owned();
    let mut values = vec![Value::from(id.0)];
    sql.push_str(&any_of("kind", filter.kinds.iter().map(|k| k.name())));
    sql.push_str(&any_of("status", filter.statuses.iter().map(|s| s.name())));
    if let Some(side) = filter.side {
        sql.push_str(" AND dst_side = ?");
        values.push(i64::try_from(side).ok()?.into());
    }
    if let Some(ticked) = filter.ticked {
        sql.push_str(" AND ticked = ?");
        values.push(ticked.into());
    }
    match filter.noted {
        Some(true) => sql.push_str(" AND note IS NOT NULL"),
        Some(false) => sql.push_str(" AND note IS NULL"),
        None => {}
    }
    if let Some(prefix) = &filter.under {
        sql.push_str(
            " AND (dst_path_raw = ? OR (dst_path_raw >= ? AND dst_path_raw < ?)
               OR (kind = 'move' AND (src_path_raw = ?
                   OR (src_path_raw >= ? AND src_path_raw < ?))))",
        );
        let range = beneath(prefix)?;
        values.extend(range.iter().chain(&range).cloned().map(Value::from));
    }
    Some((sql, values))
}

/// The path with the key `prefix`, and the bounds of the paths beneath it; `None` if nothing can
/// have that key.
fn beneath(prefix: &str) -> Option<[Vec<u8>; 3]> {
    let raw = raw_from_escaped(prefix)?;
    let from = [raw.as_slice(), b"/"].concat();
    // `0` is the byte after `/`.
    let to = [raw.as_slice(), b"0"].concat();
    Some([raw, from, to])
}

/// `AND column IN (…)` for stable names, or nothing without any.
fn any_of(column: &str, names: impl IntoIterator<Item = &'static str>) -> String {
    let list: Vec<String> = names.into_iter().map(|name| format!("'{name}'")).collect();
    if list.is_empty() {
        String::new()
    } else {
        format!(" AND {column} IN ({})", list.join(", "))
    }
}

fn parse_cursor(page: &Page) -> Result<Option<i64>, CatalogError> {
    page.after
        .as_ref()
        .map(Cursor::as_str)
        .map(str::parse)
        .transpose()
        .map_err(|_| CatalogError::Corrupt("invalid cursor".into()))
}

fn parse_algo(id: PlanId, name: &str) -> Result<HashAlgo, CatalogError> {
    name.parse()
        .map_err(|_| CatalogError::Corrupt(format!("hash algorithm of plan {id}")))
}

fn stored_path(encoding: PathEncoding, raw: Vec<u8>) -> Result<RelPath, CatalogError> {
    RelPath::from_raw(encoding, raw).map_err(|e| CatalogError::Corrupt(e.to_string()))
}
