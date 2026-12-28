<script lang="ts">
	import { goto } from '$app/navigation';
	import PlansView from '#lib/plans/PlansView.svelte';
</script>

<svelte:head><title>Plans · Symbolon</title></svelte:head>

<PlansView navigate={(href: string) => void goto(href)} />
