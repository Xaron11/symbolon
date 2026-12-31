//! The command-line definition (spec §10, ADR-0011).

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use symbolon_core::catalog::HashPolicy;
use symbolon_core::compare::Category;
use symbolon_core::hash::HashAlgo;
use symbolon_core::plan::{ActionKind, Tick};
use symbolon_core::source::EntryKind;

use crate::output::Format;

/// Compare file locations and report how exactly they differ.
#[derive(Debug, Parser)]
#[command(name = "symbolon", version = symbolon_core::VERSION, propagate_version = true)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: Global,
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// Options every command accepts.
#[derive(Debug, Args)]
pub(crate) struct Global {
    /// Catalog database [default: symbolon/catalog.db in the local data directory]
    #[arg(long, global = true, env = "SYMBOLON_CATALOG", value_name = "PATH")]
    pub(crate) catalog: Option<PathBuf>,
    /// Output format: table for people, json and csv for scripts
    #[arg(long, global = true, value_enum, default_value_t = Format::Table)]
    pub(crate) format: Format,
    /// Same as --format json
    #[arg(long, global = true, conflicts_with = "format")]
    pub(crate) json: bool,
    /// Print no progress or warnings, only results and errors
    #[arg(long, short, global = true)]
    pub(crate) quiet: bool,
}

impl Global {
    pub(crate) fn format(&self) -> Format {
        if self.json { Format::Json } else { self.format }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Manage saved locations
    #[command(subcommand)]
    Location(LocationCommand),
    /// Scan locations: record their files and hash contents as their policy says
    Scan(ScanArgs),
    /// Compare locations, or folders of them; exits 1 if anything differs
    Diff(DiffArgs),
    /// Save comparisons to use again: which locations, what each is for, and settings
    #[command(subcommand)]
    Job(JobCommand),
    /// Plan changes that make backups match a source, review and apply them, and undo that
    #[command(subcommand)]
    Plan(PlanCommand),
    /// List, restore or delete the files that plans removed or replaced in a backup
    #[command(subcommand)]
    Quarantine(QuarantineCommand),
    /// Write a location's latest complete scan to a .symbolon file, to compare it elsewhere
    Export(ExportArgs),
    /// Add a location from a .symbolon file, or update one with it
    Import(ImportArgs),
    /// List files with identical content within each location
    Dupes(DupesArgs),
    /// List phones connected over adb and whether they are ready
    Devices,
    /// Print a shell completion script, for example: symbolon completions bash > ~/.local/share/bash-completion/completions/symbolon
    Completions {
        /// The shell
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Write man pages for every command into a directory (for packagers)
    #[command(hide = true)]
    Man {
        /// Directory to write the pages into
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum JobCommand {
    /// Save a comparison: one source with its backups, or locations that are only compared
    Add {
        /// Its name
        name: String,
        #[command(flatten)]
        options: JobOptions,
    },
    /// List saved comparisons
    List,
    /// Show a saved comparison's sides, settings and last run
    Show {
        /// Its name
        name: String,
    },
    /// Scan and compare a saved comparison's locations, and leave a plan to review; asks nothing
    /// and changes no files
    Run {
        /// Its name
        name: String,
    },
    /// Change a saved comparison. What is not given stays, but a side given replaces all sides, and
    /// --ignore replaces all patterns
    Edit(JobEditArgs),
    /// Forget a saved comparison and its plan that waits for review; no files are touched
    Remove {
        /// Its name
        name: String,
    },
}

#[derive(Debug, Args)]
pub(crate) struct JobOptions {
    /// Where files are copied from, as LABEL or LABEL:folder/in/it; never written to
    #[arg(long, value_name = "SIDE")]
    pub(crate) source: Vec<String>,
    /// A location to bring in line with the source; repeatable
    #[arg(long, value_name = "SIDE")]
    pub(crate) backup: Vec<String>,
    /// A location that is only compared; repeatable
    #[arg(long, value_name = "SIDE")]
    pub(crate) compare: Vec<String>,
    /// How plans list files that a backup does not have (at first: ticked)
    #[arg(long = "new", value_enum, value_name = "HOW")]
    pub(crate) new_files: Option<TickArg>,
    /// How plans list files with other content in a backup, and moved ones (at first: ticked)
    #[arg(long, value_enum, value_name = "HOW")]
    pub(crate) changed: Option<TickArg>,
    /// How plans list files that only a backup has (at first: unticked)
    #[arg(long, value_enum, value_name = "HOW")]
    pub(crate) extra: Option<TickArg>,
    /// Give copies the permissions of the source file
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) permissions: Option<bool>,
    /// Match paths regardless of letter case
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) case_insensitive: Option<bool>,
    /// Match paths regardless of Unicode normalization (NFC and NFD spellings)
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub(crate) nfc: Option<bool>,
    /// Treat files with equal size and modification times within this tolerance as equal
    /// without hashing, for example 2s; `off` to hash them
    #[arg(long, value_name = "TOLERANCE", value_parser = parse_fast)]
    pub(crate) fast: Option<Fast>,
    /// Leave out paths matching a pattern in .gitignore syntax, on every side; repeatable
    #[arg(long = "ignore", value_name = "PATTERN")]
    pub(crate) ignore: Vec<String>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("change").required(true).multiple(true).args([
    "name", "source", "backup", "compare", "new_files", "changed", "extra", "permissions",
    "case_insensitive", "nfc", "fast", "ignore", "no_ignore",
])))]
pub(crate) struct JobEditArgs {
    /// The saved comparison's current name
    #[arg(value_name = "NAME")]
    pub(crate) job: String,
    /// A new name
    #[arg(long, value_name = "NEW_NAME")]
    pub(crate) name: Option<String>,
    /// Leave nothing out
    #[arg(long, conflicts_with = "ignore")]
    pub(crate) no_ignore: bool,
    #[command(flatten)]
    pub(crate) options: JobOptions,
}

