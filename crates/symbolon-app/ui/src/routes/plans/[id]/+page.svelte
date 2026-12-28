<script lang="ts">
	import { goto } from '$app/navigation';
	import PlanDetail from '#lib/plans/PlanDetail.svelte';
	import type { PageProps } from './$types';

	let { params }: PageProps = $props();
	const planId = $derived(Number(params.id));
</script>

<svelte:head><title>Plan · Symbolon</title></svelte:head>

{#key planId}
	<PlanDetail {planId} navigate={(href: string) => void goto(href)} />
{/key}
