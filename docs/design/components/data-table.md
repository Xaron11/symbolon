# DataTable

Shows large result sets (hundreds of thousands of rows) as a sortable, selectable grid that stays smooth: only the visible rows exist, and rows are read page by page as the view moves.

## Data contract

A table reads its rows through a data source; the desktop app's bridge implements it over the catalog and comparison queries, a web client over HTTP, tests and the gallery in memory:

| Operation                    | Meaning                                                                                                              |
| ---------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| `count()`                    | Total number of rows.                                                                                                |
| `rows(offset, limit, sort?)` | Up to `limit` rows from `offset`, in the requested sort order (`column`, `asc` or `desc`) or the source's own order. |

The contract is offset-based, not cursor-based, so the table can jump anywhere (dragging the scrollbar, `G` for the last row) without reading earlier pages ([ADR-0022](../../adr/0022-design-system.md)). The table asks for whole pages (200 rows) around the viewport once scrolling has paused for 30 ms, so dragging the scrollbar reads only where it stops; pages already read show at once. It keeps at most 10 pages, never dropping the ones in view, and ignores answers for pages no longer in view or for an older sort. A failed read shows an inline error with Retry.

## Live updates

A source whose rows can change (a comparison being verified) offers `subscribe(onChange)`. On a change the table re-reads its count and the rows in view and drops its other cached pages. The scroll position and the active row stay; if the list shrank, the view and the active row move to its end. Rows on screen stay until their fresh page arrives, and answers from before the change are dropped. Selection is cleared, since it is by position. The table unsubscribes when it is removed.

## Anatomy

Sticky header (sunken surface, small secondary text) with a sort button for sortable columns; rows of `table.row.height` on the base surface; cells on one line, truncated with an ellipsis. The full value is in the cell's text (read by assistive technology) and its tooltip. Columns can be monospace (paths, hashes, sizes) and end-aligned (numbers); columns without a width share the remaining space but never shrink below `table.column.min`; header and rows always share the same columns, so a long value is cut, never widening its row; tables wider than their space scroll horizontally.

**States:** hovered row (hover tint) · selected rows (selected tint) · current row (selected tint once someone clicked a row or used the keys, whether or not the table has focus; plus the accent bar on its leading edge while it has focus; clicks and keys mark it the same way) · active cell (focus-colored outline, only after moving between columns with `h`/`l`; a click hides it again).

**Options:** a column can put a dot before its text (`marker`, a CSS color such as a category's) and a flat badge after it (`badge`, such as "Latest"). With `openOnClick` the rows lead somewhere (a scan, a location): one click opens a row, and rows show a pointer; otherwise a click marks the row and a double-click opens it. `onactive` reports each move to another row, so a details panel can follow it. `empty` says what an empty table means ("Nothing matches the filters."); until the first count arrives it says "Loading…". With `fit` the table is only as tall as its rows, up to the space it is given, for short lists such as the scan history. With `check` a leading square column holds a checkbox per row, for rows ticked by what they are (a path, a planned change) rather than by position: ticks belong to the view and survive sorting and refreshes. A row can go without one, and `disabled` shows them all read-only. Clicking a checkbox makes its row active but never opens it, and Space or `x` ticks the active row instead of selecting it. These messages sit beside the grid, not in it, since a grid may only hold rows.

## Keyboard

Focus the table with Tab; then the [list keys](../keyboard.md#in-tables-and-trees) apply: `j`/`k` or ↓/↑ move, `h`/`l` or ←/→ change the active column, `g g`/`G` or Home/End jump to the first or last row, `Ctrl+D`/`Ctrl+U` move half a page, PageUp/PageDown a page, Space or `x` select, Enter or `o` open, `s` sorts by the active column (ascending, descending, then the source's order), as does clicking a sortable header. Sorting clears the selection, which is by position. Clicking a row makes it active and double-clicking opens it; focus stays on the table.

## Accessibility

`role="grid"` with a label, `aria-rowcount` (the full count, not the rendered rows), `aria-multiselectable`; rows carry `aria-rowindex` and `aria-selected`; sortable headers `aria-sort`. The active cell is announced through `aria-activedescendant`, so focus stays on the grid while rows come and go.

## Responsive

Below 768px the table keeps its rows and scrolls horizontally (untested in M6). A card layout for phones is left to the mobile client, since cards need a different row height than the virtualization assumes.
