//! `symbolon job`: saved comparisons (ADR-0029).

use std::io::{self, Write as _};

use anyhow::{anyhow, bail};
use serde::Serialize;
use symbolon_core::compare::{Side, Summary};
use symbolon_core::job::{
    Job, JobError, JobEvent, JobReport, JobSettings, JobSide, Jobs, NewJob, Outcome, Unavailable,
};
use symbolon_core::plan::{PlanId, PlanInfo, Plans, Role};
use symbolon_core::scan::{ScanEvent, ScanOptions};

use super::diff::{self, Hashing, SummaryRecord};
use super::plan::{self, PlanRecord};
use super::{follow, open_catalog, scan};
use crate::cli::{Global, JobCommand, JobEditArgs, JobOptions};
use crate::exit::{Exit, Refused};
use crate::interrupt;
use crate::output::{self, Format, Record};
use crate::progress::Progress;

pub(super) fn run(global: &Global, command: &JobCommand) -> anyhow::Result<Exit> {
    let catalog = open_catalog(global)?;
    let jobs = Jobs::open(&catalog)?;
    let plans = Plans::open(&catalog)?;
    match command {
        JobCommand::Run { name } => return run_job(global, &jobs, &plans, name),
        JobCommand::Add { name, options } => {
            let mut settings = JobSettings::default();
            change(&mut settings, options);
            let sides = sides(options)?;
            check_plan_options(&sides, options)?;
            let job = jobs.add(&NewJob {
                name: name.clone(),
                sides,
                settings,
            })?;
            print(global, &plans, &[job])?;
        }
        JobCommand::List => list(global, &jobs, &plans)?,
        JobCommand::Show { name } => show(global, &plans, &jobs.get(name)?)?,
        JobCommand::Edit(args) => print(global, &plans, &[edit(&jobs, args)?])?,
        JobCommand::Remove { name } => {
            jobs.remove(jobs.get(name)?.id).map_err(plan::unfinished)?;
            let removed = Removed { name: name.clone() };
            output::list(global.format(), "removed", &[removed])?;
        }
    }
    Ok(Exit::Success)
}

fn run_job(global: &Global, jobs: &Jobs, plans: &Plans, name: &str) -> anyhow::Result<Exit> {
    let job = jobs.get(name)?;
    interrupt::install()?;
    let mut progress = Progress::new(global.quiet);
    let mut hashing = Hashing::new(global.quiet, false);
    let result = jobs.run(
        job.id,
        &ScanOptions::default(),
        interrupt::requested,
        |event| match event {
            JobEvent::Followed { label, from, to } if !global.quiet => {
                progress.clear();
                follow::followed(&label, &from, &to);
            }
            JobEvent::Scan { label, event } => match event {
                ScanEvent::Progress(update) => progress.show(&scan::describe(&label, &update)),
                ScanEvent::Note(note) if !global.quiet => {
                    progress.clear();
                    eprintln!("{label}: {note}");
                }
                _ => {}
            },
            JobEvent::Resolve(event) => hashing.show(&mut progress, event),
            JobEvent::Planning => progress.show("making the plan"),
            _ => {}
        },
    );
    progress.clear();
    let report = result.map_err(plan::unfinished)?;
    let plan = report.plan.map(|id| plans.get(id)).transpose()?;
    let plan = plan.as_ref().map(PlanRecord::new);
    let record = RunRecord::new(&job.name, &report, plan.as_ref());
    match &report.summary {
        Some(summary) if report.outcome == Outcome::Compared => {
            print_compared(global, record, summary)?;
        }
        _ => output::list(global.format(), "runs", &[record])?,
    }
    let reasons = |list: &[Unavailable], what: &str| -> Vec<String> {
        list.iter()
            .map(|u| output::printable(&format!("{}: {what}{}", u.label, u.reason)).into_owned())
            .collect()
    };
    match report.outcome {
        Outcome::Interrupted => return Ok(Exit::Interrupted),
        Outcome::Stopped => {
            let reasons = reasons(&report.skipped, "").join("\n  ");
            return Err(Refused(format!("{name:?} was not compared:\n  {reasons}")).into());
        }
        _ if global.quiet => return Ok(Exit::Success),
        _ => {}
    }
    for line in reasons(&report.skipped, "skipped, ") {
        eprintln!("{line}");
    }
    for recorded in &report.recorded {
        let line = format!(
            "{}: compared as scanned at {}, {}",
            recorded.label,
            output::time(recorded.scanned_at),
            recorded.reason
        );
        eprintln!("{}", output::printable(&line));
    }
    // A name that needs quotes, which shells do differently, is replaced by the number.
    let simple = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let plan = match report.plan {
        Some(id) if !name.chars().all(simple) || name.starts_with('-') => id.to_string(),
        _ => name.to_owned(),
    };
    if report.problems > 0 {
        let problems = output::count(report.problems, "problem");
        if report.plan.is_some() {
            eprintln!("{problems}; see `symbolon plan show {plan} --only problem`");
        } else {
            eprintln!(
                "{problems} that a plan cannot settle; `symbolon diff` shows the differences"
            );
        }
    }
    match report.outcome {
        Outcome::Planned => eprintln!(
            "review it with `symbolon plan show {plan}`, then `symbolon plan apply {plan} --apply`"
        ),
        Outcome::UpToDate => eprintln!("nothing to do"),
        _ => {}
    }
    Ok(Exit::Success)
}

