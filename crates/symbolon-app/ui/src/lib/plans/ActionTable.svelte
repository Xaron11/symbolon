<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import {
		backend,
		planActions,
		type ActionFilter,
		type ActionView,
		type ChangeHub,
		type PlanHeaderView
	} from '../api/index.ts';
	import DataTable, { type Column } from '../components/DataTable/DataTable.svelte';
	import { formatBytes } from '../format';
	import { actionStatusText, kindInfo, noteText } from './kinds';

	interface Props {
		plan: PlanHeaderView;
		/** Read once; give the table a new `{#key}` to show another filter. */
		filter: ActionFilter;
		/** Signals that ticks or progress changed the rows. */
		changes: ChangeHub;
		readonly: boolean;
		ontick: (action: ActionView, ticked: boolean) => void;
	}

	let { plan, filter, changes, readonly, ontick }: Props = $props();
	const api = backend();

	const columns = $derived<Column<ActionView>[]>([
		{
			id: 'path',
			header: 'Path',
			cell: (a: ActionView) => (a.from === null ? a.path : `${a.from} → ${a.path}`),
			mono: true
		},
		{
			id: 'change',
			header: 'Change',
			cell: (a: ActionView) => kindInfo(a.kind).change,
			marker: (a: ActionView) => `var(--sy-category-${kindInfo(a.kind).token}-fg)`,
			width: 140
		},
		...(plan.sides.filter((s) => s.role === 'Backup').length > 1
			? [
					{
						id: 'backup',
						header: 'Backup',
						cell: (a: ActionView) => plan.sides[a.side]?.label ?? '',
						width: 90
					}
				]
			: []),
		{
			id: 'size',
			header: 'Size',
			cell: (a: ActionView) => (a.size === null ? '' : formatBytes(a.size)),
			mono: true,
			align: 'end',
			width: 80
		},
		{
			id: 'note',
			header: 'Note',
			cell: (a: ActionView) => (a.note === null ? '' : noteText(a.note)),
			width: 180
		},
		...(readonly
			? [{ id: 'status', header: 'Status', cell: (a: ActionView) => actionStatusText(a) }]
			: [])
	]);
	const check = $derived({
		label: (a: ActionView) => `Apply ${a.path}`,
		state: (a: ActionView) => (a.kind === 'Problem' ? undefined : a.ticked),
		toggle: (a: ActionView) => {
			ontick(a, !a.ticked);
		},
		disabled: readonly
	});
</script>

<DataTable
	source={planActions(api, plan.id, filter, changes)}
	{columns}
	{check}
	label="Changes"
	empty="Nothing matches the filters."
	fit
/>
