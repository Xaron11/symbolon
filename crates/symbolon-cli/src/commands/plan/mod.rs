//! `symbolon plan`: making, reviewing and editing plans (ADR-0028).

mod run;
mod show;

use serde::Serialize;
use symbolon_core::catalog::Catalog;
use symbolon_core::compare::{CompareOptions, Comparison, Side};
use symbolon_core::exec::Executor;
use symbolon_core::pathkey::KeyOptions;
use symbolon_core::plan::{
    ActionFilter, ActionKind, PlanError, PlanId, PlanInfo, PlanOptions, PlanSide, Plans, Role,
    Selection,
};
use symbolon_core::query::Page;

use super::{diff, follow, open_catalog};
use crate::cli::{Global, PlanCommand, PlanCreateArgs, TickArgs, Which};
use crate::exit::Exit;
use crate::interrupt;
use crate::output::{self, Record};

pub(super) fn run(global: &Global, command: &PlanCommand) -> anyhow::Result<Exit> {
    let catalog = open_catalog(global)?;
    let plans = Plans::open(&catalog)?;
    match command {
        PlanCommand::Create(args) => create(global, &catalog, &plans, args),
        PlanCommand::List => list(global, &plans),
        PlanCommand::Show { id, which } => {
            let info = plans.get(PlanId::from_i64(*id))?;
            let shown = show::Shown {
                info: &info,
                totals: &info.totals,
                left: &Executor::remaining(&catalog, info.id)?.totals,
            };
            show::print(global.format(), &catalog, &plans, &shown, &filter(which))?;
            Ok(Exit::Success)
        }
        PlanCommand::Tick(args) => tick(global, &plans, args, true),
        PlanCommand::Untick(args) => tick(global, &plans, args, false),
        PlanCommand::Apply { id, apply, yes } => {
            let info = plans.get(PlanId::from_i64(*id))?;
            if *apply {
                run::apply(global, &catalog, &plans, &info, *yes)
            } else {
                run::dry_run(global, &catalog, &plans, &info)
            }
        }
        PlanCommand::Undo { id, yes } => {
            let info = plans.get(PlanId::from_i64(*id))?;
            run::undo(global, &catalog, &plans, &info, *yes)
        }
        PlanCommand::Discard { id } => {
            plans.discard(PlanId::from_i64(*id))?;
            if !global.quiet {
                eprintln!("plan {id} discarded");
            }
            Ok(Exit::Success)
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
    let options = CompareOptions::default().keys(KeyOptions {
        nfc: args.nfc,
        case_insensitive: args.case_insensitive,
    });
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

fn tick(global: &Global, plans: &Plans, args: &TickArgs, ticked: bool) -> anyhow::Result<Exit> {
    let id = PlanId::from_i64(args.id);
    let kinds: Vec<Option<ActionKind>> = if args.which.only.is_empty() {
        vec![None]
    } else {
        args.which.only.iter().map(|&k| Some(k.into())).collect()
    };
    let mut changed = 0;
    for kind in kinds {
        let selection = Selection::Under {
            kind,
            prefix: args.which.under.clone().unwrap_or_default(),
        };
        changed += plans.tick(id, &selection, ticked)?;
    }
    let record = TickRecord {
        plan: args.id,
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
struct PlanRecord {
    id: i64,
    status: &'static str,
    created_at: String,
    /// When it was applied or undone.
    finished_at: Option<String>,
    source: String,
    /// Separated by `, `.
    backups: String,
    actions: u64,
    ticked: u64,
    /// Size of the ticked files to copy.
    copy_bytes: u64,
    /// Differences that the plan cannot settle; part of `actions`.
    problems: u64,
}

impl PlanRecord {
    fn new(info: &PlanInfo) -> Self {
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
    ];
    const HEADERS: &'static [&'static str] = &[
        "PLAN", "STATUS", "CREATED", "SOURCE", "BACKUPS", "CHANGES", "TICKED", "TO COPY",
        "PROBLEMS",
    ];

    fn cells(&self) -> Vec<String> {
        vec![
            self.id.to_string(),
            self.status.to_owned(),
            self.created_at.clone(),
            self.source.clone(),
            self.backups.clone(),
            (self.actions - self.problems).to_string(),
            self.ticked.to_string(),
            output::size(self.copy_bytes),
            self.problems.to_string(),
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
        });
        output::assert_fields(&TickRecord {
            plan: 0,
            changed: 0,
        });
    }
}