/// A run that makes no plan, with the totals of the comparison. CSV has room for one table only.
fn print_compared(global: &Global, record: RunRecord, summary: &Summary) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Compared<'a> {
        runs: [RunRecord; 1],
        summary: SummaryRecord<'a>,
    }
    match global.format() {
        Format::Json => {
            let mut out = io::stdout().lock();
            let compared = Compared {
                runs: [record],
                summary: SummaryRecord(summary),
            };
            serde_json::to_writer_pretty(&mut out, &compared)?;
            writeln!(out)?;
        }
        Format::Table => {
            output::list(global.format(), "runs", &[record])?;
            let mut out = io::stdout().lock();
            writeln!(out)?;
            diff::totals_table(&mut out, summary)?;
            out.flush()?;
        }
        Format::Csv => output::list(global.format(), "runs", &[record])?,
    }
    Ok(())
}

/// The sides given on the command line: sources, then backups, then what is only compared.
fn sides(options: &JobOptions) -> anyhow::Result<Vec<(Side, Role)>> {
    let roles = [
        (&options.source, Role::Source),
        (&options.backup, Role::Backup),
        (&options.compare, Role::CompareOnly),
    ];
    let mut sides = Vec::new();
    for (specs, role) in roles {
        for spec in specs {
            sides.push((spec.parse()?, role));
        }
    }
    Ok(sides)
}

/// Refuses options for plans when nothing would make one.
fn check_plan_options(sides: &[(Side, Role)], options: &JobOptions) -> anyhow::Result<()> {
    let ticks = [options.new_files, options.changed, options.extra];
    let given = options.permissions.is_some() || ticks.iter().any(Option::is_some);
    if given && !sides.is_empty() && sides.iter().all(|(_, role)| *role == Role::CompareOnly) {
        bail!(
            "--new, --changed, --extra and --permissions are for plans, which need a --source \
             and a --backup"
        );
    }
    Ok(())
}

/// Applies the options that were given.
fn change(settings: &mut JobSettings, options: &JobOptions) {
    let (plan, compare) = (&mut settings.plan, &mut settings.compare);
    for (tick, given) in [
        (&mut plan.new_files, options.new_files),
        (&mut plan.changed, options.changed),
        (&mut plan.extra, options.extra),
    ] {
        if let Some(given) = given {
            *tick = given.into();
        }
    }
    for (setting, given) in [
        (&mut plan.permissions, options.permissions),
        (&mut compare.keys.nfc, options.nfc),
        (&mut compare.keys.case_insensitive, options.case_insensitive),
    ] {
        if let Some(given) = given {
            *setting = given;
        }
    }
    if let Some(fast) = options.fast {
        compare.assume_equal_within = fast.0;
    }
    if !options.ignore.is_empty() {
        compare.ignore.clone_from(&options.ignore);
    }
}

