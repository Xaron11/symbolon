//! Making a plan from a comparison (ADR-0028).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::{ActionKind, Note, PlanError, PlanId, Plans, Role, stored_path};
use crate::catalog::{CatalogError, LocationRoot, Whereabouts, now_ms};
use crate::compare::{
    Category, Cell, CompareError, Comparison, Row, RowFilter, RowOrder, SideInfo,
};
use crate::hash::HashAlgo;
use crate::ignore_set::IgnoreSet;
use crate::job::JobId;
use crate::pathkey::{KeyOptions, PathKey, RelPath, raw_from_escaped};
use crate::query::Page;
use crate::source::EntryKind;
use crate::source::reserved::is_reserved_path;

const ROWS_PER_PAGE: u32 = 1_000;

/// What to do with a group of actions when making a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tick {
    /// List them ticked.
    Ticked,
    /// List them unticked.
    Unticked,
    /// Leave them out.
    Omit,
}

/// How [`Plans::create`] treats each group of differences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlanOptions {
    /// Files and empty directories a backup does not have.
    pub new_files: Tick,
    /// Files with other content in a backup, and files that moved.
    pub changed: Tick,
    /// Files only a backup has.
    pub extra: Tick,
    /// Give copies the permissions of the source file. Off by default, because they often mean
    /// nothing where a backup is read. Differences in permissions alone are not planned.
    pub permissions: bool,
}

/// Which rows of a comparison [`Plans::create_from`] plans.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PlanRows {
    /// Every row.
    #[default]
    All,
    /// The rows that match a filter.
    Matching(RowFilter),
    /// The rows with these keys ([`Row::key`]). A file that moved away and another that took its
    /// place share a key, and are both planned.
    Keys(HashSet<String>),
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            new_files: Tick::Ticked,
            changed: Tick::Ticked,
            extra: Tick::Unticked,
            permissions: false,
        }
    }
}

impl Plans {
    /// Makes a plan that brings the backups of `cmp` in line with its source, and stores it as
    /// a draft. `roles` has one role per side of the comparison: one source, at least one
    /// backup, and any number of sides that are only compared.
    ///
    /// Files are compared as in `cmp`, so differences it leaves open become
    /// [`ActionKind::Problem`]s; hash first to avoid them ([`Comparison::hash_needs`]). A backup
    /// file that is newer than the source's, or that changed since Symbolon wrote it, is never
    /// ticked, and one the source's last scan could not read is a problem, not a removal. Empty
    /// directories only a backup has, and Symbolon's own files, are left out. So is what a
    /// location's own ignore patterns keep out of the catalog: nothing is planned as removed for
    /// missing in a source that ignores it, or as new in a backup that ignores it.
    ///
    /// # Errors
    ///
    /// - [`PlanError::Roles`] if `roles` does not fit, or two sides overlap.
    /// - [`PlanError::CannotRead`] or [`PlanError::CannotWrite`] if the files of the source or a
    ///   backup are not on this computer.
    /// - [`PlanError::NeverScanned`] or [`PlanError::LooksUnmounted`] if what the catalog knows
    ///   about the source or a backup cannot be relied on.
    /// - [`PlanError::SourceEmpty`] if nothing is recorded beneath the source side.
    /// - [`PlanError::NothingToPlan`] if there would be no actions.
    /// - [`PlanError::Compare`], [`PlanError::Catalog`] or a database error.
    pub fn create(
        &self,
        cmp: &Comparison,
        roles: &[Role],
        options: PlanOptions,
    ) -> Result<PlanId, PlanError> {
        self.create_from(cmp, &PlanRows::All, roles, options)
    }

