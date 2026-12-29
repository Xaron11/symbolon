//! Applying and undoing plans.

use std::collections::BTreeSet;
use std::time::Duration;

use crossbeam_channel::RecvTimeoutError;
use serde::Serialize;
use symbolon_core::catalog::Catalog;
use symbolon_core::exec::{ExecError, ExecEvent, ExecHandle, ExecOptions, ExecSummary, Executor};
use symbolon_core::plan::{
    ActionFilter, ActionKind, ActionStatus, PlanInfo, PlanStatus, PlanTotals, Plans, Role,
};

use super::{copies, kind_name, show, side_name};
use crate::cli::Global;
#[cfg(debug_assertions)]
use crate::commands::test_abort;
use crate::commands::{follow, quarantine};
use crate::exit::{Exit, Refused};
use crate::output::{self, Record};
use crate::progress::Progress;
use crate::{interrupt, prompt};

/// Shows what [`apply`] would do.
pub(super) fn dry_run(
    global: &Global,
    catalog: &Catalog,
    plans: &Plans,
    info: &PlanInfo,
) -> anyhow::Result<Exit> {
    if info.status == PlanStatus::Applied {
        anyhow::bail!("plan {} is already applied", info.id);
    }
    check_applicable(info)?;
    note_removed(global, info);
    let left = Executor::remaining(catalog, info.id)?.totals;
    let shown = show::Shown {
        info,
        totals: &left,
        left: &left,
    };
    let filter = ActionFilter::default()
        .ticked(true)
        .statuses(ActionStatus::UNFINISHED);
    show::print(global.format(), catalog, plans, &shown, &filter)?;
    if !global.quiet {
        eprintln!("nothing was changed; add --apply to do this");
    }
    Ok(Exit::Success)
}

/// Refuses plans that applying cannot do anything about, before any question.
fn check_applicable(info: &PlanInfo) -> anyhow::Result<()> {
    let id = info.id;
    match info.status {
        PlanStatus::Draft | PlanStatus::Applying | PlanStatus::Applied => Ok(()),
        PlanStatus::Undoing => anyhow::bail!(
            "plan {id} is being undone and cannot be applied; finish that with \
             `symbolon plan undo {id}`"
        ),
        status => anyhow::bail!("plan {id} is {status} and cannot be applied; make a new one"),
    }
}

/// Says which changes are left out because their backup is no longer in the catalog.
fn note_removed(global: &Global, info: &PlanInfo) {
    if global.quiet {
        return;
    }
    for (index, side) in info.sides.iter().enumerate() {
        let planned = |total: &PlanTotals| total.side == index && total.totals.ticked > 0;
        if side.location.is_none() && info.totals.iter().any(planned) {
            eprintln!(
                "{} was removed from the catalog; its changes are left out",
                side.label
            );
        }
    }
}

pub(super) fn apply(
    global: &Global,
    catalog: &Catalog,
    plans: &Plans,
    info: &PlanInfo,
    yes: bool,
) -> anyhow::Result<Exit> {
    check_applicable(info)?;
    note_removed(global, info);
    let problems = info
        .totals
        .iter()
        .filter(|total| total.kind == ActionKind::Problem)
        .map(|total| total.totals.actions)
        .sum();
    if problems > 0 && !global.quiet {
        eprintln!(
            "plan {id} leaves {}; see `symbolon plan show {id} --only problem`",
            output::count(problems, "problem"),
            id = info.id
        );
    }
    let remaining = Executor::remaining(catalog, info.id)?;
    let left = &remaining.totals;
    if left.is_empty() {
        return nothing_left(global, plans, info);
    }
    if left.iter().any(|total| copies(total.kind))
        && let Some(source) = info.sides.iter().find(|side| side.role == Role::Source)
    {
        if source.location.is_none() {
            anyhow::bail!(
                "the source {} was removed from the catalog; make a new plan",
                source.label
            );
        }
        quarantine::root(catalog, &source.label, global.quiet)?;
    }
    let mut lines = backups(global, catalog, info, left, |total| {
        let files = output::count(total.totals.ticked, noun(total.kind));
        let size = output::size(total.totals.ticked_bytes);
        match total.kind {
            ActionKind::CreateDir => format!("create {files}"),
            ActionKind::Quarantine => format!("remove {files} ({size}, to its quarantine)"),
            kind => format!("{} {files} ({size})", kind_name(kind)),
        }
    })?;
    for space in show::space(catalog, info, left) {
        if space.free_bytes.is_some_and(|free| free < space.copy_bytes) {
            let warning = output::printable(&space.describe()).into_owned();
            if yes && !global.quiet {
                eprintln!("{warning}");
            }
            lines.push(format!("  {warning}"));
        }
    }
    let verb = if info.status == PlanStatus::Applying {
        "Continue"
    } else {
        "Apply"
    };
    let question = format!("{}\n{verb} plan {}?", lines.join("\n"), info.id);
    if !confirmed(yes, &question, &format!("applying plan {}", info.id))? {
        return Ok(Exit::Refused);
    }
    carry_out(global, plans, info, yes, "applying", |options| {
        Executor::start(catalog, info.id, options.agreed(&remaining))
    })
}

