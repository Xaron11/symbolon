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

## Consequences

- Saved comparisons exist on one computer only and cannot be edited as text.
- The catalog schema grows by three tables (v7, see the [schema](../schema.md)).
