# Plan review

One plan (`/plans/<id>`): what would change on each backup, and which of it to apply ([ADR-0028](../../adr/0028-safe-writes.md)). Looking and ticking write nothing to any location.

**Header:** a [breadcrumb](../components/breadcrumb.md) ("Plans › Plan 7"); the source and its backups as the heading ("Laptop → USB, NAS") with the plan's status as a [badge](../components/badge.md) (Draft, Not finished, Applied, Undo not finished, Undone, Discarded); "Made 5 minutes ago. Nothing is written until you apply it."; for a draft **Discard…**, which asks first and then opens Plans. When the source or a backup was removed from Symbolon, an alert says "Laptop was removed from Symbolon. Make a new plan."

**A card per backup**, side by side while each has `plan.card.min-width`: its name and folder, "12.4 GiB to copy" (what is ticked of new and changed files) with "210 GiB free" or "Free space unknown", a warning when that is "Not enough space" or the backup is "Not connected" or somewhere else, then a line per kind of change that occurs, always in this order:

| Kind               | Means                                               | Ticked at the start              |
| ------------------ | --------------------------------------------------- | -------------------------------- |
| New folders        | Folders to create                                   | yes                              |
| New files          | Files the backup lacks                              | yes                              |
| Changed files      | The old file goes to the quarantine                 | unless the backup's needs a look |
| Moved files        | Moved on the backup instead of copied again         | yes                              |
| Only in the backup | The file goes to the quarantine; nothing is deleted | no                               |
| Problems           | Nothing is done; someone has to look                | cannot be ticked                 |

Each line has a checkbox, the kind's name after a dot in its color, how many changes and their size. The checkbox stands for the changes that need no look: a newer file on the backup is never ticked by it. It is mixed when some are ticked, and ticking a mixed one ticks the rest. "3 need a look, 0 ticked" stands under a line whose files need one. A click on the name shows that group in the table; a click on "need a look" shows only those.

**Changes** is a [table](../components/data-table.md) of single changes, a checkbox each: path (for a move "old/a.jpg → new/a.jpg"), change, backup (when there are several), size and a note ("Backup is newer", "Another kind of file is in the way"). Space or `x` ticks the current row. Once the plan is no draft, the ticks are read-only and a Status column says how far each change got, with the reason when it was left alone.

**Filters:** Show (All changes, or one kind), On (All backups, or one; missing with a single backup), In folder (applied with Enter or **Apply filter**; `Photos/` and `/Photos` mean `Photos`) and Only what needs a look. Beside "1,317 shown", **Tick all shown** and **Untick all shown** act on every row the filters show, also those not scrolled to. Tick all shown leaves out what needs a look unless the filter asks for exactly that; Untick all shown leaves out nothing.

**States:** loading (spinner); the cards appear before their free space, which a sleeping drive can take seconds to tell; an unknown id says "This plan no longer exists." with a link back to Plans; a plan changed elsewhere (in the CLI) says so in a toast and is read again.