    /// Like [`Plans::create`], but only for some rows of the comparison. Clashes are still found
    /// in all of it, so a file that has no place in the backup is a problem either way.
    ///
    /// # Errors
    ///
    /// Like [`Plans::create`].
    pub fn create_from(
        &self,
        cmp: &Comparison,
        rows: &PlanRows,
        roles: &[Role],
        options: PlanOptions,
    ) -> Result<PlanId, PlanError> {
        let planner = self.planner(cmp, roles, options)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let id = planner.store(&tx, cmp, rows, None)?;
        let any: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM plan_actions WHERE plan_id = ?1)",
            [id.get()],
            |row| row.get(0),
        )?;
        if !any {
            return Err(PlanError::NothingToPlan);
        }
        tx.commit()?;
        Ok(id)
    }

    /// Checks the sides and reads what planning needs besides the rows.
    pub(super) fn planner(
        &self,
        cmp: &Comparison,
        roles: &[Role],
        options: PlanOptions,
    ) -> Result<Planner, PlanError> {
        let sides = self.check_sides(cmp.sides(), roles, cmp.options().keys)?;
        Ok(Planner {
            keys: cmp.options().keys,
            assume_equal_within: cmp
                .options()
                .assume_equal_within
                .map(|tolerance| i64::try_from(tolerance.as_nanos()).unwrap_or(i64::MAX)),
            hash_algo: cmp
                .sides()
                .first()
                .map_or(HashAlgo::Blake3, |side| side.hash_algo),
            options,
            clashes: clashes(cmp, &sides)?,
            folders: self.folders(&sides, cmp.options().keys)?,
            unread: self.unread(&sides, cmp.options().keys)?,
            sides,
        })
    }

    /// The sides with what planning needs, once they are known to fit.
    fn check_sides(
        &self,
        infos: &[SideInfo],
        roles: &[Role],
        keys: KeyOptions,
    ) -> Result<Vec<PlannedSide>, PlanError> {
        if roles.len() != infos.len() {
            return Err(PlanError::Roles(format!(
                "{} roles for {} sides",
                roles.len(),
                infos.len()
            )));
        }
        let count = |role| roles.iter().filter(|r| **r == role).count();
        if count(Role::Source) != 1 || count(Role::Backup) == 0 {
            return Err(PlanError::Roles(
                "a plan needs one source and at least one backup".to_owned(),
            ));
        }
        let mut sides = Vec::with_capacity(infos.len());
        for (info, &role) in infos.iter().zip(roles) {
            let subpath = raw_from_escaped(&info.side.subpath)
                .ok_or_else(|| CatalogError::Corrupt(format!("subpath of {}", info.side)))?;
            let subpath = stored_path(info.path_encoding, subpath)?;
            let (dir, patterns) = match role {
                Role::CompareOnly => (None, Vec::new()),
                Role::Source | Role::Backup => {
                    let (dir, patterns) = self.check_location(info, role, &subpath)?;
                    (Some(dir), patterns)
                }
            };
            let mut ignored = Vec::new();
            if !patterns.is_empty() {
                let exact = KeyOptions::default();
                ignored.push(IgnoreSet::new(&patterns, exact).map_err(CompareError::from)?);
                // The comparison may match a backup file with a source path in another spelling.
                // Both forms count, as a `!pattern` can make the relaxed one ignore less.
                if role == Role::Source && keys != exact {
                    ignored.push(IgnoreSet::new(&patterns, keys).map_err(CompareError::from)?);
                }
            }
            sides.push(PlannedSide {
                role,
                location_id: info.location_id,
                name: info.side.to_string(),
                label: info.side.label.clone(),
                subpath,
                dir,
                ignored,
            });
        }
        let dirs: Vec<_> = sides
            .iter()
            .filter_map(|side| Some((side.name.clone(), side.dir.clone()?)))
            .collect();
        if let Some((a, b)) = overlapping(&dirs) {
            return Err(PlanError::Roles(format!("{a} and {b} overlap")));
        }
        Ok(sides)
    }

    /// The directory a source or backup stands for and its location's ignore patterns, once its
    /// catalog entries can be relied on.
    fn check_location(
        &self,
        info: &SideInfo,
        role: Role,
        subpath: &RelPath,
    ) -> Result<(PathBuf, Vec<String>), PlanError> {
        let label = info.side.label.clone();
        let location = self.catalog.location(&label)?;
        let dir = match &location.root {
            LocationRoot::Local(root) => subpath.to_native(root).ok(),
            _ => None,
        };
        let Some(dir) = dir else {
            return Err(match role {
                Role::Backup => PlanError::CannotWrite { label },
                Role::Source | Role::CompareOnly => PlanError::CannotRead { label },
            });
        };
        let scanned: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM scans WHERE location_id = ?1 AND status = 'completed')",
            [info.location_id],
            |row| row.get(0),
        )?;
        if !scanned {
            return Err(PlanError::NeverScanned { label });
        }
        if let Whereabouts::LooksUnmounted { root } = self.catalog.locate_location(&location)? {
            return Err(PlanError::LooksUnmounted { label, root });
        }
        let prefix = &info.side.subpath;
        let recorded: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM entries WHERE location_id = ?1
                 AND (?2 = '' OR (path_key > ?2 || '/' AND path_key < ?2 || '0')))",
            params![info.location_id, prefix],
            |row| row.get(0),
        )?;
        if role == Role::Source && !recorded {
            return Err(PlanError::SourceEmpty {
                side: info.side.to_string(),
            });
        }
        Ok((dir, location.ignore_patterns))
    }
}

