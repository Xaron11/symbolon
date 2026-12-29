//! `symbolon plan`: making, reviewing and editing plans (ADR-0028).

mod run;
mod show;

use anyhow::{Context as _, anyhow, bail};
use serde::Serialize;
use symbolon_core::catalog::Catalog;
use symbolon_core::compare::{CompareOptions, Comparison, Side};
use symbolon_core::exec::{ExecError, Executor};
use symbolon_core::job::{JobError, Jobs};
use symbolon_core::pathkey::KeyOptions;
use symbolon_core::plan::{
    ActionFilter, ActionKind, PlanError, PlanId, PlanInfo, PlanOptions, PlanSide, PlanStatus,
    Plans, Role, Selection,
};
use symbolon_core::query::Page;

use super::{diff, follow, open_catalog};
use crate::cli::{Global, PlanCommand, PlanCreateArgs, TickArgs, Which};
use crate::exit::{Exit, Refused};
use crate::interrupt;
use crate::output::{self, Record};

pub(super) fn run(global: &Global, command: &PlanCommand) -> anyhow::Result<Exit> {
    let catalog = open_catalog(global)?;
    let plans = Plans::open(&catalog)?;
    match command {
        PlanCommand::Create(args) => create(global, &catalog, &plans, args),
        PlanCommand::List => list(global, &plans),
        PlanCommand::Show { plan, which } => {
            let info = plans.get(newest(&catalog, &plans, plan)?)?;
            let shown = show::Shown {
                info: &info,
                totals: &info.totals,
                left: &Executor::remaining(&catalog, info.id)?.totals,
            };
            show::print(global.format(), &catalog, &plans, &shown, &filter(which))?;
            Ok(Exit::Success)
        }
        PlanCommand::Tick(args) => tick(global, &catalog, &plans, args, true),
        PlanCommand::Untick(args) => tick(global, &catalog, &plans, args, false),
        PlanCommand::Apply { plan, apply, yes } => {
            let info = plans.get(newest(&catalog, &plans, plan)?)?;
            if *apply {
                run::apply(global, &catalog, &plans, &info, *yes)
            } else {
                run::dry_run(global, &catalog, &plans, &info)
            }
        }
        PlanCommand::Undo { plan, yes } => {
            let info = plans.get(newest_started(&catalog, &plans, plan)?)?;
            run::undo(global, &catalog, &plans, &info, *yes)
        }
        PlanCommand::Close { plan } => {
            let id = newest_started(&catalog, &plans, plan)?;
            Executor::close(&catalog, id).map_err(|error| match error {
                ExecError::NothingToDo => anyhow!("plan {id} did not stop halfway"),
                error => error.into(),
            })?;
            if !global.quiet {
                eprintln!(
                    "plan {id} closed; `symbolon plan undo {id}` can still take back what it did"
                );
            }
            Ok(Exit::Success)
        }
        PlanCommand::Discard { plan } => {
            let id = newest(&catalog, &plans, plan)?;
            plans.discard(id)?;
            if !global.quiet {
                eprintln!("plan {id} discarded");
            }
            Ok(Exit::Success)
        }
    }
}

/// A plan by its number. Names of saved comparisons are never only digits.
fn number(text: &str) -> anyhow::Result<Option<PlanId>> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    Ok(Some(PlanId::from_i64(
        text.parse().with_context(|| format!("no plan {text}"))?,
    )))
}

/// The plan that `text` stands for: its number, or a saved comparison for its newest one.
fn newest(catalog: &Catalog, plans: &Plans, text: &str) -> anyhow::Result<PlanId> {
    if let Some(id) = number(text)? {
        return Ok(id);
    }
    let job = Jobs::open(catalog)?.get(text)?;
    plans
        .of_job(job.id)?
        .with_context(|| format!("{text:?} has no plan; make one with `symbolon job run {text}`"))
}

