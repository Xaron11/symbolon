# 0029. Saved comparisons

- **Status:** Accepted
- **Date:** 2026-12-29

## Context

Until now, every comparison is set up from scratch: which locations, which one is the source, and with which options. People repeat the same few, such as three drives that should hold the same images. They want to set one up once and then only scan, look and copy, by hand or on a schedule.

## Decision

1. **Words.** A saved comparison is the setup that is kept: a name, its sides with their roles, and settings. The CLI and the code call it a job. A plan ([ADR-0028](0028-safe-writes.md)) stays what it was: a one-time list of changes. One-off comparisons and plans need no saving.
2. **Saved in the catalog**, next to locations and plans. The app and the CLI then share one list, and renaming a location breaks nothing. The alternative was a text file per comparison. It could be kept in a dotfiles repository, but labels and paths differ between computers, a rename would break it, and the app would have to rewrite a file that people edit by hand. Exports do not include saved comparisons.
3. **Two shapes.** Either every side is only compared (two or more sides), or there is exactly one source, at least one backup, and any number of sides that are only compared. Several sources, and sync between two locations, are planned and refused until then.
4. **Checked when saved.** The locations exist and use one hash algorithm, sources and backups are local and do not overlap, and the ignore patterns are valid. Nothing is scanned, and no drive has to be connected. Names follow the rules of location labels and are not only digits, which would look like a plan's number.
5. **Removing a location** keeps the saved comparison. It says which side is gone and under what name it was known.
6. **Removing a saved comparison** keeps the plans that were applied, so they can still be undone, and deletes one that waits for review. The number of a deleted plan is never used again, so nobody approves another plan by it. It is refused while a plan of it is only partly applied or undone.
7. **Ignore patterns** belong to the comparison, saved or not ([ADR-0010](0010-comparison-engine.md)), besides those of each location. A location's patterns are for files that should never be recorded; a comparison's are for what it should skip, so one location can be used in several ways.
8. **A run** follows moved drives, scans, compares and leaves a plan to review. It asks nothing and changes no files, so it can be scheduled. Whatever `scan` would ask about, such as another device at a location's place or an empty mount point, counts as not available.
9. **What is not available** is judged by its role. Without the source, or without any backup, the run stops and the waiting plan stays. One backup of several is skipped, and the plan covers the others. A location that is only compared is taken as it was last scanned, and stops the run if it never was. Errors that are not about one location, such as a full disk under the catalog, end the run as failed.
10. **One waiting plan.** A run replaces the plan that waits, in one transaction, so a run that fails or is stopped leaves the old one. A plan with nothing but problems is not kept. While a plan of the saved comparison is partly applied or undone, it cannot be run.
11. **Ticks are kept.** What a person ticks or unticks belongs to the saved comparison. It holds for the same change as long as the files in it have the same size and time, over later plans and also while a backup is away. A file that changed starts from the default again.
12. **Closing a plan** ends one that cannot be finished, for example because a drive is lost. What was done stays, what was not started is skipped, and it no longer blocks anything. A file that was being written is settled before the next plan writes to that drive. A plan that was being undone stays so and can be undone further later: it may have moved a file away without having put the old one back, and nothing else would know.
13. **No background service.** Schedules come from the system: systemd, cron or Task Scheduler start `symbolon job run`. A service of our own would have to be installed, kept running and updated on every platform, to do what these do already.

## Consequences

- A plan's number can be gone the next day, when a run has replaced it. Commands take the saved comparison's name instead. For `undo` and `close`, it means the newest plan that was started, because a newer one may wait.
- A skipped backup does not fail a run. It shows in the output, in `job list` and in the plan, which lacks that backup.
- Saved comparisons exist on one computer only and cannot be edited as text.
- The catalog schema grows by three tables (v7, see the [schema](../schema.md)).