impl Plans {
    /// Per side, the backup's folders by normalized path relative to the side, in every spelling
    /// it has. Empty when matching is exact, as then no two spellings are the same folder.
    fn folders(&self, sides: &[PlannedSide], keys: KeyOptions) -> Result<Vec<Folders>, PlanError> {
        let mut folders = vec![Folders::new(); sides.len()];
        if keys == KeyOptions::default() {
            return Ok(folders);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT rel_path_raw FROM entries WHERE location_id = ?1 AND kind = 'dir'",
        )?;
        for (side, folders) in sides.iter().zip(&mut folders) {
            if side.role != Role::Backup {
                continue;
            }
            let rows = stmt.query_map([side.location_id], |row| row.get::<_, Vec<u8>>(0))?;
            for raw in rows {
                let raw = raw?;
                if let Some(rest) = beneath(&side.subpath, &raw) {
                    let relative = stored_path(side.subpath.encoding(), rest.to_vec())?;
                    folders
                        .entry(relative.key().normalized(keys))
                        .or_default()
                        .push(rest.to_vec());
                }
            }
        }
        Ok(folders)
    }

    /// What the source's last completed scan could not read. Entries beneath such a path are
    /// missing from the catalog as if they had been deleted.
    fn unread(&self, sides: &[PlannedSide], keys: KeyOptions) -> Result<Unread, PlanError> {
        let mut unread = Unread::default();
        let Some(source) = sides.iter().find(|side| side.role == Role::Source) else {
            return Ok(unread);
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT rel_path_raw FROM scan_warnings WHERE scan_id =
                 (SELECT max(id) FROM scans WHERE location_id = ?1 AND status = 'completed')",
        )?;
        let rows = stmt.query_map([source.location_id], |row| row.get::<_, Option<Vec<u8>>>(0))?;
        for raw in rows {
            let encoding = source.subpath.encoding();
            let path = stored_path(encoding, raw?.unwrap_or_default())?;
            if path == source.subpath || beneath(&path, source.subpath.as_bytes()).is_some() {
                unread.everything = true;
            } else if let Some(rest) = beneath(&source.subpath, path.as_bytes()) {
                let relative = stored_path(encoding, rest.to_vec())?;
                unread.paths.insert(relative.key().normalized(keys));
            }
        }
        Ok(unread)
    }
}

/// The names of the first two directories of which one contains the other.
pub(crate) fn overlapping(dirs: &[(String, PathBuf)]) -> Option<(&str, &str)> {
    dirs.iter().enumerate().find_map(|(i, (a, x))| {
        let (b, _) = dirs
            .iter()
            .skip(i + 1)
            .find(|(_, y)| x.starts_with(y) || y.starts_with(x))?;
        Some((a.as_str(), b.as_str()))
    })
}

/// Raw relative paths of folders by their normalized key.
type Folders = HashMap<String, Vec<Vec<u8>>>;

/// Normalized paths relative to the source side that its scan could not read.
#[derive(Default)]
struct Unread {
    /// The side itself, or something the scan did not name.
    everything: bool,
    paths: HashSet<String>,
}

impl Unread {
    fn covers(&self, key: &str) -> bool {
        self.everything
            || (!self.paths.is_empty()
                && (self.paths.contains(key)
                    || ancestors(key).any(|folder| self.paths.contains(folder))))
    }
}

/// The folders above `path`, outermost first.
fn ancestors(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.match_indices('/')
        .filter_map(|(end, _)| path.get(..end))
}

/// `path` relative to the folder `folder`; `None` if it is not beneath it.
fn beneath<'a>(folder: &RelPath, path: &'a [u8]) -> Option<&'a [u8]> {
    if path.is_empty() {
        return None;
    }
    if folder.is_root() {
        return Some(path);
    }
    path.strip_prefix(folder.as_bytes())?.strip_prefix(b"/")
}

struct PlannedSide {
    role: Role,
    location_id: i64,
    /// The side as the user wrote it.
    name: String,
    label: String,
    subpath: RelPath,
    /// `None` for a side that is only compared.
    dir: Option<PathBuf>,
    /// What the location's own ignore patterns keep out of the catalog: what any of these matches.
    ignored: Vec<IgnoreSet>,
}

