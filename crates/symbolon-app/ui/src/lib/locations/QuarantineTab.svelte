<!-- Spec: docs/design/screens/location-detail.md -->
<script lang="ts">
	import {
		backend,
		quarantinedFiles,
		toApiError,
		type ApiError,
		type QuarantinedFileView,
		type QuarantineResult,
		type QuarantineRunView
	} from '../api/index.ts';
	import Alert from '../components/Alert/Alert.svelte';
	import Button from '../components/Button/Button.svelte';
	import DataTable, { type Column } from '../components/DataTable/DataTable.svelte';
	import Dialog from '../components/Dialog/Dialog.svelte';
	import Spinner from '../components/Spinner/Spinner.svelte';
	import { formatBytes } from '../format';
	import { planRuns } from '../plans/runs.svelte';
	import { runDate } from './quarantine';
	import { explain } from './status';

	let { label }: { label: string } = $props();
	const api = backend();
	const plans = planRuns();
	const count = new Intl.NumberFormat('en-US');
	const files = (n: number) => `${count.format(n)} ${n === 1 ? 'file' : 'files'}`;

	let runs = $state.raw<readonly QuarantineRunView[] | undefined>(undefined);
	let failure = $state.raw<ApiError | undefined>(undefined);
	/** What the last restoring or deleting did. */
	let result = $state.raw<{ verb: string; result: QuarantineResult } | undefined>(undefined);
	let actionError = $state<string | undefined>(undefined);
	let busy = $state(false);
	let chosen = $state<string | undefined>(undefined);
	/** Bumped when files were restored or deleted, so the table is read again. */
	let generation = $state(0);
	/** The runs to delete, while the dialog asks. */
	let deleting = $state.raw<readonly QuarantineRunView[]>([]);
	let asking = $state(false);
	let wholeQuarantine = $state(false);

	const total = (of: readonly QuarantineRunView[]) => ({
		files: of.reduce((sum, run) => sum + run.files, 0),
		bytes: of.reduce((sum, run) => sum + run.bytes, 0)
	});
	const all = $derived(total(runs ?? []));
	const deletable = $derived((runs ?? []).filter((run) => run.unfinishedPlan === null));
	const asked = $derived(total(deleting));

	// Answers can overtake each other; only the latest question counts.
	let question = 0;
	async function load() {
		const mine = ++question;
		try {
			const answer = await api.quarantine.runs(label);
			if (mine !== question) return;
			runs = answer;
			failure = undefined;
			generation++;
			if (!answer.some((run) => run.runId === chosen)) chosen = undefined;
		} catch (e) {
			if (mine !== question) return;
			runs = undefined;
			failure = toApiError(e);
		}
	}
	void load();
	$effect(() => plans.onFinished(() => void load()));

	async function act(verb: string, work: () => Promise<QuarantineResult>) {
		busy = true;
		result = undefined;
		actionError = undefined;
		try {
			result = { verb, result: await work() };
		} catch (e) {
			actionError = explain(toApiError(e));
		} finally {
			asking = false;
			busy = false;
		}
		await load();
	}

	function ask(which: readonly QuarantineRunView[], whole: boolean) {
		deleting = which;
		wholeQuarantine = whole;
		asking = true;
	}

	const columns: Column<QuarantinedFileView>[] = [
		{ id: 'path', header: 'Path', cell: (f: QuarantinedFileView) => f.path, mono: true },
		{
			id: 'size',
			header: 'Size',
			cell: (f: QuarantinedFileView) =>
				f.size === null ? 'Restored or deleted' : formatBytes(f.size),
			align: 'end',
			width: 160
		}
	];
</script>

