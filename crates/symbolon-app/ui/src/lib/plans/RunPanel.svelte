<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import { toApiError, type PlanUpdate } from '../api/index.ts';
	import Button from '../components/Button/Button.svelte';
	import ProgressBar from '../components/ProgressBar/ProgressBar.svelte';
	import { toasts } from '../feedback/toasts.svelte';
	import { formatBytes } from '../format';
	import { explain } from '../locations/status';
	import { planRuns, runFraction, runVerb } from './runs.svelte';

	/** The latest update of a running plan. */
	let { update }: { update: PlanUpdate } = $props();
	const runs = planRuns();
	const count = new Intl.NumberFormat('en-US');
	const fraction = $derived(runFraction(update));
	const text = $derived.by(() => {
		const verb = runVerb(update.mode);
		if (update.type !== 'Progress') return `${verb}…`;
		const changes = `${verb}: ${count.format(update.actions)} of ${count.format(update.totalActions)} changes`;
		return update.totalBytes > 0
			? `${changes}, ${formatBytes(update.bytes)} of ${formatBytes(update.totalBytes)}`
			: changes;
	});
	/** The plan that was asked to stop; the change it is at is still finished or taken back. */
	let stopping = $state(false);

	async function cancel() {
		stopping = true;
		try {
			await runs.cancel(update.plan);
		} catch (e) {
			stopping = false;
			const error = toApiError(e);
			// It ended before it heard the question.
			if (error.kind !== 'NotFound') toasts.show(explain(error), 'error');
		}
	}
</script>

<section class="sy-run-panel" aria-label="Progress">
	<p>{text}</p>
	<ProgressBar
		label="{runVerb(update.mode)} plan {update.plan}"
		{...fraction === undefined ? {} : { value: fraction }}
	/>
	<div>
		<Button size="sm" variant="secondary" loading={stopping} onclick={() => void cancel()}>
			Cancel
		</Button>
	</div>
</section>

<style>
	.sy-run-panel {
		display: grid;
		gap: var(--sy-space-12);
		padding: var(--sy-space-16);
		border: var(--sy-border-width-default) solid var(--sy-color-border-default);
		border-radius: var(--sy-panel-radius);
		background: var(--sy-color-surface-raised);
	}

	p {
		margin: 0;
	}
</style>
