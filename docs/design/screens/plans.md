# Plans screen

Every plan, newest first (`/plans`): what is still to be reviewed, and what was done. A plan outlives the comparison it was made from, so it can be reviewed today, applied when the drive is plugged in and undone next week.

**Plans** are a [table](../components/data-table.md): the source and its backups ("Laptop → USB, NAS"), the status (Draft, Not finished, Applied, Undo not finished, Undone, Discarded), when it was made and when it was applied or undone ("—" until then). One click, Enter or `o` opens the [plan](plan-review.md). The list shows no totals, since counting the changes of every plan would be slow.

**A plan that stopped early**, because it was cancelled, a drive went away or the app was closed, has an alert above the table: "Plan 7 is not finished." with a link to continue or undo it. When the app starts, a toast says the same.

**States:** loading (spinner); "No plans yet", "Compare two locations, then choose Make a plan." with a link to Compare; an alert when the plans cannot be read.
