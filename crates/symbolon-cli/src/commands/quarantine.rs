//! `symbolon quarantine`.

use std::path::PathBuf;

use serde::Serialize;
use symbolon_core::catalog::{Catalog, Whereabouts};
use symbolon_core::exec::{
    ExecError, QuarantineRun, QuarantineSummary, empty_quarantine, quarantine_runs, restore_run,
    unfinished_run,
};

use super::{follow, open_catalog};
use crate::cli::{Global, QuarantineCommand};
use crate::exit::{Exit, Refused};
use crate::output::{self, Record};
use crate::prompt;

pub(super) fn run(global: &Global, command: &QuarantineCommand) -> anyhow::Result<Exit> {
    let catalog = open_catalog(global)?;
    match command {
        QuarantineCommand::List { label } => {
            let runs = quarantine_runs(&root(&catalog, label, global.quiet)?)?;
            let records: Vec<_> = runs.into_iter().map(RunRecord::from).collect();
            output::list(global.format(), "runs", &records)?;
            Ok(Exit::Success)
        }
        QuarantineCommand::Restore { label, run } => {
            follow::follow_moves(&catalog, label, global.quiet)?;
            let summary = restore_run(&catalog, label, run).map_err(not_here)?;
            report(global, label, "restored", &summary, 0)
        }
        QuarantineCommand::Empty { label, runs, yes } => empty(global, &catalog, label, runs, *yes),
    }
}

fn empty(
    global: &Global,
    catalog: &Catalog,
    label: &str,
    only: &[String],
    yes: bool,
) -> anyhow::Result<Exit> {
    let root = root(catalog, label, global.quiet)?;
    let found = quarantine_runs(&root)?;
    if let Some(unknown) = only
        .iter()
        .find(|id| !found.iter().any(|run| run.run_id == **id))
    {
        return Err(ExecError::NoSuchRun {
            label: label.to_owned(),
            run_id: unknown.clone(),
        }
        .into());
    }
    let chosen: Vec<_> = found
        .into_iter()
        .filter(|run| only.is_empty() || only.contains(&run.run_id))
        .collect();
    // Runs that were asked for by name are refused below instead.
    let mut kept = Vec::new();
    let mut deletable = Vec::new();
    for run in chosen {
        match unfinished_run(catalog, label, &run.run_id)? {
            Some(plan) if only.is_empty() => kept.push((run, plan)),
            _ => deletable.push(run),
        }
    }
    let chosen = deletable;
    for (run, plan) in &kept {
        eprintln!(
            "left in quarantine: {}: plan {plan} is not finished; continue or undo it first",
            output::printable(&run.run_id)
        );
    }
    let kept: u64 = kept.iter().map(|(run, _)| run.files).sum();
    if chosen.is_empty() && kept > 0 {
        return report(
            global,
            label,
            "deleted",
            &QuarantineSummary::default(),
            kept,
        );
    }
    if chosen.is_empty() {
        eprintln!("the quarantine of {label:?} is empty");
        return report(global, label, "deleted", &QuarantineSummary::default(), 0);
    }
    if !yes {
        let what = format!(
            "{} ({}) from the quarantine at {}",
            output::count(chosen.iter().map(|run| run.files).sum(), "file"),
            output::size(chosen.iter().map(|run| run.bytes).sum()),
            follow::shown(&root)
        );
        if !prompt::interactive() {
            return Err(Refused(format!(
                "deleting {what} needs confirmation; pass --yes to delete them for good"
            ))
            .into());
        }
        if !prompt::yes(&format!("Delete {what} for good? This cannot be undone."))? {
            return Ok(Exit::Refused);
        }
    }
    let ids: Vec<_> = chosen.into_iter().map(|run| run.run_id).collect();
    let summary = empty_quarantine(catalog, label, &ids).map_err(not_here)?;
    report(global, label, "deleted", &summary, kept)
}

/// Where the location is now, if it is there.
pub(super) fn root(catalog: &Catalog, label: &str, quiet: bool) -> anyhow::Result<PathBuf> {
    follow::follow_moves(catalog, label, quiet)?;
    match catalog.locate(label)? {
        Whereabouts::Here(root) => Ok(root),
        whereabouts => Err(not_here(ExecError::NotHere {
            label: label.to_owned(),
            whereabouts,
        })),
    }
}

/// Says what to do about a location that is not at its place.
pub(super) fn not_here(error: ExecError) -> anyhow::Error {
    match error {
        ExecError::NotHere { label, .. } => Refused(format!(
            "location {label:?} is not at its recorded place; connect its drive or share, or run \
             `symbolon scan {label}` to see what is there"
        ))
        .into(),
        error => error.into(),
    }
}

fn report(
    global: &Global,
    label: &str,
    result: &'static str,
    summary: &QuarantineSummary,
    kept: u64,
) -> anyhow::Result<Exit> {
    for left in &summary.left {
        eprintln!(
            "left in quarantine: {}: {}",
            output::printable(&left.path),
            output::printable(&left.reason)
        );
    }
    let left = summary.left.len() as u64 + kept;
    let record = ResultRecord {
        location: label.to_owned(),
        result,
        files: summary.files,
        bytes: summary.bytes,
        left,
    };
    output::list(global.format(), "quarantine", &[record])?;
    Ok(if left == 0 {
        Exit::Success
    } else {
        Exit::Incomplete
    })
}

/// The quarantined files of one run.
#[derive(Debug, Serialize)]
struct RunRecord {
    run_id: String,
    files: u64,
    bytes: u64,
}

impl From<QuarantineRun> for RunRecord {
    fn from(run: QuarantineRun) -> Self {
        Self {
            run_id: run.run_id,
            files: run.files,
            bytes: run.bytes,
        }
    }
}

impl Record for RunRecord {
    const FIELDS: &'static [&'static str] = &["run_id", "files", "bytes"];
    const HEADERS: &'static [&'static str] = &["RUN", "FILES", "SIZE"];

    fn cells(&self) -> Vec<String> {
        vec![
            self.run_id.clone(),
            self.files.to_string(),
            output::size(self.bytes),
        ]
    }
}

/// What restoring or emptying did.
#[derive(Debug, Serialize)]
struct ResultRecord {
    location: String,
    /// `restored` or `deleted`.
    result: &'static str,
    files: u64,
    bytes: u64,
    /// Files that stay in quarantine.
    left: u64,
}

impl Record for ResultRecord {
    const FIELDS: &'static [&'static str] = &["location", "result", "files", "bytes", "left"];
    const HEADERS: &'static [&'static str] = &["LOCATION", "RESULT", "FILES", "SIZE", "LEFT"];

    fn cells(&self) -> Vec<String> {
        vec![
            self.location.clone(),
            self.result.to_owned(),
            self.files.to_string(),
            output::size(self.bytes),
            self.left.to_string(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_match_the_records() {
        output::assert_fields(&RunRecord {
            run_id: String::new(),
            files: 0,
            bytes: 0,
        });
        output::assert_fields(&ResultRecord {
            location: String::new(),
            result: "",
            files: 0,
            bytes: 0,
            left: 0,
        });
    }
}
