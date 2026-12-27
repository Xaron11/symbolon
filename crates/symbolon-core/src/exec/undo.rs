//! Taking back finished actions. Nothing is recorded between the steps: each time, what is on the
//! disk tells which of them were taken already (ADR-0028).

use std::ffi::OsStr;

use super::Checkpoint;
use super::action::{Spot, old_state, source_of, unsynced};
use super::apply::{Side, Stop};
use super::quarantine::{Reason, files_folder};
use super::recover::{At, Settled};
use crate::beneath::Dir;
use crate::plan::journal::{Effect, Journal, UNDO_SUFFIX};
use crate::plan::{Action, ActionKind, ActionStatus, FileState};

impl Side<'_> {
    /// Undoes `action`; `None` if it turns out that it was not done.
    pub(super) fn undo_action(
        &self,
        journal: &mut Journal,
        action: &Action,
    ) -> Result<Option<u64>, Stop> {
        if action.status != ActionStatus::Done
            && let Settled::Undone = self.settle(journal, action)?
        {
            journal.unchanged(action.id, ActionStatus::Planned, None)?;
            return Ok(None);
        }
        self.take_back(journal, action)
            .map_err(|stop| self.unless_hopeless(action, stop))?;
        Ok(Some(0))
    }

    fn take_back(&self, journal: &mut Journal, action: &Action) -> Result<(), Stop> {
        let target = Spot::new(&action.target.path)?;
        let files = files_folder(&self.run.id, &target.folder);
        let kept: At<'_> = (&files, &target.name);
        let effect = match action.kind {
            // A folder that was created may have been there before, or be in use by now.
            ActionKind::CreateDir | ActionKind::Problem => Effect::default(),
            ActionKind::Copy => {
                self.take_away(action, &target, action.target.state.as_ref())?;
                Effect {
                    removed: Some(target.path),
                    ..Effect::default()
                }
            }
            ActionKind::Replace => {
                let old = old_state(action)?;
                self.undo_replace(action, kept, &target, old)?;
                Effect {
                    written: Some((target.path, old)),
                    ..Effect::default()
                }
            }
            ActionKind::Move => {
                let (source, state) = source_of(action)?;
                let from = Spot::new(&source.path)?;
                self.bring_back(action, target.at(), &from, state)?;
                let effect = Effect {
                    removed: Some(target.path),
                    written: Some((from.path, state)),
                    ..Effect::default()
                };
                return Ok(journal.undone(action.id, self.place.location.id, &effect)?);
            }
            ActionKind::Quarantine => {
                let old = old_state(action)?;
                self.bring_back(action, kept, &target, old)?;
                Effect {
                    written: Some((target.path, old)),
                    ..Effect::default()
                }
            }
        };
        Ok(journal.undone(action.id, self.place.location.id, &effect)?)
    }

    fn undo_replace(
        &self,
        action: &Action,
        kept: At<'_>,
        target: &Spot<'_>,
        old: &FileState,
    ) -> Result<(), Stop> {
        let new = action.target.state.as_ref();
        let is_new = match new {
            Some(new) => self.holds(target.at(), new)?,
            None => false,
        };
        if !is_new && self.is_old(target.at(), old)? {
            return self.remove_twin(action, kept, target.at());
        }
        if !self.is_old(kept, old)? {
            return Err(not_kept());
        }
        // Everything is ready before the new version goes, because there is no file until the old
        // one is back.
        let from = self.folder(kept.0, false)?;
        let to = self.folder(&target.folder, true)?;
        self.take_away(action, target, new)?;
        self.put_back((&from, kept.1), (&to, &target.name))
            .map_err(|stop| match stop {
                Stop::Failed { context, source } => Stop::Unsettled(format!("{context}: {source}")),
                stop => stop,
            })
    }

    /// Moves the file that the plan wrote at `target` to the quarantine of the undo.
    fn take_away(
        &self,
        action: &Action,
        target: &Spot<'_>,
        state: Option<&FileState>,
    ) -> Result<(), Stop> {
        let changed = || Stop::Skipped("the file changed since the plan was applied".into());
        let state = state.ok_or_else(changed)?;
        let run = format!("{}{UNDO_SUFFIX}", self.run.id);
        let files = files_folder(&run, &target.folder);
        let away: At<'_> = (&files, &target.name);
        self.remove_twin(action, away, target.at())?;
        if self.holds(target.at(), state)? {
            let dir = self.folder(&target.folder, false)?;
            self.checkpoint(Checkpoint::Displacing)?;
            self.set_aside(&run, &dir, target, state, Reason::Removed)?;
            return self.checkpoint(Checkpoint::Displaced);
        }
        if self.look(target.at())?.is_none() && self.holds(away, state)? {
            return Ok(());
        }
        Err(changed())
    }

    /// Moves a file from `from` back to `to`, where it was before.
    fn bring_back(
        &self,
        action: &Action,
        from: At<'_>,
        to: &Spot<'_>,
        state: &FileState,
    ) -> Result<(), Stop> {
        self.remove_twin(action, from, to.at())?;
        if !self.is_old(from, state)? {
            return if self.is_old(to.at(), state)? {
                Ok(())
            } else {
                Err(not_kept())
            };
        }
        if self.look(to.at())?.is_some() {
            return Err(in_the_way());
        }
        let from_dir = self.folder(from.0, false)?;
        let to_dir = self.folder(&to.folder, true)?;
        self.put_back((&from_dir, from.1), (&to_dir, &to.name))
    }

    fn put_back(
        &self,
        (from, name): (&Dir, &OsStr),
        (to, to_name): (&Dir, &OsStr),
    ) -> Result<(), Stop> {
        self.rename_new((from, name), (to, to_name))
            .map_err(|stop| match stop {
                Stop::Skipped(_) => in_the_way(),
                stop => stop,
            })?;
        from.sync().map_err(|e| unsynced(&e))
    }
}

fn in_the_way() -> Stop {
    Stop::Skipped("there is another file where the old one was".into())
}

fn not_kept() -> Stop {
    Stop::Skipped("the old file is no longer there, or it changed".into())
}
