<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import {
		backend,
		createChangeHub,
		toApiError,
		type ActionFilter,
		type ActionView,
		type BackupView,
		type ChangeKind,
		type PlanView,
		type RunMode,
		type TickRequest
	} from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Badge from '../components/Badge/Badge.svelte';
	import Breadcrumb from '../components/Breadcrumb/Breadcrumb.svelte';
	import Button from '../components/Button/Button.svelte';
	import Checkbox from '../components/Checkbox/Checkbox.svelte';
	import EmptyState from '../components/EmptyState/EmptyState.svelte';
	import Input from '../components/Input/Input.svelte';
	import Select from '../components/Select/Select.svelte';
	import Spinner from '../components/Spinner/Spinner.svelte';
	import { toasts } from '../feedback/toasts.svelte';
	import { formatAgo } from '../format';
	import { explain } from '../locations/status';
	import ActionTable from './ActionTable.svelte';
	import BackupCard from './BackupCard.svelte';
	import DiscardDialog from './DiscardDialog.svelte';
	import { cleanFolder, KINDS, planStatus, planTitle } from './kinds';
	import RunDialog from './RunDialog.svelte';
	import RunPanel from './RunPanel.svelte';
	import RunResult from './RunResult.svelte';
	import { planRuns, runVerb } from './runs.svelte';

	interface Props {
		planId: number;
		/** Opens a route: the list, after discarding. */
		navigate: (href: string) => void;
	}

	let { planId, navigate }: Props = $props();
	const api = backend();
	const runs = planRuns();
	const count = new Intl.NumberFormat('en-US');
	const changes = createChangeHub();
	/** How often a running plan is read again. */
	const REFRESH_MS = 1000;

	// null: there is no such plan.
	let plan = $state.raw<PlanView | null | undefined>(undefined);
	let places = $state.raw<readonly BackupView[]>([]);
	let discarding = $state(false);
	let runOpen = $state(false);
	let runMode = $state<RunMode>('Apply');
	let loadError = $state<string | undefined>(undefined);
	let shown = $state<number | undefined>(undefined);
	let kind = $state<ChangeKind | 'all'>('all');
	/** Index of the backup, as text for the select. */
	let backup = $state('all');
	let noted = $state(false);
	let leftAlone = $state(false);
	let folder = $state<string | null>(null);
	let typedFolder = $state('');

	const filter = $derived<ActionFilter>({
		...(kind === 'all' ? {} : { kind }),
		...(backup === 'all' ? {} : { side: Number(backup) }),
		...(noted ? { noted } : {}),
		...(leftAlone ? { leftAlone } : {}),
		...(folder === null ? {} : { under: folder })
	});
	const last = $derived(runs.last(planId));
	const running = $derived(runs.isRunning(planId));
	const status = $derived(plan?.header.status);
	const readonly = $derived(running || status !== 'Draft');
	const backups = $derived(
		(plan?.header.sides ?? []).flatMap((side, index) =>
			side.role === 'Backup' ? [{ side, index }] : []
		)
	);
	const removed = $derived(
		(plan?.header.sides ?? []).filter((s) => s.removed && s.role !== 'CompareOnly')
	);

	// Answers can overtake each other; only the latest question counts.
	let asked = 0;
	async function load() {
		const mine = ++asked;
		try {
			const view = await api.plans.get(planId);
			if (mine === asked) plan = view;
		} catch (e) {
			if (mine !== asked) return;
			const error = toApiError(e);
			if (error.kind === 'NotFound') plan = null;
			else loadError = explain(error);
		}
	}

	// Apart from the plan, which does not wait for a sleeping drive. Without an answer the
	// cards say nothing about it.
	function lookForBackups() {
		api.plans.backups(planId).then(
			(answer) => (places = answer),
			() => undefined
		);
	}

	$effect(() => {
		if (!Number.isSafeInteger(planId)) {
			plan = null;
			return;
		}
		void load();
		lookForBackups();
	});

	function reload() {
		changes.notify();
		void load();
	}

	// Totals of a large plan take a moment to count, and updates come up to ten times a second.
	$effect(() => {
		if (!running) return;
		const timer = setInterval(reload, REFRESH_MS);
		return () => {
			clearInterval(timer);
		};
	});

	$effect(() =>
		runs.onFinished((update) => {
			if (update.plan !== planId) return;
			reload();
			lookForBackups();
		})
	);

	$effect(() => {
		if (!plan) return;
		let current = true;
		api.plans.actionCount(planId, filter).then(
			(n) => {
				if (current) shown = n;
			},
			() => {
				if (current) shown = undefined;
			}
		);
		return () => {
			current = false;
		};
	});

	async function tick(request: TickRequest, ticked: boolean) {
		try {
			await api.plans.tick(planId, request, ticked);
		} catch (e) {
			toasts.show(explain(toApiError(e)), 'error');
		}
		changes.notify();
		await load();
	}

	function show(next: Pick<ActionFilter, 'kind' | 'noted'>, side: number) {
		kind = next.kind ?? 'all';
		noted = next.noted ?? false;
		leftAlone = false;
		backup = String(side);
	}

	function showLeftAlone() {
		kind = 'all';
		backup = 'all';
		noted = false;
		folder = null;
		typedFolder = '';
		leftAlone = true;
	}

	function ask(mode: RunMode) {
		runMode = mode;
		runOpen = true;
	}

	const nothingTicked = $derived(!plan?.groups.some((g) => g.ticked > 0));
