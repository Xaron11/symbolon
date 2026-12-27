//! Settling the actions that an earlier run left halfway. The journal says where to look, and what
//! is on the disk decides (ADR-0028).

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

use super::action::{Spot, failed, replaced_by_other, source_of, unsynced, without_temp};
use super::apply::{Side, Stop};
use super::quarantine::files_folder;
use crate::beneath::{self, Dir, Found};
use crate::hash::Digest;
use crate::plan::journal::Journal;
use crate::plan::{Action, ActionKind, FileState};
use crate::source::EntryKind;

/// What became of an action that was left halfway.
pub(super) enum Settled {
    /// It is finished; so many bytes were copied for it.
    Done(u64),
    /// Everything is as before it was started.
    Undone,
}

/// A folder and a name in it. The folder may be missing.
pub(super) type At<'a> = (&'a Path, &'a OsStr);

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
        let target = to.at();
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
        if action.kind == ActionKind::Replace {
            self.remove_twin(action, kept, target)?;
        }
        // Only this action puts a file there, so it is the old version whatever it holds.
        if action.kind == ActionKind::Replace && self.look(kept)?.is_some() {
            if self.look(target)?.is_some() {
                self.remove_if_there(temp_at)?;
                return Err(replaced_by_other());
            }
            let kept = self.folder(&files, false)?;
            let dir = self.folder(&to.folder, true)?;
            if let Some(new) = usable {
                self.publish_or_restore(journal, action, &kept, (&dir, &temp), &to)
                    .map_err(|stop| without_temp(&dir, &temp, stop))?;
                let new = new.clone();
                return Ok(Settled::Done(
                    self.written(journal, action, &dir, &to, new)?,
                ));
            }
            kept.rename_new(&to.name, &dir, &to.name)
                .map_err(failed("cannot put the old version back from quarantine"))?;
            dir.sync()
                .and_then(|()| kept.sync())
                .map_err(|e| unsynced(&e))?;
        } else if let Some(new) = usable
            && action.kind == ActionKind::Copy
            && self.look(target)?.is_none()
        {
            let dir = self.folder(&to.folder, false)?;
            self.publish(journal, action, (&dir, &temp), (&dir, &to.name))
                .map_err(|stop| without_temp(&dir, &temp, stop))?;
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
        self.remove_twin(action, from.at(), to.at())?;
        if !self.is_old(to.at(), state)? || self.look(from.at())?.is_some() {
            return Ok(Settled::Undone);
        }
        self.moved(journal, action, (&from, &to), state)?;
        Ok(Settled::Done(0))
    }

    fn settle_removal(&self, journal: &mut Journal, action: &Action) -> Result<Settled, Stop> {
        let spot = Spot::new(&action.target.path)?;
        let files = files_folder(&self.run.id, &spot.folder);
        let kept: At<'_> = (&files, &spot.name);
        self.remove_twin(action, kept, spot.at())?;
        if self.look(kept)?.is_none() {
            return Ok(Settled::Undone);
        }
        self.removed(journal, action, &spot)?;
        Ok(Settled::Done(0))
    }

    pub(super) fn look(&self, (folder, name): At<'_>) -> Result<Option<(Dir, Found)>, Stop> {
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
    pub(super) fn holds(&self, at: At<'_>, state: &FileState) -> Result<bool, Stop> {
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

    /// Whether the file there is the one that the plan recorded as `state` in the backup: by size
    /// and time, as when it was moved, or by content.
    pub(super) fn is_old(&self, at: At<'_>, state: &FileState) -> Result<bool, Stop> {
        let same = self.look(at)?.is_some_and(|(_, found)| {
            found.kind == EntryKind::File
                && found.size == state.size
                && found.mtime_ns == state.mtime_ns
        });
        Ok(same || (state.digest.is_some() && self.holds(at, state)?))
    }

    fn digest(&self, (folder, name): At<'_>, size: u64) -> Result<Option<Digest>, Stop> {
        let file = beneath::open(&self.place.root, &folder.join(name)).map_err(failed(LOOK))?;
        self.hash(&file, None, size, LOOK)
    }

    /// Removes the file at `extra` if it is the same as the one at `file`: without a rename that
    /// never replaces, a file has both names for a moment.
    pub(super) fn remove_twin(
        &self,
        action: &Action,
        extra: At<'_>,
        file: At<'_>,
    ) -> Result<(), Stop> {
        // Both names could be one and the same, for example on a filesystem that ignores case. So
        // one is set aside, and it is only deleted if the other one is still there.
        let aside = OsString::from(format!("{}-twin", self.temp_name(action)));
        let aside_at: At<'_> = (extra.0, &aside);
        if self.look(aside_at)?.is_none() {
            if !self.same(extra, file)? {
                return Ok(());
            }
            let dir = self.folder(extra.0, false)?;
            dir.rename_new(extra.1, &dir, &aside)
                .map_err(failed(REMOVE))?;
        }
        let dir = self.folder(extra.0, false)?;
        if self.same(aside_at, file)? {
            dir.remove_file(&aside).map_err(failed(REMOVE))?;
        } else {
            dir.rename_new(&aside, &dir, extra.1)
                .map_err(failed(REMOVE))?;
        }
        dir.sync().map_err(|e| unsynced(&e))
    }

    /// Whether there are two files with the same content, size and time.
    fn same(&self, a: At<'_>, b: At<'_>) -> Result<bool, Stop> {
        let (Some((_, found)), Some((_, other))) = (self.look(a)?, self.look(b)?) else {
            return Ok(false);
        };
        Ok(found.kind == EntryKind::File
            && found == other
            && self.digest(a, found.size)? == self.digest(b, other.size)?)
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
