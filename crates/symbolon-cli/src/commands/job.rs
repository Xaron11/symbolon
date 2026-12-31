//! `symbolon job`: saved comparisons (ADR-0029).

use std::io::{self, Write as _};

use anyhow::{anyhow, bail};
use serde::Serialize;
use symbolon_core::compare::Side;
use symbolon_core::job::{Job, JobError, JobSettings, JobSide, Jobs, NewJob};
use symbolon_core::plan::Role;

use super::open_catalog;
use crate::cli::{Global, JobCommand, JobEditArgs, JobOptions};
use crate::exit::Exit;
use crate::output::{self, Format, Record};

pub(super) fn run(global: &Global, command: &JobCommand) -> anyhow::Result<Exit> {
    let jobs = Jobs::open(&open_catalog(global)?)?;
    match command {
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
            print(global, &[job])?;
        }
        JobCommand::List => list(global, &jobs)?,
        JobCommand::Show { name } => show(global, &jobs.get(name)?)?,
        JobCommand::Edit(args) => print(global, &[edit(&jobs, args)?])?,
        JobCommand::Remove { name } => {
            jobs.remove(jobs.get(name)?.id)?;
            let removed = Removed { name: name.clone() };
            output::list(global.format(), "removed", &[removed])?;
        }
    }
    Ok(Exit::Success)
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

fn list(global: &Global, jobs: &Jobs) -> anyhow::Result<()> {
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
    print(global, &jobs)
}

fn print(global: &Global, jobs: &[Job]) -> anyhow::Result<()> {
    let records: Vec<_> = jobs.iter().map(JobRecord::new).collect();
    output::list(global.format(), "jobs", &records)
}

/// One saved comparison: as a table, a line per side and setting.
fn show(global: &Global, job: &Job) -> anyhow::Result<()> {
    if global.format() != Format::Table {
        return print(global, std::slice::from_ref(job));
    }
    let record = JobRecord::new(job);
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
    last_run: Option<String>,
    outcome: Option<&'static str>,
    detail: Option<String>,
    /// Sources, backups and compared sides as tables show them.
    #[serde(skip)]
    shown: [String; 3],
}

impl JobRecord {
    fn new(job: &Job) -> Self {
        let sides = |role| job.sides.iter().filter(move |side| side.role == role);
        let names = |role| -> Vec<String> { sides(role).map(|s| s.side.to_string()).collect() };
        let shown = [Role::Source, Role::Backup, Role::CompareOnly]
            .map(|role| sides(role).map(side_name).collect::<Vec<_>>().join(", "));
        let removed = job.sides.iter().filter(|side| side.removed);
        let removed: Vec<_> = removed.map(|side| side.side.label.as_str()).collect();
        let (plan, compare) = (&job.settings.plan, &job.settings.compare);
        let backups = names(Role::Backup);
        Self {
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
            last_run: job.last_run.as_ref().map(|run| output::time(run.at)),
            outcome: job.last_run.as_ref().map(|run| run.outcome.name()),
            detail: job.last_run.as_ref().and_then(|run| run.detail.clone()),
            shown,
        }
    }

    fn last_run_text(&self) -> String {
        match (self.outcome, &self.last_run) {
            (Some(outcome), Some(at)) => format!("{} {at}", outcome.replace('_', " ")),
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
        "last_run",
        "outcome",
        "detail",
    ];
    const HEADERS: &'static [&'static str] =
        &["NAME", "SOURCE", "BACKUPS", "ONLY COMPARED", "LAST RUN"];

    fn cells(&self) -> Vec<String> {
        let dash = |text: &String| if text.is_empty() { "-" } else { text }.to_owned();
        let mut cells = vec![self.name.clone()];
        cells.extend(self.shown.iter().map(dash));
        cells.push(self.last_run_text());
        cells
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
            last_run: None,
            outcome: None,
            detail: None,
            shown: Default::default(),
        });
        output::assert_fields(&Removed {
            name: String::new(),
        });
    }
}
