//! Printing a plan with its actions.

use std::io::{self, BufWriter, Write};

use serde::Serialize;
use symbolon_core::catalog::{Catalog, Whereabouts};
use symbolon_core::exec::free_space;
use symbolon_core::plan::{
    Action, ActionFilter, ActionKind, ActionStatus, Note, PlanInfo, PlanTotals, Plans,
};
use symbolon_core::query::Page;

use super::{copies, kind_name, side_name};
use crate::output::{self, Format, nested};

const PAGE: u32 = 1000;

/// What to print of a plan.
pub(super) struct Shown<'a> {
    pub(super) info: &'a PlanInfo,
    pub(super) totals: &'a [PlanTotals],
    /// What applying it would still do.
    pub(super) left: &'a [PlanTotals],
}

/// Prints the plan and its actions matching `filter`, which does not affect the totals.
pub(super) fn print(
    format: Format,
    catalog: &Catalog,
    plans: &Plans,
    shown: &Shown<'_>,
    filter: &ActionFilter,
) -> anyhow::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    match format {
        Format::Table => table(&mut out, catalog, plans, shown, filter)?,
        Format::Json => json(&mut out, catalog, plans, shown, filter)?,
        Format::Csv => {
            let mut writer = csv::Writer::from_writer(&mut out);
            let mut any = false;
            let info = shown.info;
            for_each_action(plans, info, filter, |action| {
                any = true;
                Ok(writer.serialize(ActionRecord::new(info, action))?)
            })?;
            if !any {
                writer.write_record(ACTION_FIELDS)?;
            }
            writer.flush()?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Calls `f` with every action matching `filter`, a page at a time.
pub(super) fn for_each_action(
    plans: &Plans,
    info: &PlanInfo,
    filter: &ActionFilter,
    mut f: impl FnMut(&Action) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut page = Page::first(PAGE);
    loop {
        let result = plans.actions(info.id, filter, &page)?;
        for action in &result.items {
            f(action)?;
        }
        match result.next {
            Some(cursor) => page = Page::after(cursor, PAGE),
            None => return Ok(()),
        }
    }
}

/// What the ticked actions would copy to a backup, and the room there.
#[derive(Debug, Serialize)]
pub(super) struct Space {
    pub(super) backup: String,
    pub(super) copy_bytes: u64,
    /// `null` if the backup is not connected, or on a system that does not say.
    pub(super) free_bytes: Option<u64>,
}

impl Space {
    /// A sentence for people. Old versions stay in quarantine, so replacing frees nothing.
    pub(super) fn describe(&self) -> String {
        let copy = output::size(self.copy_bytes);
        match self.free_bytes {
            Some(free) if free < self.copy_bytes => format!(
                "warning: {}: not enough space: {copy} to copy, {} free",
                self.backup,
                output::size(free)
            ),
            Some(free) => format!(
                "{}: {copy} to copy; {} free",
                self.backup,
                output::size(free)
            ),
            None => format!("{}: {copy} to copy (free space unknown)", self.backup),
        }
    }
}

/// For the backups that have something left to do.
pub(super) fn space(catalog: &Catalog, info: &PlanInfo, left: &[PlanTotals]) -> Vec<Space> {
    let backups = info.sides.iter().enumerate();
    backups
        .filter(|(index, _)| left.iter().any(|total| total.side == *index))
        .map(|(index, side)| {
            let root = match side.location.map(|_| catalog.locate(&side.label)) {
                Some(Ok(Whereabouts::Here(root))) => Some(root),
                _ => None,
            };
            Space {
                backup: side_name(side),
                copy_bytes: left
                    .iter()
                    .filter(|total| total.side == index && copies(total.kind))
                    .map(|total| total.totals.ticked_bytes)
                    .sum(),
                free_bytes: root.as_deref().and_then(free_space),
            }
        })
        .collect()
}

fn table(
    out: &mut impl Write,
    catalog: &Catalog,
    plans: &Plans,
    shown: &Shown<'_>,
    filter: &ActionFilter,
) -> anyhow::Result<()> {
    let info = shown.info;
    let totals = shown.totals.iter().map(|total| {
        let t = &total.totals;
        vec![
            side_name(&info.sides[total.side]),
            kind_name(total.kind).to_owned(),
            t.actions.to_string(),
            output::size(t.bytes),
            t.ticked.to_string(),
            output::size(t.ticked_bytes),
        ]
    });
    output::table(
        out,
        &["BACKUP", "CHANGE", "ALL", "SIZE", "TICKED", "SIZE"],
        totals,
    )?;
    writeln!(out)?;
    for space in space(catalog, info, shown.left) {
        writeln!(out, "{}", output::printable(&space.describe()))?;
    }
    let mut rows = Vec::new();
    for_each_action(plans, info, filter, |action| {
        let mut path = action.target.path.key().to_string();
        match (action.kind, &action.source) {
            (ActionKind::Move, Some(from)) => path = format!("{} -> {path}", from.path.key()),
            (ActionKind::CreateDir, _) => path.push('/'),
            _ => {}
        }
        let ticked = match (action.kind, action.ticked) {
            (ActionKind::Problem, _) => "-",
            (_, true) => "yes",
            (_, false) => "no",
        };
        let status = match action.status {
            ActionStatus::Planned => String::new(),
            status => status.to_string(),
        };
        let why = action.detail.clone();
        rows.push(vec![
            ticked.to_owned(),
            kind_name(action.kind).to_owned(),
            side_name(&info.sides[action.target.side]),
            path,
            size(action).map_or_else(|| "-".to_owned(), output::size),
            status,
            why.or_else(|| action.note.map(|note| explain(note).to_owned()))
                .unwrap_or_default(),
        ]);
        Ok(())
    })?;
    if !rows.is_empty() {
        writeln!(out)?;
        output::table(
            out,
            &[
                "TICKED", "CHANGE", "BACKUP", "PATH", "SIZE", "STATUS", "NOTE",
            ],
            rows.into_iter(),
        )?;
    }
    Ok(())
}

const fn explain(note: Note) -> &'static str {
    match note {
        Note::BackupNewer => "the backup's version is newer",
        Note::BackupEdited => "the backup's version changed since it was written",
        Note::KindClash => "a file, folder or link of the same name is in the way",
        Note::Collision => "several files share this path",
        Note::Unverified => "not hashed, so it may be equal",
        Note::Symlink => "links are not copied",
        Note::SeveralMatches => "the same content is at several paths",
        Note::SourceUnread => "the source could not be read here",
    }
}

/// Size of the file that is copied or moved, or else of the one in the backup.
fn size(action: &Action) -> Option<u64> {
    let source = action.source.as_ref().and_then(|s| s.state.as_ref());
    source.or(action.old.as_ref()).map(|state| state.size)
}

const ACTION_FIELDS: [&str; 11] = [
    "id",
    "change",
    "ticked",
    "status",
    "backup",
    "path",
    "source",
    "source_path",
    "size",
    "note",
    "detail",
];

#[derive(Debug, Serialize)]
struct ActionRecord<'a> {
    id: i64,
    change: &'static str,
    ticked: bool,
    status: &'static str,
    backup: String,
    /// Path key in the backup's location, not relative to a folder of it that is compared; like `source_path` in the source's.
    path: String,
    /// The side that `source_path` is in; the backup itself for a move.
    source: Option<String>,
    source_path: Option<String>,
    size: Option<u64>,
    note: Option<&'static str>,
    detail: Option<&'a str>,
}

