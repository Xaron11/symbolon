<!-- Spec: docs/design/components/app-shell.md -->
<script lang="ts">
	import type { PlanUpdate, ScanUpdate } from '../api/index.ts';
	import { runAnnouncement, runStatusText } from '../plans/runs.svelte';
	import { announcement, statusText } from './scans.svelte';

	interface Props {
		running: readonly ScanUpdate[];
		plans?: readonly PlanUpdate[];
	}

	let { running, plans = [] }: Props = $props();
	const planHref = $derived(
		plans.length === 1 && plans[0] ? `/plans/${String(plans[0].plan)}` : '/plans'
	);
	const showScans = $derived(running.length > 0 || plans.length === 0);
	const heard = $derived(
		[runAnnouncement(plans), showScans ? announcement(running) : ''].filter(Boolean).join('. ')
	);
</script>

{#if plans.length > 0}<a class="sy-scan-status" href={planHref}>{runStatusText(plans)}</a>{/if}
{#if showScans}<a class="sy-scan-status" href="/scans">{statusText(running)}</a>{/if}
<span class="sy-visually-hidden" role="status">{heard}</span>

<style>
	.sy-scan-status {
		color: inherit;
		text-decoration: none;
	}

	.sy-scan-status:hover {
		text-decoration: underline;
	}

	.sy-scan-status + .sy-scan-status {
		margin-left: var(--sy-space-16);
	}
</style>