pub(super) fn undo(
    global: &Global,
    catalog: &Catalog,
    plans: &Plans,
    info: &PlanInfo,
    yes: bool,
) -> anyhow::Result<Exit> {
    if !matches!(
        info.status,
        PlanStatus::Applying | PlanStatus::Applied | PlanStatus::Undoing
    ) {
        return nothing_left(global, plans, info);
    }
    let left = Executor::undoable(catalog, info.id)?;
    let mut lines = backups(global, catalog, info, &left, |total| {
        let files = output::count(total.totals.actions, noun(total.kind));
        match total.kind {
            ActionKind::CreateDir => format!("{files} created"),
            ActionKind::Copy => format!("{files} copied"),
            ActionKind::Replace => format!("{files} replaced"),
            ActionKind::Move => format!("{files} moved"),
            ActionKind::Quarantine | ActionKind::Problem => format!("{files} removed"),
        }
    })?;
    lines.push(
        "Old versions, moved and removed files return to their places. Copied files go to \
         quarantine, and folders that the plan created are removed if they are empty. Files \
         changed since then are left alone."
            .to_owned(),
    );
    let question = format!("{}\nUndo plan {}?", lines.join("\n"), info.id);
    if !confirmed(yes, &question, &format!("undoing plan {}", info.id))? {
        return Ok(Exit::Refused);
    }
    carry_out(global, plans, info, yes, "undoing", |options| {
        Executor::undo(catalog, info.id, options)
    })
}

/// A line for each backup with something in `left`, which `describe` puts into words. Fails if one
/// of them is not connected, unless the plan was closed and another one is.
fn backups(
    global: &Global,
    catalog: &Catalog,
    info: &PlanInfo,
    left: &[PlanTotals],
    describe: impl Fn(&PlanTotals) -> String,
) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    let mut missing = Vec::new();
    for (index, side) in info.sides.iter().enumerate() {
        let changes: Vec<_> = left
            .iter()
            .filter(|total| total.side == index)
            .map(&describe)
            .collect();
        if !changes.is_empty() {
            let root = match quarantine::root(catalog, &side.label, global.quiet) {
                // A closed plan goes on where it can.
                Err(error) if info.closed && error.is::<Refused>() => {
                    missing.push((side.label.as_str(), error));
                    continue;
                }
                root => root?,
            };
            lines.push(format!(
                "  {} at {}: {}",
                output::printable(&side_name(side)),
                follow::shown(&root),
                changes.join(", ")
            ));
        }
    }
    if lines.is_empty()
        && let Some((_, error)) = missing.pop()
    {
        return Err(error);
    }
    if !global.quiet {
        for (label, _) in missing {
            eprintln!("{label} is not connected and is left out");
        }
    }
    Ok(lines)
}

const fn noun(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::CreateDir => "folder",
        _ => "file",
    }
}

fn nothing_left(global: &Global, plans: &Plans, info: &PlanInfo) -> anyhow::Result<Exit> {
    if !global.quiet {
        eprintln!("nothing is left to do for plan {}", info.id);
    }
    let status = plans.get(info.id)?.status;
    let record = RunRecord::new(info, status, &ExecSummary::default());
    output::list(global.format(), "runs", &[record])?;
    Ok(Exit::Success)
}

/// Whether to go on; without a terminal, `--yes` has to decide up front.
fn confirmed(yes: bool, question: &str, what: &str) -> anyhow::Result<bool> {
    if yes {
        return Ok(true);
    }
    if !prompt::interactive() {
        return Err(Refused(format!("{what} needs confirmation; pass --yes to do it")).into());
    }
    Ok(prompt::yes(question)?)
}