impl<'a> ActionRecord<'a> {
    fn new(info: &PlanInfo, action: &'a Action) -> Self {
        let source = action.source.as_ref();
        Self {
            id: action.id,
            change: kind_name(action.kind),
            ticked: action.ticked,
            status: action.status.name(),
            backup: side_name(&info.sides[action.target.side]),
            path: action.target.path.key().to_string(),
            source: source.map(|s| side_name(&info.sides[s.side])),
            source_path: source.map(|s| s.path.key().to_string()),
            size: size(action),
            note: action.note.map(Note::name),
            detail: action.detail.as_deref(),
        }
    }
}

#[derive(Debug, Serialize)]
struct Header<'a> {
    id: i64,
    status: &'static str,
    created_at: String,
    finished_at: Option<String>,
    /// Name of its folder in the backups' quarantine.
    run_id: Option<&'a str>,
    hash_algo: String,
    permissions: bool,
    closed: bool,
}

#[derive(Debug, Serialize)]
struct SideRecord<'a> {
    label: &'a str,
    root: &'a str,
    subpath: String,
    role: &'static str,
}

#[derive(Debug, Serialize)]
struct TotalsRecord {
    backup: String,
    change: &'static str,
    actions: u64,
    bytes: u64,
    ticked: u64,
    ticked_bytes: u64,
}

