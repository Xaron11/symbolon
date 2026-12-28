<!-- Spec: docs/design/screens/compare-screen.md -->
<script lang="ts">
	import { untrack } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import {
		backend,
		toApiError,
		type LocationView,
		type PlanRowsRequest,
		type Role
	} from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Button from '../components/Button/Button.svelte';
	import Checkbox from '../components/Checkbox/Checkbox.svelte';
	import Dialog from '../components/Dialog/Dialog.svelte';
	import Select from '../components/Select/Select.svelte';
	import { explain } from '../locations/status';
	import type { CompareSession } from './session.svelte';

	interface Props {
		open?: boolean;
		session: CompareSession;
		/** Called with the id of the new plan. */
		oncreated: (plan: number) => void;
	}

	let { open = $bindable(false), session, oncreated }: Props = $props();
	const api = backend();
	const formId = $props.id();
	const count = new Intl.NumberFormat('en-US');

	let kinds = $state.raw<ReadonlyMap<string, LocationView['kind']>>(new Map());
	/** Index of the side to copy from, as text for the select; empty when no side can be. */
	let source = $state('');
	const backups = new SvelteSet<number>();
	let rows = $state<PlanRowsRequest['type']>('All');
	let permissions = $state(false);
	let making = $state(false);
	let error = $state<string | undefined>(undefined);

	const sides = $derived(
		session.sides.map((side, index) => ({
			index,
			name: side.subpath ? `${side.label}:${side.subpath}` : side.label,
			folder: kinds.get(side.label) === 'Folder'
		}))
	);
	const sources = $derived(
		sides.filter((s) => s.folder).map((s) => ({ value: String(s.index), label: s.name }))
	);
	const others = $derived(sides.filter((s) => String(s.index) !== source));
	const filtered = $derived(
		Object.values(session.filter).some((v) => v != null && !(Array.isArray(v) && v.length === 0))
	);
	const picked = $derived(session.picked.size);
	const choices = $derived<{ value: PlanRowsRequest['type']; label: string }[]>([
		{ value: 'All', label: 'All differences' },
		...(filtered ? [{ value: 'Matching' as const, label: 'Only what the filters show' }] : []),
		...(picked > 0
			? [
					{
						value: 'Keys' as const,
						label: picked === 1 ? 'The picked row' : `The ${count.format(picked)} picked rows`
					}
				]
			: [])
	]);
	const unverified = $derived(
		session.verify.state === 'done'
			? 0
			: (session.summary?.categories.find((t) => t.category === 'unverified')?.rows ?? 0)
	);

	function copyFrom(side: string) {
		source = side;
		backups.clear();
		const [other, ...more] = others;
		if (other?.folder && more.length === 0) backups.add(other.index);
	}

	async function prepare() {
		kinds = new Map();
		source = '';
		backups.clear();
		rows = picked > 0 ? 'Keys' : 'All';
		permissions = false;
		error = undefined;
		try {
			kinds = new Map((await api.locations.list()).map((l) => [l.label, l.kind]));
			const [first] = sources;
			if (first) copyFrom(first.value);
			else error = 'Plans can only copy from folders on this computer for now.';
		} catch (e) {
			error = explain(toApiError(e));
		}
	}

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		if (session.id === undefined || backups.size === 0 || making) return;
		const role = (index: number): Role =>
			String(index) === source ? 'Source' : backups.has(index) ? 'Backup' : 'CompareOnly';
		const chosen: PlanRowsRequest =
			rows === 'Matching'
				? { type: rows, filter: session.filter }
				: rows === 'Keys'
					? { type: rows, keys: [...session.picked] }
					: { type: 'All' };
		making = true;
		error = undefined;
		try {
			const plan = await api.plans.create({
				comparison: session.id,
				roles: sides.map((s) => role(s.index)),
				rows: chosen,
				permissions
			});
			open = false;
			oncreated(plan);
		} catch (e) {
			const failure = toApiError(e);
			error =
				failure.kind === 'NothingToDo'
					? 'These rows already match; there is nothing to do.'
					: explain(failure);
		} finally {
			making = false;
		}
	}

	$effect(() => {
		if (open) untrack(() => void prepare());
	});
</script>

<Dialog
	bind:open
	title="Make a plan"
	description="A plan lists what would change on the backups. Nothing is written until you review and apply it."
>
	<form id={formId} onsubmit={(event) => void submit(event)} novalidate>
		{#if sources.length > 0}
			<Select label="Copy from" bind:value={() => source, copyFrom} options={sources} />
			<fieldset>
				<legend>Back up to</legend>
				{#each others as side (side.index)}
					<Checkbox
						label={side.name}
						disabled={!side.folder}
						{...side.folder
							? {}
							: { description: 'Only folders on this computer can be backups for now.' }}
						bind:checked={
							() => backups.has(side.index),
							(on) => {
								if (on) backups.add(side.index);
								else backups.delete(side.index);
							}
						}
					/>
				{/each}
			</fieldset>
		{/if}
		<fieldset>
			<legend>Which rows</legend>
			{#each choices as choice (choice.value)}
				<label class="radio">
					<input type="radio" name="{formId}-rows" value={choice.value} bind:group={rows} />
					<span>{choice.label}</span>
				</label>
			{/each}
		</fieldset>
		<Checkbox label="Copy permissions too" bind:checked={permissions} />
		{#if unverified > 0}
			<Alert
				tone="warning"
				title={unverified === 1
					? '1 file was not verified. It will be listed as a problem.'
					: `${count.format(unverified)} files were not verified. They will be listed as problems.`}
			/>
		{/if}
		{#if error}<p class="error" role="alert">{error}</p>{/if}
	</form>
	{#snippet footer()}
		<Button
			variant="ghost"
			onclick={() => {
				open = false;
			}}
		>
			Cancel
		</Button>
		<Button
			variant="primary"
			type="submit"
			form={formId}
			disabled={backups.size === 0}
			loading={making}
		>
			Make plan
		</Button>
	{/snippet}
</Dialog>

<style>
	form {
		display: grid;
		gap: var(--sy-space-16);
	}

	fieldset {
		display: grid;
		margin: 0;
		padding: 0;
		border: 0;
	}

	legend {
		padding: 0;
		color: var(--sy-color-text-secondary);
		font-size: var(--sy-font-size-small);
		line-height: var(--sy-font-line-small);
	}

	.radio {
		display: inline-flex;
		align-items: center;
		gap: var(--sy-space-8);
		min-height: var(--sy-control-height-sm);
		cursor: pointer;
	}

	.radio input {
		width: var(--sy-icon-size-md);
		height: var(--sy-icon-size-md);
		margin: 0;
		accent-color: var(--sy-color-accent-default);
		cursor: inherit;
	}

	.error {
		margin: 0;
		color: var(--sy-status-error-fg);
	}
</style>