impl PlannedSide {
    /// Whether the location never records `key`, a path relative to its root.
    fn ignores(&self, key: &PathKey, is_dir: bool) -> bool {
        self.ignored.iter().any(|set| set.matches(key, is_dir))
    }
}

/// One action before it is stored.
struct Draft<'a> {
    kind: ActionKind,
    ticked: bool,
    note: Option<Note>,
    source: Option<&'a Cell>,
    target: RelPath,
    old: Option<&'a Cell>,
}

impl<'a> Draft<'a> {
    fn problem(
        note: Note,
        source: Option<&'a Cell>,
        target: RelPath,
        old: Option<&'a Cell>,
    ) -> Self {
        Self {
            kind: ActionKind::Problem,
            ticked: false,
            note: Some(note),
            source,
            target,
            old,
        }
    }
}

/// How two files of the same path relate.
enum Content {
    Equal,
    Different,
    Unknown,
}

pub(super) struct Planner {
    sides: Vec<PlannedSide>,
    keys: KeyOptions,
    assume_equal_within: Option<i64>,
    hash_algo: HashAlgo,
    options: PlanOptions,
    /// Per side, normalized paths that are a directory in the source and something else there.
    clashes: Vec<HashSet<String>>,
    /// Per side, the folders a relaxed match may find under another spelling.
    folders: Vec<Folders>,
    unread: Unread,
}

/// Where a source entry belongs in a backup.
struct Target {
    path: RelPath,
    /// A folder above it exists in several spellings, none of them the source's.
    ambiguous: bool,
}

impl Planner {
    /// Stores a draft with the actions for `rows`, which may be none. The plan of a saved
    /// comparison also keeps the proposed ticks, to tell later which ones a person changed.
    pub(super) fn store(
        &self,
        tx: &Transaction<'_>,
        cmp: &Comparison,
        rows: &PlanRows,
        job: Option<JobId>,
    ) -> Result<PlanId, PlanError> {
        let id = insert_plan(
            tx,
            self.hash_algo,
            self.options.permissions,
            &self.sides,
            job,
        )?;
        // Rows come in the comparison's order; the actions get theirs once all are known.
        tx.execute_batch(
            "DROP TABLE IF EXISTS temp.new_actions;
             CREATE TEMP TABLE new_actions AS SELECT 0 AS rank, * FROM main.plan_actions LIMIT 0;",
        )?;
        match rows {
            PlanRows::All => {
                for_each_row(cmp, &RowFilter::default(), |row| self.plan(tx, row))?;
            }
            PlanRows::Matching(filter) => {
                for_each_row(cmp, filter, |row| self.plan(tx, row))?;
            }
            PlanRows::Keys(keys) => for_each_row(cmp, &RowFilter::default(), |row| {
                if keys.contains(&row.key) {
                    self.plan(tx, row)?;
                }
                Ok(())
            })?,
        }
        tx.execute(
            "INSERT INTO main.plan_actions
                 (plan_id, seq, kind, ticked, proposed, note, src_side, src_path_raw, src_size,
                  src_mtime_ns, src_digest, dst_side, dst_path_raw, old_size, old_mtime_ns,
                  old_digest)
             SELECT ?1, row_number() OVER (ORDER BY rank, dst_path_raw, dst_side, src_path_raw) - 1,
                  kind, ticked, CASE WHEN ?2 AND kind != 'problem' THEN ticked END, note, src_side,
                  src_path_raw, src_size, src_mtime_ns, src_digest, dst_side, dst_path_raw,
                  old_size, old_mtime_ns, old_digest
             FROM temp.new_actions",
            params![id.get(), job.is_some()],
        )?;
        tx.execute_batch("DROP TABLE temp.new_actions")?;
        Ok(id)
    }

    /// Stores the actions `row` needs on each backup.
    fn plan(&self, tx: &Transaction<'_>, row: &Row) -> Result<(), PlanError> {
        let source: Vec<&Cell> = row
            .cells
            .iter()
            .filter(|cell| self.role(cell.side) == Some(Role::Source))
            .collect();
        for (index, side) in self.sides.iter().enumerate() {
            if side.role != Role::Backup {
                continue;
            }
            let backup: Vec<&Cell> = row.cells.iter().filter(|c| c.side == index).collect();
            let drafts = if matches!(row.category, Category::Moved | Category::Renamed) {
                self.same_content(tx, index, &source, &backup)?
            } else {
                self.same_path(tx, index, &source, &backup)?
            };
            for draft in drafts {
                insert_action(tx, index, &self.under_clash(index, draft))?;
            }
        }
        Ok(())
    }