/// One document, actions written page by page so large plans never sit in memory.
fn json(
    out: &mut impl Write,
    catalog: &Catalog,
    plans: &Plans,
    shown: &Shown<'_>,
    filter: &ActionFilter,
) -> anyhow::Result<()> {
    let info = shown.info;
    let header = Header {
        id: info.id.get(),
        status: info.status.name(),
        created_at: output::time(info.created_at),
        finished_at: info.finished_at.map(output::time),
        run_id: info.run_id.as_deref(),
        hash_algo: info.hash_algo.to_string(),
        permissions: info.permissions,
        closed: info.closed,
    };
    let sides: Vec<_> = info
        .sides
        .iter()
        .map(|side| SideRecord {
            label: &side.label,
            root: &side.root,
            subpath: side.subpath.key().to_string(),
            role: side.role.name(),
        })
        .collect();
    let totals: Vec<_> = shown
        .totals
        .iter()
        .map(|total| TotalsRecord {
            backup: side_name(&info.sides[total.side]),
            change: kind_name(total.kind),
            actions: total.totals.actions,
            bytes: total.totals.bytes,
            ticked: total.totals.ticked,
            ticked_bytes: total.totals.ticked_bytes,
        })
        .collect();
    write!(out, "{{\n  \"plan\": {}", nested(&header, 1)?)?;
    write!(out, ",\n  \"sides\": {}", nested(&sides, 1)?)?;
    write!(out, ",\n  \"totals\": {}", nested(&totals, 1)?)?;
    write!(
        out,
        ",\n  \"space\": {}",
        nested(&space(catalog, info, shown.left), 1)?
    )?;
    write!(out, ",\n  \"actions\": [")?;
    let mut first = true;
    for_each_action(plans, info, filter, |action| {
        let separator = if first { "\n    " } else { ",\n    " };
        first = false;
        let record = nested(&ActionRecord::new(info, action), 2)?;
        write!(out, "{separator}{record}")?;
        Ok(())
    })?;
    writeln!(out, "{}]\n}}", if first { "" } else { "\n  " })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_backup_is_noticed_before_copying() {
        let space = |free_bytes| Space {
            backup: "bak".into(),
            copy_bytes: 2048,
            free_bytes,
        };
        assert!(
            space(Some(2047))
                .describe()
                .starts_with("warning: bak: not enough")
        );
        assert_eq!(
            space(Some(2048)).describe(),
            "bak: 2.0 KiB to copy; 2.0 KiB free"
        );
        assert!(space(None).describe().ends_with("(free space unknown)"));
    }

    #[test]
    fn fields_match_the_record() {
        let mut writer = csv::Writer::from_writer(Vec::new());
        writer
            .serialize(ActionRecord {
                id: 0,
                change: "",
                ticked: false,
                status: "",
                backup: String::new(),
                path: String::new(),
                source: None,
                source_path: None,
                size: None,
                note: None,
                detail: None,
            })
            .unwrap();
        let text = String::from_utf8(writer.into_inner().unwrap()).unwrap();
        assert_eq!(text.lines().next(), Some(ACTION_FIELDS.join(",").as_str()));
    }
}
