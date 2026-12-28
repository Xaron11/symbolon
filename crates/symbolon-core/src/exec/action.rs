//! What each kind of action does to the backup.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use super::Checkpoint;
use super::apply::{Side, Stop};
use super::copy::check_source;
use super::quarantine::{Reason, displace};
use super::recover::At;
use crate::beneath::{self, Dir};
use crate::catalog::CatalogError;
use crate::pathkey::RelPath;
use crate::plan::journal::{Effect, Journal};
use crate::plan::{Action, ActionKind, ActionStatus, FileRef, FileState, PlanError};
use crate::source::EntryKind;
use crate::source::reserved::TEMP_PREFIX;

const OPEN_FOLDER: &str = "cannot open the folder in the backup";

/// A path in the backup, split for use with a [`Dir`].
pub(super) struct Spot<'a> {
    pub(super) path: &'a RelPath,
    pub(super) folder: PathBuf,
    pub(super) name: OsString,
}

impl<'a> Spot<'a> {
    pub(super) fn at(&self) -> At<'_> {
        (&self.folder, &self.name)
    }

    pub(super) fn new(path: &'a RelPath) -> Result<Self, Stop> {
        let native = native(path)?;
        Ok(Self {
            path,
            folder: native.parent().unwrap_or(Path::new("")).to_path_buf(),
            name: native.file_name().unwrap_or_default().to_owned(),
        })
    }
}

