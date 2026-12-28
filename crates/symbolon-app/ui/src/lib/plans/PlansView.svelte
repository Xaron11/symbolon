<!-- Spec: docs/design/screens/plans.md -->
<script lang="ts">
	import { ListChecks } from '@lucide/svelte';
	import {
		backend,
		createChangeHub,
		planHeaders,
		toApiError,
		type PlanHeaderView
	} from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import DataTable, { type Column } from '../components/DataTable/DataTable.svelte';
	import EmptyState from '../components/EmptyState/EmptyState.svelte';
	import Spinner from '../components/Spinner/Spinner.svelte';
	import { formatAgo } from '../format';
	import { explain } from '../locations/status';
	import { planStatus, planTitle } from './kinds';
	import { planRuns } from './runs.svelte';

	interface Props {
		/** Opens a route. */
		navigate: (href: string) => void;
	}

	let { navigate }: Props = $props();
	const api = backend();
	const runs = planRuns();
	const changes = createChangeHub();
	let unfinished = $state.raw<readonly number[]>([]);
	const stopped = $derived(unfinished.filter((id) => !runs.isRunning(id)));
	let total = $state<number | undefined>(undefined);
	let loadError = $state<string | undefined>(undefined);
	api.plans.count().then(
		(n) => (total = n),
		(e: unknown) => (loadError = explain(toApiError(e)))
	);

	// The list says which plans are not finished too, so a failure here is not worth an alert.
	function lookForUnfinished() {
		api.plans.unfinished().then(
			(ids) => (unfinished = ids),
			() => undefined
		);
	}
	lookForUnfinished();
	$effect(() =>
		runs.onFinished(() => {
			lookForUnfinished();
			changes.notify();
		})
	);

	const columns: Column<PlanHeaderView>[] = [
		{ id: 'plan', header: 'Plan', cell: planTitle },
		{
			id: 'status',
			header: 'Status',
			cell: (p: PlanHeaderView) => planStatus(p.status).label,
			width: 160
		},
		{
			id: 'made',
			header: 'Made',
			cell: (p: PlanHeaderView) => formatAgo(p.createdMs),
			width: 140
		},
		{
			id: 'finished',
			header: 'Applied or undone',
			cell: (p: PlanHeaderView) => (p.finishedMs === null ? '—' : formatAgo(p.finishedMs)),
			width: 160
		}
	];
</script>

{#if loadError}
	<Alert tone="error" title="Could not read the plans">{loadError}</Alert>
{:else if total === undefined}
	<Spinner label="Loading plans" />
{:else if total === 0}
	<EmptyState
		title="No plans yet"
		description="Compare two locations, then choose Make a plan."
		icon={ListChecks}
	>
		{#snippet actions()}<a href="/compare">Go to Compare</a>{/snippet}
	</EmptyState>
{:else}
	{#each stopped as id (id)}
		<Alert tone="warning" title="Plan {id} is not finished.">
			<a href="/plans/{id}">Continue or undo it</a>
		</Alert>
	{/each}
	<DataTable
		source={planHeaders(api, changes)}
		{columns}
		label="Plans"
		fit
		openOnClick
		onopen={(plan: PlanHeaderView) => {
			navigate(`/plans/${String(plan.id)}`);
		}}
	/>
{/if}
