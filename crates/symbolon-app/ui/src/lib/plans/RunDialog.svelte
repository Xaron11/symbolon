<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import { TriangleAlert } from '@lucide/svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import {
		backend,
		toApiError,
		type BackupView,
		type PlanHeaderView,
		type PlanLeft,
		type RunMode
	} from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Button from '../components/Button/Button.svelte';
	import Dialog from '../components/Dialog/Dialog.svelte';
	import Spinner from '../components/Spinner/Spinner.svelte';
	import { formatBytes } from '../format';
	import { explain } from '../locations/status';
	import { copiedBytes, notHereText, runLine } from './kinds';
	import { planRuns } from './runs.svelte';

	interface Props {
		open?: boolean;
		plan: PlanHeaderView;
		mode: RunMode;
	}

	let { open = $bindable(false), plan, mode }: Props = $props();
	const api = backend();
	const runs = planRuns();
	const uid = $props.id();

	let left = $state.raw<PlanLeft | undefined>(undefined);
	let places = $state.raw<readonly BackupView[] | undefined>(undefined);
	/** Labels of new backups whose folder was said to be right. */
	const confirmed = new SvelteSet<string>();
	let changed = $state(false);
	let error = $state<string | undefined>(undefined);
	let busy = $state(false);

	const words = $derived.by(() => {
		const id = String(plan.id);
		if (mode === 'Undo') return { title: `Undo plan ${id}?`, action: 'Undo' };
		return plan.status === 'Applying'
			? { title: `Continue plan ${id}?`, action: 'Continue' }
			: { title: `Apply plan ${id}?`, action: 'Apply' };
	});
	/** The backups with something to do, as the backend would check them. */
	const backups = $derived(
		plan.sides.flatMap((side, index) => {
			const groups = left?.groups.filter((g) => g.side === index) ?? [];
			const place = places?.find((p) => p.side === index);
			if (groups.length === 0) return [];
			const room = place?.freeBytes ?? null;
			const copied = mode === 'Apply' ? copiedBytes(groups) : 0;
			return [
				{
					index,
					side,
					place,
					lines: groups.map((g) => runLine(g, mode)),
					tight: room !== null && room < copied ? { room, copied } : undefined
				}
			];
		})
	);
	const missingSources = $derived(
		mode === 'Apply' && copiedBytesNeeded()
			? plan.sides.flatMap((side, index) => {
					const place = places?.find((p) => p.side === index);
					return side.role === 'Source' && place?.state.type === 'NotHere'
						? [{ side, index, status: place.state.status }]
						: [];
				})
			: []
	);
	const sources = $derived(plan.sides.filter((side) => side.role === 'Source').length);
	const away = $derived(
		missingSources.length > 0 || backups.some((b) => b.place?.state.type === 'NotHere')
	);
	const ready = $derived(
		left !== undefined &&
			places !== undefined &&
			backups.length > 0 &&
			// With several sources, the one that is away may not be needed; the backend knows.
			!(sources > 0 && missingSources.length === sources) &&
			backups.every(
				(b) =>
					b.place?.state.type === 'Ready' ||
					(b.place?.state.type === 'FirstTime' && confirmed.has(b.side.label))
			)
	);

	/** Whether files are read from a source at all; moves happen within the backup. */
	function copiedBytesNeeded(): boolean {
		return left?.groups.some((g) => g.kind === 'New' || g.kind === 'Changed') ?? false;
	}

	// Answers can overtake each other; only the latest question counts.
	let asked = 0;
	async function look() {
		const mine = ++asked;
		error = undefined;
		left = undefined;
		places = undefined;
		try {
			// Reaching a sleeping drive can take seconds, so the numbers do not wait for it.
			const answer = api.plans.backups(plan.id);
			const numbers = await api.plans.left(plan.id, mode);
			if (mine === asked) left = numbers;
			const found = await answer;
			if (mine === asked) places = found;
		} catch (e) {
			if (mine === asked) error = explain(toApiError(e));
		}
	}

	$effect(() => {
		if (!open) return;
		changed = false;
		confirmed.clear();
		void look();
	});

	async function run() {
		if (!left) return;
		busy = true;
		error = undefined;
		changed = false;
		try {
			const labels = [...confirmed];
			if (mode === 'Undo') await runs.undo(plan.id, labels);
			else await runs.start(plan.id, left.token, labels);
			open = false;
		} catch (e) {
			const failure = toApiError(e);
			await look();
			if (failure.kind === 'PlanChanged') changed = true;
			else error = explain(failure);
		} finally {
			busy = false;
		}
	}