/// Like [`newest`], but of a saved comparison the newest plan that was started: a run since then may
/// have left one that waits.
fn newest_started(catalog: &Catalog, plans: &Plans, text: &str) -> anyhow::Result<PlanId> {
    if let Some(id) = number(text)? {
        return Ok(id);
    }
    let job = Jobs::open(catalog)?.get(text)?;
    let mut page = Page::first(100);
    loop {
        let result = plans.headers(&page)?;
        let started = result.items.iter().find(|plan| {
            plan.job.as_ref().is_some_and(|(id, _)| *id == job.id)
                && !matches!(plan.status, PlanStatus::Draft | PlanStatus::Discarded)
        });
        match (started, result.next) {
            (Some(plan), _) => return Ok(plan.id),
            (None, Some(cursor)) => page = Page::after(cursor, 100),
            (None, None) => {
                bail!("{text:?} has no plan that was started, so there is none to undo or close")
            }
        }
    }
}

fn create(
    global: &Global,
    catalog: &Catalog,
    plans: &Plans,
    args: &PlanCreateArgs,
) -> anyhow::Result<Exit> {
    let sides = std::iter::once(&args.source)
        .chain(&args.backups)
        .map(|spec| spec.parse::<Side>())
        .collect::<Result<Vec<_>, _>>()?;
    for side in &sides {
        follow::follow_moves(catalog, &side.label, global.quiet)?;
    }
    let options = CompareOptions::default()
        .keys(KeyOptions {
            nfc: args.nfc,
            case_insensitive: args.case_insensitive,
        })
        .ignore(&args.ignore);
    let mut cmp = Comparison::new(catalog, &sides, options)?;
    if !args.no_hash {
        interrupt::install()?;
        if diff::resolve(&mut cmp, global.quiet, args.verbose)?.cancelled {
            return Ok(Exit::Interrupted);
        }
    }
    let mut roles = vec![Role::Backup; sides.len()];
    if let Some(first) = roles.first_mut() {
        *first = Role::Source;
    }
    let options = PlanOptions {
        permissions: args.permissions,
        ..PlanOptions::default()
    };
    let id = match plans.create(&cmp, &roles, options) {
        Err(error @ PlanError::NothingToPlan) => {
            if !global.quiet {
                eprintln!("{error}");
            }
            output::list::<PlanRecord>(global.format(), "plans", &[])?;
            return Ok(Exit::Success);
        }
        id => id?,
    };
    output::list(
        global.format(),
        "plans",
        &[PlanRecord::new(&plans.get(id)?)],
    )?;
    if !global.quiet {
        eprintln!(
            "nothing is written yet: review it with `symbolon plan show {id}`, then \
             `symbolon plan apply {id} --apply`"
        );
        for other in Executor::unfinished(catalog)? {
            eprintln!(
                "plan {other} is not finished; continue it with `symbolon plan apply {other} \
                 --apply`, or undo it"
            );
        }
    }
    Ok(Exit::Success)
}

fn list(global: &Global, plans: &Plans) -> anyhow::Result<Exit> {
    let mut records = Vec::new();
    let mut page = Page::first(100);
    loop {
        let result = plans.list(&page)?;
        records.extend(result.items.iter().map(PlanRecord::new));
        match result.next {
            Some(cursor) => page = Page::after(cursor, 100),
            None => break,
        }
    }
    output::list(global.format(), "plans", &records)?;
    Ok(Exit::Success)
}

fn filter(which: &Which) -> ActionFilter {
    ActionFilter::default()
        .kinds(which.only.iter().map(|&kind| ActionKind::from(kind)))
        .under(which.under.as_deref().unwrap_or_default())
}

fn tick(
    global: &Global,
    catalog: &Catalog,
    plans: &Plans,
    args: &TickArgs,
    ticked: bool,
) -> anyhow::Result<Exit> {
    let id = newest(catalog, plans, &args.plan)?;
    let changed = plans.tick(id, &Selection::Matching(filter(&args.which)), ticked)?;
    let record = TickRecord {
        plan: id.get(),
        changed,
    };
    output::list(global.format(), "ticked", &[record])?;
    Ok(Exit::Success)
}

/// The name of a kind for people and scripts. `remove` says what happens to the backup; that the
/// file is kept in quarantine is explained elsewhere.
const fn kind_name(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::Quarantine => "remove",
        kind => kind.name(),
    }
}

