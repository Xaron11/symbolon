<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import { TriangleAlert } from '@lucide/svelte';
	import type {
		ActionFilter,
		BackupView,
		ChangeKind,
		GroupView,
		PlanSideView
	} from '../api/index.ts';
	import { formatBytes } from '../format';
	import { groupTick, KINDS, notHereText } from './kinds';

	interface Props {
		side: PlanSideView;
		/** The changes on this backup. */
		groups: readonly GroupView[];
		/** Where it is now; undefined until it answered. */
		now?: BackupView | undefined;
		readonly: boolean;
		/** Ticks or unticks the changes of a kind that need no look. */
		ontick: (kind: ChangeKind, ticked: boolean) => void;
		/** Shows a group, or only what needs a look in it, in the table. */
		onshow: (filter: Pick<ActionFilter, 'kind' | 'noted'>) => void;
	}

	let { side, groups, now, readonly, ontick, onshow }: Props = $props();
	const id = $props.id();
	const count = new Intl.NumberFormat('en-US');
	const copied = $derived(
		groups
			.filter((g) => g.kind === 'New' || g.kind === 'Changed')
			.reduce((sum, g) => sum + g.tickedBytes, 0)
	);
	const free = $derived.by(() => {
		if (!now || now.state.type === 'NotHere' || now.state.type === 'Removed') return '';
		return now.freeBytes === null
			? ' · Free space unknown'
			: ` · ${formatBytes(now.freeBytes)} free`;
	});
	const warning = $derived.by(() => {
		if (now?.state.type === 'NotHere') return notHereText(now.state.status);
		const room = now?.freeBytes ?? null;
		return !readonly && room !== null && room < copied ? 'Not enough space' : undefined;
	});
	const shown = $derived(
		KINDS.flatMap((info) => {
			const group = groups.find((g) => g.kind === info.name && g.actions > 0);
			return group ? [{ info, group, tick: groupTick(group) }] : [];
		})
	);
	const needLook = (group: GroupView) =>
		`${count.format(group.noted)} ${group.noted === 1 ? 'needs' : 'need'} a look, ${count.format(group.notedTicked)} ticked`;
</script>

<section class="sy-backup-card" aria-labelledby="{id}-name">
	<header>
		<h3 id="{id}-name">{side.label}</h3>
		<span class="root sy-mono" title={side.root}>
			{side.subpath ? `${side.root}/${side.subpath}` : side.root}
		</span>
	</header>
	{#if !readonly}<p class="space">{formatBytes(copied)} to copy{free}</p>{/if}
	{#if warning}
		<p class="warning"><TriangleAlert aria-hidden="true" /><span>{warning}</span></p>
	{/if}
	<ul>
		{#each shown as { info, group, tick } (info.name)}
			<li>
				<span class="box">
					{#if tick !== 'none'}
						<input
							type="checkbox"
							aria-label={info.label}
							checked={tick === 'on'}
							indeterminate={tick === 'mixed'}
							disabled={readonly}
							onchange={(event) => {
								// It shows the totals, which change once the backend has ticked.
								event.currentTarget.checked = tick === 'on';
								event.currentTarget.indeterminate = tick === 'mixed';
								ontick(info.name, tick !== 'on');
							}}
						/>
					{/if}
				</span>
				<button
					type="button"
					class="name"
					style:--kind="var(--sy-category-{info.token}-fg)"
					onclick={() => {
						onshow({ kind: info.name });
					}}
				>
					{info.label}
				</button>
				<span class="number sy-mono">{count.format(group.actions)}</span>
				<span class="number sy-mono">{group.bytes > 0 ? formatBytes(group.bytes) : ''}</span>
				{#if info.name !== 'Problem' && group.noted > 0}
					<button
						type="button"
						class="more look"
						onclick={() => {
							onshow({ kind: info.name, noted: true });
						}}
					>
						{needLook(group)}
					</button>
				{/if}
				{#if info.hint}<span class="more hint">{info.hint}</span>{/if}
			</li>
		{:else}
			<li><span class="more hint">Nothing to do here.</span></li>
		{/each}
	</ul>
</section>

<style>
	.sy-backup-card {
		display: grid;
		align-content: start;
		gap: var(--sy-space-8);
		min-width: 0;
		padding: var(--sy-space-12);
		border: var(--sy-border-width-default) solid var(--sy-color-border-default);
		border-radius: var(--sy-panel-radius);
		background: var(--sy-color-surface-raised);
	}

	header {
		display: flex;
		align-items: baseline;
		gap: var(--sy-space-8);
		min-width: 0;
	}

	h3 {
		margin: 0;
		font-size: var(--sy-font-size-body);
		font-weight: var(--sy-font-weight-semibold);
	}

	.root {
		overflow: hidden;
		color: var(--sy-color-text-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.space {
		margin: 0;
		color: var(--sy-color-text-secondary);
	}

	.warning {
		display: flex;
		align-items: center;
		gap: var(--sy-space-4);
		margin: 0;
		color: var(--sy-status-warning-fg);
	}

	.warning :global(svg) {
		width: var(--sy-icon-size-sm);
		height: var(--sy-icon-size-sm);
		flex: none;
	}

	ul {
		display: grid;
		grid-template-columns: var(--sy-icon-size-md) 1fr auto auto;
		column-gap: var(--sy-space-8);
		margin: 0;
		padding: 0;
		list-style: none;
	}

	/* Numbers line up across the groups. */
	li {
		display: grid;
		grid-column: 1 / -1;
		grid-template-columns: subgrid;
		align-items: center;
		padding: var(--sy-space-2) 0;
	}

	.box {
		display: grid;
	}

	input {
		width: var(--sy-icon-size-md);
		height: var(--sy-icon-size-md);
		margin: 0;
		accent-color: var(--sy-color-accent-default);
	}

	.name,
	.look {
		justify-self: start;
		padding: 0;
		border: 0;
		background: none;
		color: var(--sy-color-text-primary);
		font: inherit;
		text-align: start;
		cursor: pointer;
	}

	.name::before {
		display: inline-block;
		width: var(--sy-space-8);
		height: var(--sy-space-8);
		margin-right: var(--sy-space-8);
		border-radius: var(--sy-radius-full);
		background: var(--kind);
		content: '';
	}

	.name:hover,
	.look:hover {
		text-decoration: underline;
	}

	.number {
		padding-left: var(--sy-space-8);
		text-align: end;
	}

	.more {
		grid-column: 2 / -1;
		font-size: var(--sy-font-size-small);
	}

	.look {
		color: var(--sy-status-warning-fg);
	}

	.hint {
		color: var(--sy-color-text-muted);
	}
</style>