    fn role(&self, side: usize) -> Option<Role> {
        self.sides.get(side).map(|side| side.role)
    }

    /// Actions for entries that share a path.
    fn same_path<'a>(
        &self,
        conn: &Connection,
        index: usize,
        source: &[&'a Cell],
        backup: &[&'a Cell],
    ) -> Result<Vec<Draft<'a>>, PlanError> {
        // Directories sharing a path are one directory.
        let all_dirs = |cells: &[&Cell]| cells.iter().all(|c| c.kind == EntryKind::Dir);
        if !source.is_empty() && !backup.is_empty() && all_dirs(source) && all_dirs(backup) {
            return Ok(Vec::new());
        }
        let mut drafts = Vec::new();
        match (source, backup) {
            ([], _) => {
                for cell in backup {
                    drafts.extend(self.extra(conn, index, cell, None)?);
                }
            }
            ([new], []) => drafts.extend(self.new_entry(index, new)?),
            (_, []) if all_dirs(source) => {
                for cell in source {
                    drafts.extend(self.new_entry(index, cell)?);
                }
            }
            ([new], [old]) => drafts.extend(self.both(conn, index, new, old)?),
            _ => {
                for cell in source {
                    if let Some(target) = self.target(index, cell)? {
                        let old = backup.first().copied();
                        drafts.push(Draft::problem(
                            Note::Collision,
                            Some(cell),
                            target.path,
                            old,
                        ));
                    }
                }
            }
        }
        Ok(drafts)
    }

    /// Actions for files with the same content at different paths.
    fn same_content<'a>(
        &self,
        conn: &Connection,
        index: usize,
        source: &[&'a Cell],
        backup: &[&'a Cell],
    ) -> Result<Vec<Draft<'a>>, PlanError> {
        let keys = |cells: &[&Cell]| -> HashSet<String> {
            cells.iter().map(|c| c.key.normalized(self.keys)).collect()
        };
        let (wanted, present) = (keys(source), keys(backup));
        let mut drafts = Vec::new();
        // Empty files are all alike, and a file the source may still have must stay.
        if let ([new], [old]) = (source, backup)
            && wanted != present
            && new.size > 0
            && !self.unread.covers(&old.key.normalized(self.keys))
            && !self.source_ignores(old)
        {
            if let (Some(ticked), Some(target)) =
                (listed(self.options.changed), self.target(index, new)?)
            {
                drafts.push(if target.ambiguous {
                    Draft::problem(Note::Collision, Some(old), target.path, None)
                } else {
                    Draft {
                        kind: ActionKind::Move,
                        ticked,
                        note: None,
                        source: Some(old),
                        target: target.path,
                        old: None,
                    }
                });
            }
            return Ok(drafts);
        }
        for cell in source {
            if !present.contains(&cell.key.normalized(self.keys)) {
                drafts.extend(self.new_entry(index, cell)?);
            }
        }
        let same_as_source = source.iter().any(|cell| cell.size > 0);
        let note = same_as_source.then_some(Note::SeveralMatches);
        for cell in backup {
            if !wanted.contains(&cell.key.normalized(self.keys)) {
                drafts.extend(self.extra(conn, index, cell, note)?);
            }
        }
        Ok(drafts)
    }