</script>

<Dialog bind:open title={words.title}>
	{#if mode === 'Undo'}
		<p>
			Old versions, moved and removed files return to their places. Copied files go to quarantine.
			Files changed since then are left alone.
		</p>
	{/if}
	{#if changed}
		<Alert tone="warning" title="The plan changed meanwhile. Check the numbers again." />
	{/if}
	{#if error}<Alert tone="error" title="This did not work">{error}</Alert>{/if}
	{#each missingSources as { side, index, status } (index)}
		<section class="sy-run-side" aria-labelledby="{uid}-{index}">
			<h3 id="{uid}-{index}">{side.label}</h3>
			<p class="warning">
				<TriangleAlert aria-hidden="true" />
				<span>{notHereText(status)}. Connect its drive or share, then try again.</span>
			</p>
		</section>
	{/each}
	{#each backups as { index, side, place, lines, tight } (index)}
		<section class="sy-run-side" aria-labelledby="{uid}-{index}">
			<h3 id="{uid}-{index}">{side.label}</h3>
			<span class="root sy-mono">{place?.root ?? side.root}</span>
			<ul>
				{#each lines as line (line)}<li>{line}</li>{/each}
			</ul>
			{#if tight}
				<p class="warning">
					<TriangleAlert aria-hidden="true" />
					<span>
						Not enough space: {formatBytes(tight.copied)} to copy, {formatBytes(tight.room)} free. It
						stops when the backup is full, and you can continue later.
					</span>
				</p>
			{/if}
			{#if place?.state.type === 'NotHere'}
				<p class="warning">
					<TriangleAlert aria-hidden="true" />
					<span>
						{notHereText(place.state.status)}. Connect its drive or share, then try again.
					</span>
				</p>
			{:else if place?.state.type === 'FirstTime'}
				<label>
					<input
						type="checkbox"
						checked={confirmed.has(side.label)}
						onchange={(event) => {
							if (event.currentTarget.checked) confirmed.add(side.label);
							else confirmed.delete(side.label);
						}}
					/>
					<span>{place.root ?? side.root} is the right folder for {side.label}</span>
				</label>
			{/if}
		</section>
	{:else}
		{#if left}<p>There is nothing left to do.</p>{/if}
	{/each}
	{#if !error && (left === undefined || places === undefined)}
		<Spinner label="Looking for the backups" />
	{/if}
	{#snippet footer()}
		<Button
			variant="ghost"
			onclick={() => {
				open = false;
			}}
		>
			Cancel
		</Button>
		{#if away || error}
			<Button variant="secondary" onclick={() => void look()}>Try again</Button>
		{/if}
		<Button variant="primary" loading={busy} disabled={!ready} onclick={() => void run()}>
			{words.action}
		</Button>
	{/snippet}
</Dialog>

<style>
	p {
		margin: 0;
	}

	.sy-run-side {
		display: grid;
		gap: var(--sy-space-4);
	}

	.sy-run-side + .sy-run-side {
		margin-top: var(--sy-space-8);
	}

	h3 {
		margin: 0;
		font-size: var(--sy-font-size-body);
		font-weight: var(--sy-font-weight-semibold);
	}

	.root {
		color: var(--sy-color-text-muted);
		overflow-wrap: anywhere;
	}

	ul {
		margin: 0;
		padding-left: var(--sy-space-20);
	}

	.warning {
		display: flex;
		gap: var(--sy-space-4);
		color: var(--sy-status-warning-fg);
	}

	.warning :global(svg) {
		width: var(--sy-icon-size-sm);
		height: var(--sy-icon-size-sm);
		flex: none;
		margin-top: var(--sy-space-2);
	}

	label {
		display: flex;
		align-items: start;
		gap: var(--sy-space-8);
		overflow-wrap: anywhere;
	}

	input {
		flex: none;
		width: var(--sy-icon-size-md);
		height: var(--sy-icon-size-md);
		margin: 0;
		accent-color: var(--sy-color-accent-default);
	}
</style>
