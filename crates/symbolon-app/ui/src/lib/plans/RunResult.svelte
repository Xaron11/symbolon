<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import type { PlanUpdate, PlanView } from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Button from '../components/Button/Button.svelte';

	interface Props {
		plan: PlanView;
		/** How its last run ended, if that was since the app opened. */
		last: PlanUpdate | undefined;
		/** Shows only the changes that were left alone or failed. */
		onshowleft: () => void;
	}

	let { plan, last, onshowleft }: Props = $props();
	const count = new Intl.NumberFormat('en-US');
	const ended = $derived(last?.type === 'Finished' ? last : undefined);
	const undone = $derived(plan.header.status === 'Undoing' || plan.header.status === 'Undone');
	/** The plan's totals cover every run of it; undoing keeps none, so its last run has to do. */
	const totals = $derived(
		undone
			? ended?.mode === 'Undo'
				? { done: ended.done, left: ended.skipped, failed: ended.failed }
				: undefined
			: { done: plan.done, left: plan.leftAlone, failed: plan.failed }
	);
	const unprotected = $derived(ended?.withoutPermissions ?? 0);
</script>

{#if plan.header.status === 'Applying' || plan.header.status === 'Undoing'}
	<Alert tone="warning" title="This plan is not finished.">
		{undone
			? 'Continue undoing it. It cannot be applied again.'
			: 'Continue it, or undo what was done.'}
	</Alert>
{/if}
{#if last?.type === 'Failed'}
	<Alert tone="error" title={last.mode === 'Apply' ? 'Could not apply it' : 'Could not undo it'}>
		{last.error.message}
	</Alert>
{/if}
{#if ended && ended.stopped.length > 0}
	<Alert tone="error" title="Stopped early">
		<ul>
			{#each ended.stopped as side (side.label)}<li>{side.label}: {side.reason}</li>{/each}
		</ul>
	</Alert>
{/if}
{#if ended && ended.leftFolders.length > 0}
	<Alert tone="warning" title="Some folders stayed">
		<ul>
			{#each ended.leftFolders as folder, index (index)}
				<li>{folder.path}: {folder.reason}</li>
			{/each}
		</ul>
	</Alert>
{/if}
{#if unprotected > 0}
	<Alert
		tone="info"
		title="{unprotected === 1
			? '1 file was'
			: `${count.format(unprotected)} files were`} copied without their permissions, which the backup cannot store."
	/>
{/if}
{#if totals}
	<div class="sy-run-result">
		<span>
			{count.format(totals.done)}
			{undone ? 'undone' : 'done'} · {count.format(totals.left)} left alone · {count.format(
				totals.failed
			)} failed
		</span>
		{#if totals.left + totals.failed > 0}
			<Button size="sm" onclick={onshowleft}>Show what was left alone</Button>
		{/if}
	</div>
{/if}

<style>
	.sy-run-result {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sy-space-8);
	}

	ul {
		max-height: var(--sy-pane-height);
		margin: 0;
		padding: 0;
		overflow: auto;
		list-style: none;
	}
</style>