    /// An entry the backup does not have.
    fn new_entry<'a>(&self, index: usize, cell: &'a Cell) -> Result<Option<Draft<'a>>, PlanError> {
        let (Some(ticked), Some(target)) =
            (listed(self.options.new_files), self.target(index, cell)?)
        else {
            return Ok(None);
        };
        let problem = |note, path| Ok(Some(Draft::problem(note, Some(cell), path, None)));
        let kind = match cell.kind {
            EntryKind::Symlink | EntryKind::Other => return problem(Note::Symlink, target.path),
            _ if target.ambiguous => return problem(Note::Collision, target.path),
            EntryKind::File => ActionKind::Copy,
            EntryKind::Dir => ActionKind::CreateDir,
        };
        Ok(Some(Draft {
            kind,
            ticked,
            note: None,
            source: Some(cell),
            target: target.path,
            old: None,
        }))
    }

    /// An entry only the backup has.
    fn extra<'a>(
        &self,
        conn: &Connection,
        index: usize,
        cell: &'a Cell,
        note: Option<Note>,
    ) -> Result<Option<Draft<'a>>, PlanError> {
        let Some(ticked) = listed(self.options.extra) else {
            return Ok(None);
        };
        if cell.kind == EntryKind::Dir
            || is_reserved_path(cell.path.as_bytes())
            || self.source_ignores(cell)
        {
            return Ok(None);
        }
        let problem = |note| {
            let target = cell.path.clone();
            Ok(Some(Draft::problem(note, None, target, Some(cell))))
        };
        if self.unread.covers(&cell.key.normalized(self.keys)) {
            return problem(Note::SourceUnread);
        }
        if cell.kind != EntryKind::File {
            return problem(Note::Symlink);
        }
        let edited = self.edited(conn, index, cell)?;
        Ok(Some(Draft {
            kind: ActionKind::Quarantine,
            ticked: ticked && !edited,
            note: if edited {
                Some(Note::BackupEdited)
            } else {
                note
            },
            source: None,
            target: cell.path.clone(),
            old: Some(cell),
        }))
    }

    /// One entry on each side of the same path.
    fn both<'a>(
        &self,
        conn: &Connection,
        index: usize,
        new: &'a Cell,
        old: &'a Cell,
    ) -> Result<Option<Draft<'a>>, PlanError> {
        if is_reserved_path(old.path.as_bytes()) {
            return Ok(None);
        }
        // The backup's own path: with relaxed matching it may be spelled differently.
        let problem = |note| {
            Ok(Some(Draft::problem(
                note,
                Some(new),
                old.path.clone(),
                Some(old),
            )))
        };
        match (new.kind, old.kind) {
            (EntryKind::File, EntryKind::File) => {}
            (EntryKind::Symlink, EntryKind::Symlink) => {
                return if new.link_target.is_some() && new.link_target == old.link_target {
                    Ok(None)
                } else {
                    problem(Note::Symlink)
                };
            }
            _ => return problem(Note::KindClash),
        }
        match self.content(new, old) {
            Content::Equal => return Ok(None),
            Content::Unknown => return problem(Note::Unverified),
            Content::Different => {}
        }
        let Some(ticked) = listed(self.options.changed) else {
            return Ok(None);
        };
        let note = if self.edited(conn, index, old)? {
            Some(Note::BackupEdited)
        } else if old
            .mtime_ns
            .zip(new.mtime_ns)
            .is_some_and(|(old, new)| old > new)
        {
            Some(Note::BackupNewer)
        } else {
            None
        };
        Ok(Some(Draft {
            kind: ActionKind::Replace,
            ticked: ticked && note.is_none(),
            note,
            source: Some(new),
            target: old.path.clone(),
            old: Some(old),
        }))
    }

    fn content(&self, a: &Cell, b: &Cell) -> Content {
        if let (Some(a), Some(b)) = (&a.digest, &b.digest) {
            return if a == b {
                Content::Equal
            } else {
                Content::Different
            };
        }
        let partials_differ = matches!((&a.partial, &b.partial), (Some(a), Some(b)) if a != b);
        if a.size != b.size || partials_differ {
            return Content::Different;
        }
        let near = a.mtime_ns.zip(b.mtime_ns).zip(self.assume_equal_within);
        if near.is_some_and(|((a, b), within)| a.abs_diff(b) <= within.unsigned_abs()) {
            return Content::Equal;
        }
        Content::Unknown
    }

    /// Whether the backup's file is not what Symbolon last wrote there; `false` if it never did.
    fn edited(&self, conn: &Connection, index: usize, cell: &Cell) -> Result<bool, PlanError> {
        let location = self.sides.get(index).map(|side| side.location_id);
        let written: Option<(Option<u64>, Option<i64>, Vec<u8>)> = conn
            .prepare_cached(
                "SELECT new_size, new_mtime_ns, new_digest
                 FROM main.plan_actions a
                 JOIN main.plan_sides s ON s.plan_id = a.plan_id AND s.side_index = a.dst_side
                 JOIN main.plans p ON p.id = a.plan_id
                 WHERE a.dst_path_raw = ?1 AND s.location_id = ?2 AND p.hash_algo = ?3
                   AND a.status = 'done' AND a.new_digest IS NOT NULL
                 ORDER BY a.id DESC LIMIT 1",
            )?
            .query_row(
                params![cell.path.as_bytes(), location, self.hash_algo.name()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((written_size, mtime_ns, digest)) = written else {
            return Ok(false);
        };
        Ok(cell.digest.as_ref().map_or_else(
            || written_size != Some(cell.size) || mtime_ns != cell.mtime_ns,
            |now| now.as_bytes() != digest,
        ))
    }

    /// Whether the source's location would not have recorded the backup's `cell`, so its absence
    /// there says nothing.
    fn source_ignores(&self, cell: &Cell) -> bool {
        self.sides
            .iter()
            .filter(|side| side.role == Role::Source)
            .any(|side| {
                let folder = side.subpath.key();
                let key = if side.subpath.is_root() {
                    cell.key.clone()
                } else {
                    PathKey::from_stored(format!("{folder}/{}", cell.key))
                };
                side.ignores(&key, cell.kind == EntryKind::Dir)
            })
    }

    /// Where the source's `cell` belongs in the backup `index`; `None` for a path that Symbolon
    /// reserves or that the backup's location ignores.
    fn target(&self, index: usize, cell: &Cell) -> Result<Option<Target>, PlanError> {
        let outside = || CatalogError::Corrupt(format!("path outside its side: {}", cell.path));
        let from = self.sides.get(cell.side).ok_or_else(outside)?;
        let side = self.sides.get(index).ok_or_else(outside)?;
        let relative = beneath(&from.subpath, cell.path.as_bytes()).ok_or_else(outside)?;
        let (relative, ambiguous) = self.respelled(index, cell, relative);
        let mut raw = side.subpath.as_bytes().to_vec();
        if !raw.is_empty() {
            raw.push(b'/');
        }
        raw.extend(relative);
        if is_reserved_path(&raw) {
            return Ok(None);
        }
        let path = stored_path(side.subpath.encoding(), raw)?;
        if side.ignores(&path.key(), cell.kind == EntryKind::Dir) {
            return Ok(None);
        }
        Ok(Some(Target { path, ambiguous }))
    }

    /// `relative` with its folders spelled as the backup spells them, so relaxed matching does
    /// not create a second folder beside one that counts as the same. The flag says that several
    /// spellings exist and none is the source's.
    fn respelled(&self, index: usize, cell: &Cell, relative: &[u8]) -> (Vec<u8>, bool) {
        let unchanged = (relative.to_vec(), false);
        let Some(folders) = self.folders.get(index).filter(|f| !f.is_empty()) else {
            return unchanged;
        };
        let key = cell.key.normalized(self.keys);
        let Some((folder, spellings)) = ancestors(&key)
            .rev()
            .find_map(|folder| folders.get(folder).map(|spellings| (folder, spellings)))
        else {
            return unchanged;
        };
        let depth = folder.split('/').count();
        let names: Vec<&[u8]> = relative.split(|&b| b == b'/').collect();
        let (above, below) = names.split_at(depth.min(names.len()));
        let above = above.join(&b'/');
        match spellings.as_slice() {
            _ if spellings.contains(&above) => unchanged,
            [spelling] => {
                let below = below.join(&b'/');
                ([spelling.as_slice(), &below].join(&b'/'), false)
            }
            _ => (relative.to_vec(), true),
        }
    }

    /// Turns a write below a path that is not a directory in the backup into a problem.
    fn under_clash<'a>(&self, side: usize, draft: Draft<'a>) -> Draft<'a> {
        let writes = matches!(
            draft.kind,
            ActionKind::Copy | ActionKind::CreateDir | ActionKind::Move
        );
        let Some(clashes) = self.clashes.get(side).filter(|c| writes && !c.is_empty()) else {
            return draft;
        };
        let subpath = self.sides.get(side).map_or(0, |side| {
            side.subpath.as_bytes().len() + usize::from(!side.subpath.is_root())
        });
        let raw = draft.target.as_bytes().get(subpath..).unwrap_or_default();
        let Ok(relative) = stored_path(draft.target.encoding(), raw.to_vec()) else {
            return draft;
        };
        let key = relative.key().normalized(self.keys);
        if key
            .match_indices('/')
            .any(|(end, _)| clashes.contains(&key[..end]))
        {
            return Draft::problem(Note::KindClash, draft.source, draft.target, draft.old);
        }
        draft
    }
}

