//! Settling the actions that an earlier run left halfway. The journal says where to look, and what
//! is on the disk decides (ADR-0028).

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

use super::action::{Spot, failed, old_state, replaced_by_other, source_of, unsynced};
use super::apply::{Side, Stop};
use super::quarantine::files_folder;
use crate::beneath::{self, Dir, Found};
use crate::hash::Digest;
use crate::plan::journal::Journal;
use crate::plan::{Action, ActionKind, FileState};
use crate::source::EntryKind;
use crate::source::reserved::TEMP_PREFIX;

/// What became of an action that was left halfway.
pub(super) enum Settled {
    /// It is finished; so many bytes were copied for it.
    Done(u64),
    /// Everything is as before it was started.
    Undone,
}

/// A folder and a name in it. The folder may be missing.
type At<'a> = (&'a Path, &'a OsStr);

impl Side<'_> {
    pub(super) fn settle(&self, journal: &mut Journal, action: &Action) -> Result<Settled, Stop> {
        let settled = match action.kind {
            ActionKind::Copy | ActionKind::Replace => self.settle_copy(journal, action),
            ActionKind::Move => self.settle_move(journal, action),
            ActionKind::Quarantine => self.settle_removal(journal, action),
            ActionKind::CreateDir | ActionKind::Problem => Ok(Settled::Undone),
        };
        settled.map_err(|stop| match stop {
            Stop::Failed { context, source } => Stop::Unsettled(format!("{context}: {source}")),
            stop => stop,
        })
    }

    fn settle_copy(&self, journal: &mut Journal, action: &Action) -> Result<Settled, Stop> {
        let to = Spot::new(&action.target.path)?;
        let target: At<'_> = (&to.folder, &to.name);
        let temp = OsString::from(self.temp_name(action));
        let temp_at: At<'_> = (&to.folder, &temp);
        let new = action.target.state.as_ref();
        if let Some(new) = new
            && self.holds(target, new)?
        {
            self.remove_if_there(temp_at)?;
            let dir = self.folder(&to.folder, false)?;
            dir.sync().map_err(|e| unsynced(&e))?;
            return Ok(Settled::Done(self.written(
                journal,
                action,
                &dir,
                &to,
                new.clone(),
            )?));
        }

        let usable = match new {
            Some(new) if self.holds(temp_at, new)? => Some(new),
            _ => None,
        };
        let files = files_folder(&self.run.id, &to.folder);
        let kept: At<'_> = (&files, &to.name);
        if action.kind == ActionKind::Replace && self.holds(kept, old_state(action)?)? {
            if self.holds(target, old_state(action)?)? {
                self.remove_twin(kept, target)?;
            } else if self.look(target)?.is_some() {
                self.remove_if_there(temp_at)?;
                return Err(replaced_by_other());
            } else {
                let kept = self.folder(&files, false)?;
                let dir = self.folder(&to.folder, true)?;
                if let Some(new) = usable {
                    self.publish_or_restore(journal, action, &kept, (&dir, &temp), &to)?;
                    let new = new.clone();
                    return Ok(Settled::Done(
                        self.written(journal, action, &dir, &to, new)?,
                    ));
                }
                kept.rename_new(&to.name, &dir, &to.name)
                    .map_err(failed("cannot put the old version back from quarantine"))?;
                dir.sync().map_err(|e| unsynced(&e))?;
            }
        } else if let Some(new) = usable
            && action.kind == ActionKind::Copy
            && self.look(target)?.is_none()
        {
            let dir = self.folder(&to.folder, false)?;
            self.publish(journal, action, (&dir, &temp), (&dir, &to.name))?;
            let new = new.clone();
            return Ok(Settled::Done(
                self.written(journal, action, &dir, &to, new)?,
            ));
        }
        self.remove_if_there(temp_at)?;
        Ok(Settled::Undone)
    }

    fn settle_move(&self, journal: &mut Journal, action: &Action) -> Result<Settled, Stop> {
        let (source, state) = source_of(action)?;
        let from = Spot::new(&source.path)?;
        let to = Spot::new(&action.target.path)?;
        if !self.holds((&to.folder, &to.name), state)? {
            return Ok(Settled::Undone);
        }
        self.remove_twin((&from.folder, &from.name), (&to.folder, &to.name))?;
        self.moved(journal, action, (&from, &to), state)?;
        Ok(Settled::Done(0))
    }

    fn settle_removal(&self, journal: &mut Journal, action: &Action) -> Result<Settled, Stop> {
        let spot = Spot::new(&action.target.path)?;
        let old = old_state(action)?;
        let files = files_folder(&self.run.id, &spot.folder);
        if !self.holds((&files, &spot.name), old)? {
            return Ok(Settled::Undone);
        }
        if self.holds((&spot.folder, &spot.name), old)? {
            self.remove_twin((&files, &spot.name), (&spot.folder, &spot.name))?;
            return Ok(Settled::Undone);
        }
        self.removed(journal, action, &spot)?;
        Ok(Settled::Done(0))
    }

    fn look(&self, (folder, name): At<'_>) -> Result<Option<(Dir, Found)>, Stop> {
        let dir = match Dir::open(&self.place.root, folder, false) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            dir => dir.map_err(failed(LOOK))?,
        };
        let found = dir.stat(name).map_err(failed(LOOK))?;
        Ok(found.map(|found| (dir, found)))
    }

    /// Whether the file there has the content of `state`, or its size and time if its content is
    /// not known.
    fn holds(&self, at: At<'_>, state: &FileState) -> Result<bool, Stop> {
        let Some((_, found)) = self.look(at)? else {
            return Ok(false);
        };
        if found.kind != EntryKind::File || found.size != state.size {
            return Ok(false);
        }
        match &state.digest {
            Some(digest) => Ok(self.digest(at, found.size)?.as_ref() == Some(digest)),
            None => Ok(found.mtime_ns == state.mtime_ns),
        }
    }

    fn digest(&self, (folder, name): At<'_>, size: u64) -> Result<Option<Digest>, Stop> {
        let file = beneath::open(&self.place.root, &folder.join(name)).map_err(failed(LOOK))?;
        self.hash(&file, None, size, LOOK)
    }

    /// Removes the file at `extra` if it is the same as the one at `file`: without a rename that
    /// never replaces, a file has both names for a moment.
    fn remove_twin(&self, extra: At<'_>, file: At<'_>) -> Result<(), Stop> {
        let (Some((dir, twin)), Some((_, found))) = (self.look(extra)?, self.look(file)?) else {
            return Ok(());
        };
        if twin.kind == EntryKind::File
            && twin == found
            && self.digest(extra, twin.size)? == self.digest(file, found.size)?
        {
            // Both names could be one and the same, for example on a filesystem that ignores
            // case. Then the other one disappears as well, and the file gets its name back.
            let aside = OsString::from(format!("{TEMP_PREFIX}{}-twin", self.run.id));
            dir.rename_new(extra.1, &dir, &aside)
                .map_err(failed(REMOVE))?;
            if self.look(file)?.is_some() {
                dir.remove_file(&aside).map_err(failed(REMOVE))?;
            } else {
                dir.rename_new(&aside, &dir, extra.1)
                    .map_err(failed(REMOVE))?;
            }
            dir.sync().map_err(|e| unsynced(&e))?;
        }
        Ok(())
    }

    fn remove_if_there(&self, at: At<'_>) -> Result<(), Stop> {
        match self.look(at)? {
            Some((dir, _)) => dir.remove_file(at.1).map_err(failed(REMOVE)),
            None => Ok(()),
        }
    }
}

const LOOK: &str = "cannot look at what an earlier run left";
const REMOVE: &str = "cannot remove what an earlier run left";
