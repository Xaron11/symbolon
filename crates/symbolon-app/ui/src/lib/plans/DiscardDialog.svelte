<!-- Spec: docs/design/screens/plan-review.md -->
<script lang="ts">
	import { backend, toApiError } from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Button from '../components/Button/Button.svelte';
	import Dialog from '../components/Dialog/Dialog.svelte';
	import { explain } from '../locations/status';

	interface Props {
		open?: boolean;
		planId: number;
		ondiscarded: () => void;
	}

	let { open = $bindable(false), planId, ondiscarded }: Props = $props();
	const api = backend();
	let error = $state<string | undefined>(undefined);
	let busy = $state(false);

	$effect(() => {
		if (open) error = undefined;
	});

	async function discard() {
		busy = true;
		try {
			await api.plans.discard(planId);
			open = false;
			ondiscarded();
		} catch (e) {
			error = explain(toApiError(e));
		} finally {
			busy = false;
		}
	}
</script>

<Dialog bind:open title="Discard this plan?">
	<p>Its list of changes is deleted, with the ticks you set. No files are touched.</p>
	{#if error}<Alert tone="error" title="Could not discard it">{error}</Alert>{/if}
	{#snippet footer()}
		<Button
			variant="ghost"
			onclick={() => {
				open = false;
			}}
		>
			Keep plan
		</Button>
		<Button variant="danger" loading={busy} onclick={() => void discard()}>Discard plan</Button>
	{/snippet}
</Dialog>

<style>
	p {
		margin: 0;
	}
</style>