/// Whether a group's actions are ticked; `None` when they are left out.
fn listed(tick: Tick) -> Option<bool> {
    match tick {
        Tick::Ticked => Some(true),
        Tick::Unticked => Some(false),
        Tick::Omit => None,
    }
}

/// Per side, the paths that are a directory in the source but not in that backup.
fn clashes(cmp: &Comparison, sides: &[PlannedSide]) -> Result<Vec<HashSet<String>>, PlanError> {
    let mut clashes = vec![HashSet::new(); sides.len()];
    let filter =
        RowFilter::categories([Category::Different, Category::Collision]).kinds([EntryKind::Dir]);
    for_each_row(cmp, &filter, |row| {
        let is_source = |cell: &Cell| sides.get(cell.side).is_some_and(|s| s.role == Role::Source);
        if row
            .cells
            .iter()
            .any(|c| is_source(c) && c.kind == EntryKind::Dir)
        {
            for cell in row.cells.iter().filter(|c| c.kind != EntryKind::Dir) {
                if let Some(paths) = clashes.get_mut(cell.side) {
                    paths.insert(row.key.clone());
                }
            }
        }
        Ok(())
    })?;
    Ok(clashes)
}

fn for_each_row(
    cmp: &Comparison,
    filter: &RowFilter,
    mut f: impl FnMut(&Row) -> Result<(), PlanError>,
) -> Result<(), PlanError> {
    let mut page = Page::first(ROWS_PER_PAGE);
    loop {
        let rows = cmp.rows(filter, RowOrder::default(), &page)?;
        rows.items.iter().try_for_each(&mut f)?;
        match rows.next {
            Some(cursor) => page = Page::after(cursor, ROWS_PER_PAGE),
            None => return Ok(()),
        }
    }
}