/// What to do about a plan of a saved comparison that keeps it from being run or removed.
pub(super) fn unfinished(error: JobError) -> anyhow::Error {
    match error {
        JobError::UnfinishedPlan { name, plan } => Refused(format!(
            "plan {plan} of {name:?} is not finished; finish it with \
             `symbolon plan apply {plan} --apply`, take it back with `symbolon plan undo {plan}`, \
             or give up on the rest with `symbolon plan close {plan}`"
        ))
        .into(),
        error => error.into(),
    }
}

/// Whether applying the kind copies a file's content.
const fn copies(kind: ActionKind) -> bool {
    matches!(kind, ActionKind::Copy | ActionKind::Replace)
}

fn side_name(side: &PlanSide) -> String {
    if side.subpath.is_root() {
        side.label.clone()
    } else {
        format!("{}:{}", side.label, side.subpath.key())
    }
}

/// A plan in a list.
#[derive(Debug, Serialize)]
pub(super) struct PlanRecord {
    id: i64,
    status: &'static str,
    created_at: String,
    /// When it was applied or undone.
    finished_at: Option<String>,
    source: String,
    /// Separated by `, `.
    backups: String,
    actions: u64,
    pub(super) ticked: u64,
    /// Size of the ticked files to copy.
    pub(super) copy_bytes: u64,
    /// Differences that the plan cannot settle; part of `actions`.
    problems: u64,
    /// The saved comparison whose run made it.
    job: Option<String>,
    /// It was given up on before it was finished.
    closed: bool,
}

impl PlanRecord {
    pub(super) fn new(info: &PlanInfo) -> Self {
        let names = |role| -> Vec<String> {
            let sides = info.sides.iter().filter(|side| side.role == role);
            sides.map(side_name).collect()
        };
        let mut record = Self {
            id: info.id.get(),
            status: info.status.name(),
            created_at: output::time(info.created_at),
            finished_at: info.finished_at.map(output::time),
            source: names(Role::Source).join(", "),
            backups: names(Role::Backup).join(", "),
            actions: 0,
            ticked: 0,
            copy_bytes: 0,
            problems: 0,
            job: info.job.as_ref().map(|(_, name)| name.clone()),
            closed: info.closed,
        };
        for total in &info.totals {
            record.actions += total.totals.actions;
            record.ticked += total.totals.ticked;
            if copies(total.kind) {
                record.copy_bytes += total.totals.ticked_bytes;
            }
            if total.kind == ActionKind::Problem {
                record.problems += total.totals.actions;
            }
        }
        record
    }
}

impl Record for PlanRecord {
    const FIELDS: &'static [&'static str] = &[
        "id",
        "status",
        "created_at",
        "finished_at",
        "source",
        "backups",
        "actions",
        "ticked",
        "copy_bytes",
        "problems",
        "job",
        "closed",
    ];
    const HEADERS: &'static [&'static str] = &[
        "PLAN", "STATUS", "CREATED", "SOURCE", "BACKUPS", "CHANGES", "TICKED", "TO COPY",
        "PROBLEMS", "SAVED AS",
    ];

    fn cells(&self) -> Vec<String> {
        vec![
            self.id.to_string(),
            if self.closed {
                format!("{} (closed)", self.status)
            } else {
                self.status.to_owned()
            },
            self.created_at.clone(),
            self.source.clone(),
            self.backups.clone(),
            (self.actions - self.problems).to_string(),
            self.ticked.to_string(),
            output::size(self.copy_bytes),
            self.problems.to_string(),
            self.job.clone().unwrap_or_else(|| "-".to_owned()),
        ]
    }
}

/// What ticking or unticking did.
#[derive(Debug, Serialize)]
struct TickRecord {
    plan: i64,
    changed: u64,
}

impl Record for TickRecord {
    const FIELDS: &'static [&'static str] = &["plan", "changed"];
    const HEADERS: &'static [&'static str] = &["PLAN", "CHANGED"];

    fn cells(&self) -> Vec<String> {
        vec![self.plan.to_string(), self.changed.to_string()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_match_the_records() {
        output::assert_fields(&PlanRecord {
            id: 0,
            status: "",
            created_at: String::new(),
            finished_at: None,
            source: String::new(),
            backups: String::new(),
            actions: 0,
            ticked: 0,
            copy_bytes: 0,
            problems: 0,
            job: None,
            closed: false,
        });
        output::assert_fields(&TickRecord {
            plan: 0,
            changed: 0,
        });
    }
}