<div class="sy-quarantine">
	{#if actionError}<Alert tone="error" title="This did not work">{actionError}</Alert>{/if}
	{#if result}
		{const left = $derived(result.result.left)}
		<Alert
			tone={left.length > 0 ? 'warning' : 'success'}
			title="{files(result.result.files)} {result.verb}{left.length > 0
				? `, ${files(left.length)} stayed in quarantine`
				: ''}"
		>
			{#if left.length > 0}
				<ul class="left">
					{#each left as file, index (index)}<li>{file.path}: {file.reason}</li>{/each}
				</ul>
			{/if}
		</Alert>
	{/if}
	{#if failure}
		<Alert tone="warning" title="Could not read the quarantine">
			{failure.kind === 'Unavailable'
				? 'Connect its drive or share, then try again.'
				: explain(failure)}
		</Alert>
		<div><Button onclick={() => void load()}>Try again</Button></div>
	{:else if runs === undefined}
		<Spinner label="Reading the quarantine" />
	{:else if runs.length === 0}
		<p class="muted">The quarantine is empty.</p>
	{:else}
		<div class="head">
			<span>
				{files(all.files)} · {formatBytes(all.bytes)} in {runs.length === 1
					? '1 run'
					: `${count.format(runs.length)} runs`}
			</span>
			<Button
				size="sm"
				disabled={busy || deletable.length === 0}
				onclick={() => {
					ask(deletable, true);
				}}
			>
				Empty quarantine…
			</Button>
		</div>
		<ul class="runs">
			{#each runs as run (run.runId)}
				{const date = $derived(runDate(run.runId))}
				{const kept = $derived(run.unfinishedPlan !== null)}
				<li aria-label={date}>
					<button
						type="button"
						class="date"
						aria-expanded={chosen === run.runId}
						onclick={() => {
							chosen = chosen === run.runId ? undefined : run.runId;
						}}
					>
						{date}
					</button>
					<span class="muted">{files(run.files)} · {formatBytes(run.bytes)}</span>
					<span class="actions">
						<Button
							size="sm"
							disabled={busy || kept || run.files === 0}
							onclick={() => void act('restored', () => api.quarantine.restore(label, run.runId))}
						>
							Restore
						</Button>
						<Button
							size="sm"
							disabled={busy || kept}
							onclick={() => {
								ask([run], false);
							}}
						>
							Delete…
						</Button>
					</span>
					{#if kept}
						<span class="note">
							Plan {run.unfinishedPlan} is not finished; continue or undo it first.
						</span>
					{/if}
				</li>
			{/each}
		</ul>
		{#if chosen !== undefined}
			<div class="pane">
				{#key `${chosen}:${String(generation)}`}
					<DataTable
						source={quarantinedFiles(api, label, chosen)}
						{columns}
						label="Files of {runDate(chosen)}"
						fit
					/>
				{/key}
			</div>
		{/if}
	{/if}
</div>

<Dialog bind:open={asking} title={wholeQuarantine ? 'Empty the quarantine?' : 'Delete this run?'}>
	<p>
		Delete {files(asked.files)} ({formatBytes(asked.bytes)}) for good? This cannot be undone.
	</p>
	{#snippet footer()}
		<Button
			variant="ghost"
			onclick={() => {
				asking = false;
			}}
		>
			Cancel
		</Button>
		<Button
			variant="danger"
			loading={busy}
			onclick={() =>
				void act('deleted', () =>
					api.quarantine.empty(
						label,
						deleting.map((run) => run.runId)
					)
				)}
		>
			Delete for good
		</Button>
	{/snippet}
</Dialog>

<style>
	.sy-quarantine {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: var(--sy-space-12);
	}

	p {
		margin: 0;
	}

	.head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sy-space-12);
	}

	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.left {
		max-height: var(--sy-pane-height);
		overflow: auto;
	}

	.runs {
		border: var(--sy-border-width-default) solid var(--sy-color-border-default);
		border-radius: var(--sy-panel-radius);
	}

	.runs li {
		display: grid;
		grid-template-columns: 1fr 1fr auto;
		align-items: center;
		gap: var(--sy-space-4) var(--sy-space-12);
		padding: var(--sy-space-8) var(--sy-space-12);
	}

	.runs li + li {
		border-top: var(--sy-border-width-default) solid var(--sy-color-border-default);
	}

	.date {
		justify-self: start;
		padding: 0;
		border: 0;
		background: none;
		color: var(--sy-color-text-primary);
		font: inherit;
		text-align: start;
		cursor: pointer;
	}

	.date:hover {
		text-decoration: underline;
	}

	.date[aria-expanded='true'] {
		font-weight: var(--sy-font-weight-semibold);
	}

	.actions {
		display: flex;
		gap: var(--sy-space-8);
	}

	.note {
		grid-column: 1 / -1;
		color: var(--sy-status-warning-fg);
		font-size: var(--sy-font-size-small);
	}

	.muted {
		color: var(--sy-color-text-muted);
	}

	.pane {
		height: var(--sy-pane-height);
	}
</style>