impl Side<'_> {
    /// Does `action`, records it as done and returns how many bytes were copied.
    pub(super) fn perform(&self, journal: &mut Journal, action: &Action) -> Result<u64, Stop> {
        match action.kind {
            ActionKind::CreateDir => self.create_folder(journal, action).map(|()| 0),
            ActionKind::Copy | ActionKind::Replace => self.copy(journal, action),
            ActionKind::Move => self.rename(journal, action).map(|()| 0),
            ActionKind::Quarantine => self.remove(journal, action).map(|()| 0),
            ActionKind::Problem => Err(corrupt(action)),
        }
    }

    /// The name of the temporary file of `action`, the same whenever the run is continued.
    pub(super) fn temp_name(&self, action: &Action) -> String {
        format!("{TEMP_PREFIX}{}-{}", self.run.id, action.id)
    }

    fn create_folder(&self, journal: &mut Journal, action: &Action) -> Result<(), Stop> {
        let path = &action.target.path;
        let folders = path.ancestors().chain([path.clone()]).collect();
        self.new_folder(journal, &native(path)?, folders)?;
        let effect = Effect {
            folder: Some(path),
            ..Effect::default()
        };
        self.done(journal, action, &effect)
    }

    fn copy(&self, journal: &mut Journal, action: &Action) -> Result<u64, Stop> {
        let (source, expected) = source_of(action)?;
        let from = self.source_of(action).ok_or_else(|| corrupt(action))?;
        let file =
            beneath::open(&from.root, &native(&source.path)?).map_err(|source| {
                match source.kind() {
                    io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::InvalidInput => {
                        Stop::Skipped("the source file is no longer there".into())
                    }
                    _ => failed("cannot open the source file")(source),
                }
            })?;
        check_source(&file, expected)?;
        let to = Spot::new(&action.target.path)?;
        // Before copying what may be a large file, and again right before it gets its name.
        if action.kind == ActionKind::Replace {
            check_old(&self.folder_of_file(&to)?, &to.name, old_state(action)?)?;
        } else {
            self.check_vacant(&to)?;
        }

        let temp = self.temp_name(action);
        journal.started(action.id, &temp)?;
        self.checkpoint(Checkpoint::Started)?;
        let dir = self.new_folder(journal, &to.folder, to.path.ancestors().collect())?;
        let temp = OsString::from(temp);
        let result =
            self.copy_verified(&file, expected, &dir, &temp)
                .and_then(|(new, permissions)| {
                    journal.copied(action.id, &new)?;
                    self.checkpoint(Checkpoint::Copied)?;
                    if action.kind == ActionKind::Replace {
                        self.replace(journal, action, &dir, &temp, &to)?;
                    } else {
                        self.publish(journal, action, (&dir, &temp), (&dir, &to.name))?;
                    }
                    Ok((new, permissions))
                });
        match result {
            Ok((new, permissions)) => {
                if !permissions {
                    self.without_permissions
                        .set(self.without_permissions.get() + 1);
                }
                self.written(journal, action, &dir, &to, new)
            }
            Err(stop) => Err(without_temp(&dir, &temp, stop)),
        }
    }

    /// Quarantines the old version and gives the verified file `temp` its name.
    fn replace(
        &self,
        journal: &Journal,
        action: &Action,
        dir: &Dir,
        temp: &OsStr,
        to: &Spot<'_>,
    ) -> Result<(), Stop> {
        let kept = self.quarantine(journal, action, dir, to, Reason::Replaced)?;
        self.publish_or_restore(journal, action, &kept, (dir, temp), to)
    }

    /// Gives `temp` its name, or puts the old version back from the quarantine folder `kept`.
    pub(super) fn publish_or_restore(
        &self,
        journal: &Journal,
        action: &Action,
        kept: &Dir,
        (dir, temp): (&Dir, &OsStr),
        to: &Spot<'_>,
    ) -> Result<(), Stop> {
        let stop = match self
            .checkpoint(Checkpoint::Displaced)
            .and_then(|()| self.publish(journal, action, (dir, temp), (dir, &to.name)))
        {
            Ok(()) => return Ok(()),
            Err(stop @ (Stop::Crashed | Stop::Unsettled(_))) => return Err(stop),
            Err(stop) => stop,
        };
        match kept.rename_new(&to.name, dir, &to.name) {
            Ok(()) => {
                dir.sync()
                    .and_then(|()| kept.sync())
                    .map_err(|e| unsynced(&e))?;
                Err(stop)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(replaced_by_other()),
            Err(e) => Err(Stop::Unsettled(format!(
                "cannot put the old version of {} back from quarantine: {e}",
                to.path
            ))),
        }
    }

    fn rename(&self, journal: &mut Journal, action: &Action) -> Result<(), Stop> {
        let (source, state) = source_of(action)?;
        let from = Spot::new(&source.path)?;
        let to = Spot::new(&action.target.path)?;
        let from_dir = self.folder_of_file(&from)?;
        check_old(&from_dir, &from.name, state)?;
        self.check_vacant(&to)?;
        let to_dir = self.new_folder(journal, &to.folder, to.path.ancestors().collect())?;
        self.publish(
            journal,
            action,
            (&from_dir, &from.name),
            (&to_dir, &to.name),
        )?;
        from_dir.sync().map_err(|e| unsynced(&e))?;
        self.moved(journal, action, (&from, &to), state)
    }

    fn remove(&self, journal: &mut Journal, action: &Action) -> Result<(), Stop> {
        let spot = Spot::new(&action.target.path)?;
        let dir = self.folder_of_file(&spot)?;
        self.quarantine(journal, action, &dir, &spot, Reason::Removed)?;
        self.checkpoint(Checkpoint::Displaced)?;
        self.removed(journal, action, &spot)
    }

    /// Records that the copy is in its place in `dir`; returns its size.
    pub(super) fn written(
        &self,
        journal: &mut Journal,
        action: &Action,
        dir: &Dir,
        to: &Spot<'_>,
        mut new: FileState,
    ) -> Result<u64, Stop> {
        // Some filesystems round the time only when the file is closed.
        if let Ok(Some(found)) = dir.stat(&to.name) {
            new.mtime_ns = found.mtime_ns;
        }
        let read = self.source_of(action).map(|place| place.location.id);
        let effect = Effect {
            written: Some((to.path, &new)),
            read: read
                .zip(action.source.as_ref())
                .zip(new.digest.as_ref())
                .map(|((location, file), digest)| (location, file, digest)),
            ..Effect::default()
        };
        self.done(journal, action, &effect)?;
        Ok(new.size)
    }

    pub(super) fn moved(
        &self,
        journal: &mut Journal,
        action: &Action,
        (from, to): (&Spot<'_>, &Spot<'_>),
        state: &FileState,
    ) -> Result<(), Stop> {
        let effect = Effect {
            removed: Some(from.path),
            written: Some((to.path, state)),
            ..Effect::default()
        };
        self.done(journal, action, &effect)
    }

    pub(super) fn removed(
        &self,
        journal: &mut Journal,
        action: &Action,
        spot: &Spot<'_>,
    ) -> Result<(), Stop> {
        let effect = Effect {
            removed: Some(spot.path),
            ..Effect::default()
        };
        self.done(journal, action, &effect)
    }

    /// Moves the old file at `spot` into quarantine if it is still what the plan recorded.
    fn quarantine(
        &self,
        journal: &Journal,
        action: &Action,
        dir: &Dir,
        spot: &Spot<'_>,
        reason: Reason,
    ) -> Result<Dir, Stop> {
        let old = old_state(action)?;
        check_old(dir, &spot.name, old)?;
        journal.step(action.id, ActionStatus::Displacing)?;
        self.checkpoint(Checkpoint::Displacing)?;
        self.set_aside(&self.run.id, dir, spot, old, reason)
    }

    /// Moves the file at `spot` into the quarantine of `run`.
    pub(super) fn set_aside(
        &self,
        run: &str,
        dir: &Dir,
        spot: &Spot<'_>,
        state: &FileState,
        reason: Reason,
    ) -> Result<Dir, Stop> {
        displace(
            &self.place.root,
            run,
            (dir, &spot.folder, &spot.name),
            spot.path,
            state,
            reason,
        )
    }

    /// Gives the file `from` its final place, where nothing may be yet.
    pub(super) fn publish(
        &self,
        journal: &Journal,
        action: &Action,
        (from, name): (&Dir, &OsStr),
        (to, to_name): (&Dir, &OsStr),
    ) -> Result<(), Stop> {
        journal.step(action.id, ActionStatus::Publishing)?;
        self.rename_new((from, name), (to, to_name))
    }

    pub(super) fn rename_new(
        &self,
        (from, name): (&Dir, &OsStr),
        (to, to_name): (&Dir, &OsStr),
    ) -> Result<(), Stop> {
        self.checkpoint(Checkpoint::Publishing)?;
        from.rename_new(name, to, to_name).map_err(|source| {
            if source.kind() == io::ErrorKind::AlreadyExists {
                taken()
            } else {
                failed("cannot give the file its name")(source)
            }
        })?;
        self.checkpoint(Checkpoint::Published)?;
        to.sync().map_err(|e| unsynced(&e))
    }

    fn done(
        &self,
        journal: &mut Journal,
        action: &Action,
        effect: &Effect<'_>,
    ) -> Result<(), Stop> {
        Ok(journal.done(action.id, self.place.location.id, effect)?)
    }

    /// Opens a folder of the backup. A folder that is created could be in an empty mount point
    /// after the drive went away, so the location is checked before and after that. From then on
    /// the open folder stays on its filesystem.
    pub(super) fn folder(&self, path: &Path, create: bool) -> Result<Dir, Stop> {
        if create {
            self.still_there()?;
        }
        let dir = Dir::open(&self.place.root, path, create).map_err(failed(OPEN_FOLDER))?;
        if create {
            self.still_there()?;
        }
        Ok(dir)
    }

    /// Opens the folder `path` of the backup and creates what is missing of it, so that undoing the
    /// plan can remove it again. `folders` are the folders that `path` consists of.
    fn new_folder(
        &self,
        journal: &Journal,
        path: &Path,
        folders: Vec<RelPath>,
    ) -> Result<Dir, Stop> {
        self.still_there()?;
        let mut created = Vec::new();
        let dir = Dir::open_with(&self.place.root, path, Some(&mut created));
        self.still_there()?;
        // Recorded only now: after a crash in between, a folder stays, but none that someone else
        // created is ever removed.
        let created: Vec<_> = folders
            .into_iter()
            .enumerate()
            .filter(|(index, _)| created.contains(index))
            .map(|(_, folder)| folder)
            .collect();
        journal.created(self.run.plan, self.place.side, &created)?;
        dir.map_err(failed(OPEN_FOLDER))
    }

    /// Removes a folder of the backup; `false` if it is in use, or is no longer a folder.
    pub(super) fn remove_folder(&self, path: &RelPath) -> io::Result<bool> {
        let Ok(spot) = Spot::new(path) else {
            return Ok(false);
        };
        let removed = Dir::open(&self.place.root, &spot.folder, false).and_then(|dir| {
            dir.remove_dir(&spot.name)?;
            dir.sync()
        });
        match removed {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::DirectoryNotEmpty
                        | io::ErrorKind::AlreadyExists
                        | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(false)
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(true),
        }
    }

    fn still_there(&self) -> Result<(), Stop> {
        match self.place.gone(&self.run.catalog) {
            Some(reason) => Err(Stop::Hopeless(reason)),
            None => Ok(()),
        }
    }

    /// The folder of a file that the plan found at `spot`.
    fn folder_of_file(&self, spot: &Spot<'_>) -> Result<Dir, Stop> {
        Dir::open(&self.place.root, &spot.folder, false).map_err(|source| match source.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => missing(),
            _ => failed(OPEN_FOLDER)(source),
        })
    }

    fn check_vacant(&self, spot: &Spot<'_>) -> Result<(), Stop> {
        let found = match Dir::open(&self.place.root, &spot.folder, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            dir => dir.and_then(|dir| dir.stat(&spot.name)),
        };
        match found.map_err(failed("cannot look at the destination"))? {
            None => Ok(()),
            Some(_) => Err(taken()),
        }
    }
}