/// How a plan lists a group of changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum TickArg {
    /// Listed and applied
    Ticked,
    /// Listed, and applied only once ticked
    Unticked,
    /// Not listed
    Omit,
}

impl From<TickArg> for Tick {
    fn from(tick: TickArg) -> Self {
        match tick {
            TickArg::Ticked => Self::Ticked,
            TickArg::Unticked => Self::Unticked,
            TickArg::Omit => Self::Omit,
        }
    }
}

/// The tolerance of the fast mode; `None` turns it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fast(pub(crate) Option<Duration>);

fn parse_fast(text: &str) -> Result<Fast, String> {
    if text == "off" {
        return Ok(Fast(None));
    }
    parse_duration(text).map(|tolerance| Fast(Some(tolerance)))
}

#[derive(Debug, Subcommand)]
pub(crate) enum PlanCommand {
    /// Compare a source with backups and save what would make them match; nothing is written yet
    Create(PlanCreateArgs),
    /// List plans, newest first
    List,
    /// Show a plan's changes
    Show {
        /// The plan's number, or the name of a saved comparison for its newest plan
        plan: String,
        #[command(flatten)]
        which: Which,
    },
    /// Include changes in a plan
    Tick(TickArgs),
    /// Leave changes out of a plan
    Untick(TickArgs),
    /// Show what applying a plan would do; with --apply, do it, or continue where it stopped
    Apply {
        /// The plan's number, or the name of a saved comparison for its newest plan
        plan: String,
        /// Write to the backups
        #[arg(long)]
        apply: bool,
        /// Do not ask for confirmation, also not whether an unknown folder is the right backup
        #[arg(long, short, requires = "apply")]
        yes: bool,
    },
    /// Take back what applying a plan did
    Undo {
        /// The plan's number, or the name of a saved comparison for the newest plan that was started
        plan: String,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
    /// Give up on a plan that stopped halfway, for example because a drive is lost; what was done
    /// stays, and can still be undone
    Close {
        /// The plan's number, or the name of a saved comparison for the newest plan that was started
        plan: String,
    },
    /// Throw away a plan that was not applied
    Discard {
        /// The plan's number, or the name of a saved comparison for its newest plan
        plan: String,
    },
}

#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags"
)]
pub(crate) struct PlanCreateArgs {
    /// Where files are copied from, as LABEL or LABEL:folder/in/it; never written to
    pub(crate) source: String,
    /// Locations to bring in line with it, as LABEL or LABEL:folder/in/it
    #[arg(required = true, value_name = "BACKUP")]
    pub(crate) backups: Vec<String>,
    /// Give copies the permissions of the source file
    #[arg(long)]
    pub(crate) permissions: bool,
    /// Match paths regardless of letter case
    #[arg(long)]
    pub(crate) case_insensitive: bool,
    /// Match paths regardless of Unicode normalization (NFC and NFD spellings)
    #[arg(long)]
    pub(crate) nfc: bool,
    /// Leave out paths matching a pattern in .gitignore syntax, on every side; repeatable
    #[arg(long = "ignore", value_name = "PATTERN")]
    pub(crate) ignore: Vec<String>,
    /// Do not hash files; those that may differ are listed as problems
    #[arg(long)]
    pub(crate) no_hash: bool,
    /// List every file that could not be hashed instead of counting them
    #[arg(long, short)]
    pub(crate) verbose: bool,
}