fn carry_out(
    global: &Global,
    plans: &Plans,
    info: &PlanInfo,
    yes: bool,
    doing: &str,
    launch: impl Fn(ExecOptions) -> Result<ExecHandle, ExecError>,
) -> anyhow::Result<Exit> {
    // An earlier run may have left some alone too; only new ones are reported.
    let mut known = BTreeSet::new();
    let left_alone =
        ActionFilter::default().statuses([ActionStatus::Skipped, ActionStatus::Failed]);
    show::for_each_action(plans, info, &left_alone, |action| {
        known.insert(action.id);
        Ok(())
    })?;

    let options = ExecOptions::default();
    #[cfg(debug_assertions)]
    let options = test_abort::apply(options);
    let mut options = options;
    let handle = loop {
        match launch(options.clone()) {
            Err(ExecError::NeedsConfirmation { label, root }) => {
                let question = format!(
                    "Nothing in {} says that it is location {label:?}. Is it the right folder?",
                    follow::shown(&root)
                );
                if !confirmed(
                    yes,
                    &question,
                    &format!("writing to {label:?} for the first time"),
                )? {
                    return Ok(Exit::Refused);
                }
                options = options.confirmed(label);
            }
            Err(ExecError::NothingToDo) => return nothing_left(global, plans, info),
            handle => break handle.map_err(quarantine::not_here)?,
        }
    };
    interrupt::install()?;
    let summary = watch(handle, &format!("{doing} plan {}", info.id), global.quiet)?;

    let reported = ActionFilter::default().statuses([
        ActionStatus::Skipped,
        ActionStatus::Failed,
        // What could not be undone is still done, and says why.
        ActionStatus::Done,
    ]);
    if summary.skipped + summary.failed > 0 {
        show::for_each_action(plans, info, &reported, |action| {
            if let Some(detail) = &action.detail
                && !known.contains(&action.id)
            {
                let path = format!(
                    "{}:{}",
                    info.sides[action.target.side].label,
                    action.target.path.key()
                );
                eprintln!(
                    "left alone: {}: {}",
                    output::printable(&path),
                    output::printable(detail)
                );
            }
            Ok(())
        })?;
    }
    for stopped in &summary.stopped {
        eprintln!(
            "{}: stopped: {}",
            stopped.label,
            output::printable(&stopped.reason)
        );
    }
    for left in &summary.left_folders {
        eprintln!(
            "folder not removed: {}: {}",
            output::printable(&left.path),
            output::printable(&left.reason)
        );
    }
    if summary.without_permissions > 0 && !global.quiet {
        eprintln!(
            "{} copied without permissions, which the backup cannot store",
            output::count(summary.without_permissions, "file")
        );
    }
    let status = plans.get(info.id)?.status;
    if matches!(status, PlanStatus::Applying | PlanStatus::Undoing) {
        eprintln!(
            "plan {} is not finished; run the same command again to continue",
            info.id
        );
    }
    output::list(
        global.format(),
        "runs",
        &[RunRecord::new(info, status, &summary)],
    )?;
    Ok(if summary.cancelled {
        Exit::Interrupted
    } else if summary.skipped + summary.failed > 0
        || !summary.stopped.is_empty()
        || !summary.left_folders.is_empty()
    {
        Exit::Incomplete
    } else {
        Exit::Success
    })
}

/// Shows progress until the run ends; Ctrl-C stops it after the current files.
fn watch(handle: ExecHandle, what: &str, quiet: bool) -> anyhow::Result<ExecSummary> {
    let mut progress = Progress::new(quiet);
    let mut total = (0, 0);
    loop {
        if interrupt::requested() {
            handle.cancel();
        }
        match handle.events().recv_timeout(Duration::from_millis(100)) {
            Ok(ExecEvent::Started { actions, bytes }) => total = (actions, bytes),
            Ok(ExecEvent::Progress { actions, bytes }) => progress.show(&format!(
                "{what}: {actions}/{} changes, {} of {}",
                total.0,
                output::size(bytes),
                output::size(total.1)
            )),
            Ok(ExecEvent::Finished(_)) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
        }
    }
    progress.clear();
    Ok(handle.wait()?)
}

/// What applying or undoing a plan did this time.
#[derive(Debug, Serialize)]
struct RunRecord {
    plan: i64,
    /// The plan's status now; `applying` and `undoing` can be continued.
    status: &'static str,
    done: u64,
    skipped: u64,
    failed: u64,
    /// Size of the files copied.
    bytes: u64,
    /// Files copied without permissions although the plan asks for them.
    without_permissions: u64,
    /// Backups given up on, for example because they are full.
    stopped: usize,
}

impl RunRecord {
    fn new(info: &PlanInfo, status: PlanStatus, summary: &ExecSummary) -> Self {
        Self {
            plan: info.id.get(),
            status: status.name(),
            done: summary.done,
            skipped: summary.skipped,
            failed: summary.failed,
            bytes: summary.bytes,
            without_permissions: summary.without_permissions,
            stopped: summary.stopped.len(),
        }
    }
}

impl Record for RunRecord {
    const FIELDS: &'static [&'static str] = &[
        "plan",
        "status",
        "done",
        "skipped",
        "failed",
        "bytes",
        "without_permissions",
        "stopped",
    ];
    const HEADERS: &'static [&'static str] =
        &["PLAN", "STATUS", "DONE", "SKIPPED", "FAILED", "COPIED"];

    fn cells(&self) -> Vec<String> {
        vec![
            self.plan.to_string(),
            self.status.to_owned(),
            self.done.to_string(),
            self.skipped.to_string(),
            self.failed.to_string(),
            output::size(self.bytes),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_match_the_record() {
        output::assert_fields(&RunRecord {
            plan: 0,
            status: "",
            done: 0,
            skipped: 0,
            failed: 0,
            bytes: 0,
            without_permissions: 0,
            stopped: 0,
        });
    }
}