/// Checks that the backup's file `name` is still what the plan recorded.
fn check_old(dir: &Dir, name: &OsStr, old: &FileState) -> Result<(), Stop> {
    let found = dir
        .stat(name)
        .map_err(failed("cannot look at the backup's file"))?
        .ok_or_else(missing)?;
    if found.kind == EntryKind::File && found.size == old.size && found.mtime_ns == old.mtime_ns {
        Ok(())
    } else {
        Err(Stop::Skipped(
            "the backup's file changed since the plan was made".into(),
        ))
    }
}

pub(super) fn source_of(action: &Action) -> Result<(&FileRef, &FileState), Stop> {
    action
        .source
        .as_ref()
        .and_then(|source| Some((source, source.state.as_ref()?)))
        .ok_or_else(|| corrupt(action))
}

pub(super) fn old_state(action: &Action) -> Result<&FileState, Stop> {
    action.old.as_ref().ok_or_else(|| corrupt(action))
}

fn corrupt(action: &Action) -> Stop {
    PlanError::from(CatalogError::Corrupt(format!("plan action {}", action.id))).into()
}

fn taken() -> Stop {
    Stop::Skipped("there is already something at the destination".into())
}

/// Removes the temporary file after an action ended with `stop`, unless it must be looked at again.
pub(super) fn without_temp(dir: &Dir, temp: &OsStr, stop: Stop) -> Stop {
    if matches!(stop, Stop::Crashed | Stop::Unsettled(_)) {
        return stop;
    }
    match dir.remove_file(temp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Stop::Unsettled(format!("cannot remove a temporary file: {e}"))
        }
        _ => stop,
    }
}

/// For a replacement whose old version cannot return, because its place is taken.
pub(super) fn replaced_by_other() -> Stop {
    Stop::Skipped("a file appeared at the destination; the old version is in quarantine".into())
}

fn missing() -> Stop {
    Stop::Skipped("the backup's file is no longer there".into())
}

pub(super) fn failed(context: &'static str) -> impl Fn(io::Error) -> Stop {
    move |source| {
        if beneath::has_two_names(&source) {
            return Stop::Unsettled(format!("{context}: {source}"));
        }
        if source.kind() == io::ErrorKind::CrossesDevices {
            return Stop::Failed {
                context,
                source: io::Error::new(
                    source.kind(),
                    "the folder is on another filesystem than the rest of the backup",
                ),
            };
        }
        Stop::Failed { context, source }
    }
}

/// For a folder that could not be flushed after a file in it was renamed.
pub(super) fn unsynced(error: &io::Error) -> Stop {
    Stop::Unsettled(format!("cannot write the folder to the disk: {error}"))
}

fn native(path: &RelPath) -> Result<PathBuf, Stop> {
    path.to_native(Path::new(""))
        .map_err(|e| PlanError::from(CatalogError::Corrupt(e.to_string())).into())
}