fn edit(jobs: &Jobs, args: &JobEditArgs) -> anyhow::Result<Job> {
    let job = jobs.get(&args.job)?;
    let mut sides = sides(&args.options)?;
    let replaced = !sides.is_empty();
    if !replaced {
        // Another location may have the label by now, so it is not taken for the removed one.
        if let Some(gone) = job.sides.iter().find(|side| side.removed) {
            bail!(
                "location {:?} was removed; name all sides of {:?} again, with --source, --backup \
                 or --compare",
                gone.side.label,
                job.name
            );
        }
        sides = job.sides.into_iter().map(|s| (s.side, s.role)).collect();
    }
    check_plan_options(&sides, &args.options)?;
    let mut settings = job.settings;
    change(&mut settings, &args.options);
    if args.no_ignore {
        settings.compare.ignore.clear();
    }
    let name = args.name.clone().unwrap_or(job.name);
    let new = NewJob {
        name,
        sides,
        settings,
    };
    jobs.update(job.id, &new).map_err(|error| match error {
        JobError::Shape(_) if replaced => {
            anyhow!("{error}; the sides given to edit replace all sides it had")
        }
        error => error.into(),
    })
}

fn list(global: &Global, jobs: &Jobs, plans: &Plans) -> anyhow::Result<()> {
    let jobs = jobs.list()?;
    if jobs.is_empty() && global.format() == Format::Table {
        if !global.quiet {
            eprintln!(
                "No saved comparisons yet. Add one with: symbolon job add <NAME> --source <LABEL> \
                 --backup <LABEL>"
            );
        }
        return Ok(());
    }
    print(global, plans, &jobs)
}

fn print(global: &Global, plans: &Plans, jobs: &[Job]) -> anyhow::Result<()> {
    let records = jobs
        .iter()
        .map(|job| JobRecord::new(plans, job))
        .collect::<anyhow::Result<Vec<_>>>()?;
    output::list(global.format(), "jobs", &records)
}

/// One saved comparison: as a table, a line per side and setting.
fn show(global: &Global, plans: &Plans, job: &Job) -> anyhow::Result<()> {
    if global.format() != Format::Table {
        return print(global, plans, std::slice::from_ref(job));
    }
    let record = JobRecord::new(plans, job)?;
    let mut rows = vec![["name".to_owned(), job.name.clone()]];
    for side in &job.sides {
        rows.push([side.role.name().to_owned(), side_name(side)]);
    }
    let yes_no = |on: bool| if on { "yes" } else { "no" }.to_owned();
    if record.kind == "backup" {
        rows.extend([
            ["new files".to_owned(), record.new_files.to_owned()],
            ["changed files".to_owned(), record.changed.to_owned()],
            ["files only in a backup".to_owned(), record.extra.to_owned()],
            ["copy permissions".to_owned(), yes_no(record.permissions)],
        ]);
    }
    let fast = job.settings.compare.assume_equal_within;
    rows.extend([
        [
            "ignore letter case".to_owned(),
            yes_no(record.case_insensitive),
        ],
        ["ignore Unicode form".to_owned(), yes_no(record.nfc)],
        [
            "fast".to_owned(),
            fast.map_or_else(|| "off".to_owned(), |tolerance| format!("{tolerance:?}")),
        ],
    ]);
    let patterns = &job.settings.compare.ignore;
    rows.extend(patterns.iter().map(|p| ["ignore".to_owned(), p.clone()]));
    rows.push(["last run".to_owned(), record.last_run_text()]);
    let detail = record.detail.as_deref().unwrap_or_default();
    rows.extend(detail.lines().map(|line| [String::new(), line.to_owned()]));
    if let Some(plan) = record.waiting_plan {
        rows.push(["plan to review".to_owned(), plan.to_string()]);
    }
    let mut out = io::stdout().lock();
    let rows = rows.into_iter().map(Vec::from);
    output::table(&mut out, &["SETTING", "VALUE"], rows)?;
    out.flush()?;
    Ok(())
}