fn insert_plan(
    tx: &Transaction<'_>,
    algo: HashAlgo,
    permissions: bool,
    sides: &[PlannedSide],
    job: Option<JobId>,
) -> Result<PlanId, PlanError> {
    tx.execute(
        "INSERT INTO plans (id, created_at, status, hash_algo, permissions, job_id)
         VALUES (1 + max(coalesce((SELECT max(id) FROM plans), 0),
                     coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'last_plan'), 0)),
             ?1, 'draft', ?2, ?3, ?4)",
        params![now_ms(), algo.name(), permissions, job.map(JobId::get)],
    )?;
    let id = PlanId::from_i64(tx.last_insert_rowid());
    for (index, side) in sides.iter().enumerate() {
        let inserted = tx.execute(
            "INSERT INTO plan_sides
                 (plan_id, side_index, location_id, label, root_raw, path_encoding, subpath_raw, role)
             SELECT ?1, ?2, id, label, root_raw, path_encoding, ?4, ?5
             FROM locations WHERE id = ?3",
            params![
                id.get(),
                index,
                side.location_id,
                side.subpath.as_bytes(),
                side.role.name()
            ],
        )?;
        if inserted == 0 {
            return Err(CatalogError::LocationNotFound(side.label.clone()).into());
        }
    }
    Ok(id)
}

fn insert_action(tx: &Transaction<'_>, side: usize, draft: &Draft<'_>) -> Result<(), PlanError> {
    // The order of applying: directories before the files in them, moves before their old
    // paths are written to, and removals last.
    let rank = match draft.kind {
        ActionKind::CreateDir => 0,
        ActionKind::Move => 1,
        ActionKind::Replace => 2,
        ActionKind::Copy => 3,
        ActionKind::Quarantine => 4,
        ActionKind::Problem => 5,
    };
    let source = draft.source.filter(|cell| cell.kind == EntryKind::File);
    let old = draft.old.filter(|cell| cell.kind == EntryKind::File);
    let digest = |cell: Option<&Cell>| cell.and_then(|c| c.digest).map(|d| d.as_bytes().to_vec());
    tx.prepare_cached(
        "INSERT INTO temp.new_actions
             (rank, kind, ticked, note, src_side, src_path_raw, src_size, src_mtime_ns, src_digest,
              dst_side, dst_path_raw, old_size, old_mtime_ns, old_digest)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?
    .execute(params![
        rank,
        draft.kind.name(),
        draft.ticked,
        draft.note.map(Note::name),
        draft.source.map(|cell| cell.side),
        draft.source.map(|cell| cell.path.as_bytes()),
        source.map(|cell| cell.size),
        source.and_then(|cell| cell.mtime_ns),
        digest(source),
        side,
        draft.target.as_bytes(),
        old.map(|cell| cell.size),
        old.and_then(|cell| cell.mtime_ns),
        digest(old),
    ])?;
    Ok(())
}