/// Which of a plan's changes.
#[derive(Debug, Args)]
pub(crate) struct Which {
    /// Only these kinds of change
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    pub(crate) only: Vec<ChangeArg>,
    /// Only this path in the backup and what is beneath it, including files that move out of it
    #[arg(long, value_name = "PATH", value_parser = parse_folder)]
    pub(crate) under: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("which").required(true).multiple(true).args(["only", "under", "all"])))]
pub(crate) struct TickArgs {
    /// The plan's number, or the name of a saved comparison for its newest plan
    pub(crate) plan: String,
    #[command(flatten)]
    pub(crate) which: Which,
    /// Every change
    #[arg(long, conflicts_with_all = ["only", "under"])]
    pub(crate) all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ChangeArg {
    /// New files
    Copy,
    /// Files with other content in the backup
    Replace,
    /// Files at another path in the backup
    Move,
    /// Files only the backup has; they go to its quarantine
    Remove,
    /// Empty folders
    Mkdir,
    /// Differences a plan cannot settle
    Problem,
}

impl From<ChangeArg> for ActionKind {
    fn from(change: ChangeArg) -> Self {
        match change {
            ChangeArg::Copy => Self::Copy,
            ChangeArg::Replace => Self::Replace,
            ChangeArg::Move => Self::Move,
            ChangeArg::Remove => Self::Quarantine,
            ChangeArg::Mkdir => Self::CreateDir,
            ChangeArg::Problem => Self::Problem,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum QuarantineCommand {
    /// List what is in a backup's quarantine, by the run that put it there
    List {
        /// The backup's label
        label: String,
    },
    /// Move the files of a run back to where they were; nothing is replaced
    Restore {
        /// The backup's label
        label: String,
        /// The run, as `quarantine list` shows it
        run: String,
    },
    /// Delete quarantined files for good
    Empty {
        /// The backup's label
        label: String,
        /// Only these runs [default: all]
        runs: Vec<String>,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// The location to export
    pub(crate) label: String,
    /// File to write, usually ending in .symbolon
    #[arg(long, short, value_name = "FILE")]
    pub(crate) output: PathBuf,
    /// Replace the file if it exists
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ImportArgs {
    /// The .symbolon file
    pub(crate) file: PathBuf,
    /// Add it as a new location with this label
    #[arg(long = "as", value_name = "LABEL", conflicts_with_all = ["into", "replace"])]
    pub(crate) as_label: Option<String>,
    /// Update this location with it: the same device saved under another label
    #[arg(long, value_name = "LABEL", conflicts_with = "replace")]
    pub(crate) into: Option<String>,
    /// Replace the data of the location with the file's label, although it is another device
    #[arg(long)]
    pub(crate) replace: bool,
    /// Update a location even when its own scan is newer than the file's
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags"
)]
pub(crate) struct DiffArgs {
    /// Locations to compare, as LABEL or LABEL:folder/in/it; two or more
    #[arg(required = true, num_args = 2.., value_name = "SIDE")]
    pub(crate) sides: Vec<String>,
    /// Match paths regardless of letter case
    #[arg(long)]
    pub(crate) case_insensitive: bool,
    /// Match paths regardless of Unicode normalization (NFC and NFD spellings)
    #[arg(long)]
    pub(crate) nfc: bool,
    /// Treat files with equal size and modification times within this tolerance as equal
    /// without hashing (shown as assumed), for example 2s or 500ms
    #[arg(long, value_name = "TOLERANCE", value_parser = parse_duration)]
    pub(crate) fast: Option<Duration>,
    /// Leave out paths matching a pattern in .gitignore syntax, on every side; repeatable
    #[arg(long = "ignore", value_name = "PATTERN")]
    pub(crate) ignore: Vec<String>,
    /// Do not hash files to decide unverified rows
    #[arg(long)]
    pub(crate) no_hash: bool,
    /// List only these categories
    #[arg(long, value_enum, value_delimiter = ',', value_name = "CATEGORY")]
    pub(crate) only: Vec<CategoryArg>,
    /// List identical rows too
    #[arg(long, conflicts_with = "only")]
    pub(crate) all: bool,
    /// List only files with this extension
    #[arg(long, value_name = "EXT")]
    pub(crate) ext: Option<String>,
    /// List only files of at least this many bytes
    #[arg(long, value_name = "BYTES")]
    pub(crate) min_size: Option<u64>,
    /// List only files of at most this many bytes
    #[arg(long, value_name = "BYTES")]
    pub(crate) max_size: Option<u64>,
    /// List only paths under this folder (relative to the compared folders)
    #[arg(long, value_name = "FOLDER")]
    pub(crate) under: Option<String>,
    /// List only rows with entries of these kinds
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    pub(crate) kind: Vec<KindArg>,
    /// Print the totals only
    #[arg(long)]
    pub(crate) summary: bool,
    /// List every file that could not be hashed instead of counting them
    #[arg(long, short)]
    pub(crate) verbose: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DupesArgs {
    /// Locations to search, as LABEL or LABEL:folder/in/it
    #[arg(required = true, value_name = "SIDE")]
    pub(crate) sides: Vec<String>,
    /// Ignore files smaller than this many bytes
    #[arg(long, value_name = "BYTES")]
    pub(crate) min_size: Option<u64>,
    /// Leave out paths matching a pattern in .gitignore syntax, in every location; repeatable
    #[arg(long = "ignore", value_name = "PATTERN")]
    pub(crate) ignore: Vec<String>,
    /// Do not hash files; only already hashed files are compared
    #[arg(long)]
    pub(crate) no_hash: bool,
    /// List every file that could not be hashed instead of counting them
    #[arg(long, short)]
    pub(crate) verbose: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CategoryArg {
    Identical,
    Different,
    #[value(alias = "only_in")]
    OnlyIn,
    Moved,
    Renamed,
    Collision,
    Unverified,
}

impl From<CategoryArg> for Category {
    fn from(category: CategoryArg) -> Self {
        match category {
            CategoryArg::Identical => Self::Identical,
            CategoryArg::Different => Self::Different,
            CategoryArg::OnlyIn => Self::OnlyIn,
            CategoryArg::Moved => Self::Moved,
            CategoryArg::Renamed => Self::Renamed,
            CategoryArg::Collision => Self::Collision,
            CategoryArg::Unverified => Self::Unverified,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum KindArg {
    File,
    Dir,
    Symlink,
}

impl From<KindArg> for EntryKind {
    fn from(kind: KindArg) -> Self {
        match kind {
            KindArg::File => Self::File,
            KindArg::Dir => Self::Dir,
            KindArg::Symlink => Self::Symlink,
        }
    }
}

/// A path without the slash that shells add when completing folders. An empty one, for example from
/// an unset variable in a script, must not stand for everything.
fn parse_folder(text: &str) -> Result<String, String> {
    match text.trim_end_matches('/') {
        "" => Err("this names no folder; use --all for every change".to_owned()),
        folder => Ok(folder.to_owned()),
    }
}

/// `500ms`, `2s`, `1.5s`, `3m`, `1h`; a bare number is seconds.
fn parse_duration(text: &str) -> Result<Duration, String> {
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let value: f64 = number
        .parse()
        .map_err(|_| format!("{text:?} is not a duration such as 2s or 500ms"))?;
    let seconds = match unit.trim() {
        "ms" => value / 1000.0,
        "" | "s" => value,
        "m" | "min" => value * 60.0,
        "h" => value * 3600.0,
        other => return Err(format!("unknown unit {other:?}; use ms, s, m or h")),
    };
    Duration::try_from_secs_f64(seconds).map_err(|e| e.to_string())
}

#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags"
)]
pub(crate) struct ScanArgs {
    /// Locations to scan, one after another
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    pub(crate) labels: Vec<String>,
    /// Scan every location of this computer
    #[arg(long)]
    pub(crate) all: bool,
    /// Hash every file, also in lazy locations
    #[arg(long)]
    pub(crate) full: bool,
    /// List every warning instead of counting them
    #[arg(long, short)]
    pub(crate) verbose: bool,
    /// When another device (or an empty mount point) is at a location's root, scan what is
    /// there as the location without asking; also when a location without a device ID was emptied
    #[arg(long, short)]
    pub(crate) yes: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum LocationCommand {
    /// Save a directory as a location
    Add(AddArgs),
    /// List saved locations
    List,
    /// Change a location's label, root or hash policy
    Set(SetArgs),
    /// Forget a location and everything recorded about it; its files are not touched
    Remove {
        /// The location's label
        label: String,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct AddArgs {
    /// Name for the location, used by every other command
    pub(crate) label: String,
    /// Directory holding the files, or a directory on a phone written adb:SERIAL:/PATH; leave
    /// SERIAL empty for the only connected phone
    pub(crate) path: PathBuf,
    /// When to hash contents: during every scan (eager) or only when a comparison needs it (lazy)
    #[arg(long, value_enum)]
    pub(crate) policy: Option<Policy>,
    /// Hash algorithm; only locations with the same algorithm can be compared
    #[arg(long, value_enum)]
    pub(crate) algo: Option<Algo>,
    /// Skip paths matching a pattern in .gitignore syntax; repeatable
    #[arg(long = "ignore", value_name = "PATTERN")]
    pub(crate) ignore: Vec<String>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("change").required(true).multiple(true).args(["new_label", "root", "policy"])))]
pub(crate) struct SetArgs {
    /// The location's current label
    pub(crate) label: String,
    /// New label
    #[arg(long = "label", value_name = "NEW_LABEL")]
    pub(crate) new_label: Option<String>,
    /// New root directory, for example where its device is mounted now; records the device
    /// found there
    #[arg(long, value_name = "PATH")]
    pub(crate) root: Option<PathBuf>,
    /// When to hash contents from now on: during every scan (eager) or only when a comparison
    /// needs it (lazy)
    #[arg(long, value_enum)]
    pub(crate) policy: Option<Policy>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum Policy {
    Lazy,
    Eager,
}

impl From<Policy> for HashPolicy {
    fn from(policy: Policy) -> Self {
        match policy {
            Policy::Lazy => Self::Lazy,
            Policy::Eager => Self::Eager,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum Algo {
    Blake3,
    Xxh3,
    Sha256,
}

impl From<Algo> for HashAlgo {
    fn from(algo: Algo) -> Self {
        match algo {
            Algo::Blake3 => Self::Blake3,
            Algo::Xxh3 => Self::Xxh3,
            Algo::Sha256 => Self::Sha256,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    #[test]
    fn definition_is_valid() {
        super::Cli::command().debug_assert();
    }

    #[test]
    fn durations_parse_with_units() {
        use std::time::Duration;
        let parse = super::parse_duration;
        assert_eq!(parse("2"), Ok(Duration::from_secs(2)));
        assert_eq!(parse("2s"), Ok(Duration::from_secs(2)));
        assert_eq!(parse("1.5s"), Ok(Duration::from_millis(1500)));
        assert_eq!(parse("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse("3m"), Ok(Duration::from_secs(180)));
        assert_eq!(parse("1h"), Ok(Duration::from_secs(3600)));
        assert!(parse("2 weeks").is_err());
        assert!(parse("fast").is_err());
        assert!(parse("").is_err());
    }
}