fn side_name(side: &JobSide) -> String {
    if side.removed {
        format!("{} (removed)", side.side)
    } else {
        side.side.to_string()
    }
}

/// A saved comparison with its settings and last run.
#[derive(Debug, Serialize)]
struct JobRecord {
    name: String,
    /// `backup`, or `compare` if all sides are only compared.
    kind: &'static str,
    source: String,
    /// Separated by `, `.
    backups: String,
    /// Sides that are only compared, separated by `, `.
    compared: String,
    /// Labels of sides whose location was removed, separated by `, `.
    removed: String,
    new_files: &'static str,
    changed: &'static str,
    extra: &'static str,
    permissions: bool,
    case_insensitive: bool,
    nfc: bool,
    fast_ms: Option<u128>,
    /// One pattern per line.
    ignore: String,
    /// The number of the plan that waits for review.
    waiting_plan: Option<i64>,
    last_run: Option<String>,
    outcome: Option<&'static str>,
    detail: Option<String>,
    /// Sources, backups and compared sides as tables show them.
    #[serde(skip)]
    shown: [String; 3],
}

impl JobRecord {
    fn new(plans: &Plans, job: &Job) -> anyhow::Result<Self> {
        let sides = |role| job.sides.iter().filter(move |side| side.role == role);
        let names = |role| -> Vec<String> { sides(role).map(|s| s.side.to_string()).collect() };
        let shown = [Role::Source, Role::Backup, Role::CompareOnly]
            .map(|role| sides(role).map(side_name).collect::<Vec<_>>().join(", "));
        let removed = job.sides.iter().filter(|side| side.removed);
        let removed: Vec<_> = removed.map(|side| side.side.label.as_str()).collect();
        let (plan, compare) = (&job.settings.plan, &job.settings.compare);
        let backups = names(Role::Backup);
        let newest = plans.of_job(job.id)?.map(|id| plans.get(id)).transpose()?;
        Ok(Self {
            name: job.name.clone(),
            kind: if backups.is_empty() {
                "compare"
            } else {
                "backup"
            },
            source: names(Role::Source).join(", "),
            backups: backups.join(", "),
            compared: names(Role::CompareOnly).join(", "),
            removed: removed.join(", "),
            new_files: plan.new_files.name(),
            changed: plan.changed.name(),
            extra: plan.extra.name(),
            permissions: plan.permissions,
            case_insensitive: compare.keys.case_insensitive,
            nfc: compare.keys.nfc,
            fast_ms: compare.assume_equal_within.map(|t| t.as_millis()),
            ignore: compare.ignore.join("\n"),
            waiting_plan: newest.filter(PlanInfo::is_waiting).map(|p| p.id.get()),
            last_run: job.last_run.as_ref().map(|run| output::time(run.at)),
            outcome: job.last_run.as_ref().map(|run| run.outcome.name()),
            detail: job.last_run.as_ref().and_then(|run| run.detail.clone()),
            shown,
        })
    }

    /// Labels of what the last run could not read. Each line of the detail starts with one, unless
    /// the run failed.
    fn not_available(&self) -> Vec<&str> {
        if self.outcome == Some(Outcome::Failed.name()) {
            return Vec::new();
        }
        let lines = self.detail.as_deref().unwrap_or_default().lines();
        lines
            .filter_map(|line| Some(line.split_once(": ")?.0))
            .collect()
    }

    fn last_run_text(&self) -> String {
        match (self.outcome, &self.last_run) {
            (Some(outcome), Some(at)) => {
                let text = format!("{} {at}", outcome.replace('_', " "));
                let away = self.not_available();
                if away.is_empty() {
                    text
                } else {
                    format!("{text}, {} not available", away.join(", "))
                }
            }
            _ => "never".to_owned(),
        }
    }
}