</script>

{#if loadError}
	<Alert tone="error" title="Could not read the plan">{loadError}</Alert>
{:else if plan === undefined}
	<Spinner label="Loading the plan" />
{:else if plan === null}
	<EmptyState title="This plan no longer exists.">
		{#snippet actions()}<a href="/plans">Back to Plans</a>{/snippet}
	</EmptyState>
{:else}
	{const badge = $derived(
		running && last
			? { label: runVerb(last.mode), tone: 'accent' as const }
			: planStatus(plan.header.status)
	)}
	<div class="sy-plan">
		<Breadcrumb trail={[{ label: 'Plans', href: '/plans' }]} current="Plan {planId}" />
		<header class="head">
			<div class="name">
				<h2>{planTitle(plan.header)}</h2>
				<Badge tone={badge.tone}>{badge.label}</Badge>
			</div>
			<p class="meta">
				Made {formatAgo(plan.header.createdMs)}.{readonly
					? ''
					: ' Nothing is written until you apply it.'}
			</p>
			{#if !running}
				<div class="actions">
					{#if status === 'Draft'}
						<Button
							onclick={() => {
								discarding = true;
							}}
						>
							Discard…
						</Button>
						<Button
							variant="primary"
							disabled={nothingTicked || removed.some((s) => s.role === 'Source')}
							onclick={() => {
								ask('Apply');
							}}
						>
							Apply…
						</Button>
					{:else if status === 'Applying' || status === 'Applied'}
						<Button
							onclick={() => {
								ask('Undo');
							}}
						>
							Undo…
						</Button>
						{#if status === 'Applying'}
							<Button
								variant="primary"
								onclick={() => {
									ask('Apply');
								}}
							>
								Continue…
							</Button>
						{/if}
					{:else if status === 'Undoing'}
						<Button
							variant="primary"
							onclick={() => {
								ask('Undo');
							}}
						>
							Continue undoing…
						</Button>
					{/if}
				</div>
			{/if}
		</header>
		{#if !readonly}
			{#each removed as side (side.label)}
				<Alert tone="warning" title="{side.label} was removed from Symbolon. Make a new plan." />
			{/each}
			<DiscardDialog
				bind:open={discarding}
				{planId}
				ondiscarded={() => {
					navigate('/plans');
				}}
			/>
		{/if}
		<RunDialog bind:open={runOpen} plan={plan.header} mode={runMode} />
		{#if running && last}
			<RunPanel update={last} />
		{:else}
			{#if readonly && status !== 'Discarded'}
				<RunResult {plan} {last} onshowleft={showLeftAlone} />
			{/if}
			<div class="cards">
				{#each backups as { side, index } (index)}
					<BackupCard
						{side}
						groups={plan.groups.filter((g) => g.side === index)}
						now={places.find((p) => p.side === index)}
						{readonly}
						ontick={(group: ChangeKind, ticked: boolean) =>
							void tick(
								{ type: 'Matching', filter: { kind: group, side: index, noted: false } },
								ticked
							)}
						onshow={(next: Pick<ActionFilter, 'kind' | 'noted'>) => {
							show(next, index);
						}}
					/>
				{/each}
			</div>
		{/if}
		<section class="changes" aria-label="Changes of this plan">
			<div class="filters" role="group" aria-label="Filters">
				<Select
					label="Show"
					bind:value={kind}
					options={[
						{ value: 'all', label: 'All changes' },
						...KINDS.map((k) => ({ value: k.name, label: k.label }))
					]}
				/>
				{#if backups.length > 1}
					<Select
						label="On"
						bind:value={backup}
						options={[
							{ value: 'all', label: 'All backups' },
							...backups.map((b) => ({ value: String(b.index), label: b.side.label }))
						]}
					/>
				{/if}
				<form
					class="folder"
					onsubmit={(event) => {
						event.preventDefault();
						folder = cleanFolder(typedFolder);
					}}
				>
					<Input label="In folder" placeholder="Photos/2024" bind:value={typedFolder} />
					<Button variant="secondary" type="submit">Apply filter</Button>
				</form>
				<Checkbox label="Only what needs a look" bind:checked={noted} />
				{#if readonly}
					<Checkbox label="Only what was left alone" bind:checked={leftAlone} />
				{/if}
			</div>
			<div class="bulk">
				{#if !readonly}
					<Button
						size="sm"
						onclick={() =>
							void tick({ type: 'Matching', filter: noted ? filter : { ...filter, noted } }, true)}
					>
						Tick all shown
					</Button>
					<Button size="sm" onclick={() => void tick({ type: 'Matching', filter }, false)}>
						Untick all shown
					</Button>
				{/if}
				<span class="meta" role="status">
					{shown === undefined ? '' : `${count.format(shown)} shown`}
				</span>
			</div>
			<div class="pane">
				{#key `${JSON.stringify(filter)}:${String(readonly)}`}
					<ActionTable
						plan={plan.header}
						{filter}
						{changes}
						{readonly}
						ontick={(action: ActionView, ticked: boolean) =>
							void tick({ type: 'Actions', ids: [action.id] }, ticked)}
					/>
				{/key}
			</div>
		</section>
	</div>
{/if}

<style>
	.sy-plan {
		display: flex;
		flex-direction: column;
		gap: var(--sy-space-16);
	}

	.head {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: var(--sy-space-8);
	}

	/* Without buttons they would fill both columns. */
	.name,
	.meta {
		grid-column: 1;
	}

	.actions {
		display: flex;
		grid-area: 1 / 2 / span 2;
		align-items: start;
		gap: var(--sy-space-8);
	}

	.name {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sy-space-8);
	}

	h2 {
		margin: 0;
		font-size: var(--sy-font-size-heading);
	}

	.meta {
		margin: 0;
		color: var(--sy-color-text-secondary);
		font-size: var(--sy-font-size-small);
	}

	.cards {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(min(100%, var(--sy-plan-card-min-width)), 1fr));
		gap: var(--sy-space-12);
	}

	/* A wide table scrolls inside its frame instead of widening the page. */
	.changes {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: var(--sy-space-12);
	}

	.filters {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: var(--sy-space-12);
	}

	.folder {
		display: flex;
		align-items: flex-end;
		gap: var(--sy-space-4);
	}

	.bulk {
		display: flex;
		align-items: center;
		gap: var(--sy-space-8);
	}

	.pane {
		height: var(--sy-pane-height);
	}
</style>