impl Record for JobRecord {
    const FIELDS: &'static [&'static str] = &[
        "name",
        "kind",
        "source",
        "backups",
        "compared",
        "removed",
        "new_files",
        "changed",
        "extra",
        "permissions",
        "case_insensitive",
        "nfc",
        "fast_ms",
        "ignore",
        "waiting_plan",
        "last_run",
        "outcome",
        "detail",
    ];
    const HEADERS: &'static [&'static str] = &[
        "NAME",
        "SOURCE",
        "BACKUPS",
        "ONLY COMPARED",
        "LAST RUN",
        "TO REVIEW",
    ];

    fn cells(&self) -> Vec<String> {
        let dash = |text: &String| if text.is_empty() { "-" } else { text }.to_owned();
        let mut cells = vec![self.name.clone()];
        cells.extend(self.shown.iter().map(dash));
        cells.push(self.last_run_text());
        cells.push(number(self.waiting_plan));
        cells
    }
}

fn number(number: Option<i64>) -> String {
    number.map_or_else(|| "-".to_owned(), |n| n.to_string())
}

/// What a run did.
#[derive(Debug, Serialize)]
struct RunRecord {
    job: String,
    outcome: &'static str,
    plan: Option<i64>,
    ticked: u64,
    /// Size of the ticked files to copy.
    copy_bytes: u64,
    /// Differences that a plan cannot settle.
    problems: u64,
    /// Labels of locations that were not available, separated by `, `.
    skipped: String,
    /// Labels of locations that were compared as last scanned, separated by `, `.
    recorded: String,
}

impl RunRecord {
    fn new(job: &str, report: &JobReport, plan: Option<&PlanRecord>) -> Self {
        let skipped: Vec<_> = report.skipped.iter().map(|u| u.label.as_str()).collect();
        let recorded: Vec<_> = report.recorded.iter().map(|r| r.label.as_str()).collect();
        Self {
            job: job.to_owned(),
            outcome: report.outcome.name(),
            plan: report.plan.map(PlanId::get),
            ticked: plan.map_or(0, |p| p.ticked),
            copy_bytes: plan.map_or(0, |p| p.copy_bytes),
            problems: report.problems,
            skipped: skipped.join(", "),
            recorded: recorded.join(", "),
        }
    }
}

impl Record for RunRecord {
    const FIELDS: &'static [&'static str] = &[
        "job",
        "outcome",
        "plan",
        "ticked",
        "copy_bytes",
        "problems",
        "skipped",
        "recorded",
    ];
    const HEADERS: &'static [&'static str] = &[
        "NAME", "OUTCOME", "PLAN", "TICKED", "TO COPY", "PROBLEMS", "SKIPPED",
    ];

    fn cells(&self) -> Vec<String> {
        vec![
            self.job.clone(),
            self.outcome.replace('_', " "),
            number(self.plan),
            self.ticked.to_string(),
            output::size(self.copy_bytes),
            self.problems.to_string(),
            if self.skipped.is_empty() {
                "-".to_owned()
            } else {
                self.skipped.clone()
            },
        ]
    }
}

#[derive(Debug, Serialize)]
struct Removed {
    name: String,
}

impl Record for Removed {
    const FIELDS: &'static [&'static str] = &["name"];
    const HEADERS: &'static [&'static str] = &["REMOVED"];

    fn cells(&self) -> Vec<String> {
        vec![self.name.clone()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_match_the_records() {
        output::assert_fields(&JobRecord {
            name: String::new(),
            kind: "",
            source: String::new(),
            backups: String::new(),
            compared: String::new(),
            removed: String::new(),
            new_files: "",
            changed: "",
            extra: "",
            permissions: false,
            case_insensitive: false,
            nfc: false,
            fast_ms: None,
            ignore: String::new(),
            waiting_plan: None,
            last_run: None,
            outcome: None,
            detail: None,
            shown: Default::default(),
        });
        output::assert_fields(&RunRecord {
            job: String::new(),
            outcome: "",
            plan: None,
            ticked: 0,
            copy_bytes: 0,
            problems: 0,
            skipped: String::new(),
            recorded: String::new(),
        });
        output::assert_fields(&Removed {
            name: String::new(),
        });
    }
}
