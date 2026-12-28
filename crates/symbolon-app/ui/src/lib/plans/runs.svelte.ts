import { getContext, setContext } from 'svelte';
import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { toApiError, type Backend, type PlanUpdate, type RunMode } from '../api/index.ts';
import { toasts } from '../feedback/toasts.svelte';

/** The window may still be opening when the app says what was left unfinished. */
const START_NOTICE_MS = 20_000;

const count = new Intl.NumberFormat('en-US');

/** "Applying" or "Undoing". */
export function runVerb(mode: RunMode): string {
	return mode === 'Apply' ? 'Applying' : 'Undoing';
}

/** The fraction a running plan has done: of the bytes, or of the changes when it copies nothing. */
export function runFraction(update: PlanUpdate | undefined): number | undefined {
	if (update?.type !== 'Progress') return undefined;
	const [done, total] =
		update.totalBytes > 0
			? [update.bytes, update.totalBytes]
			: [update.actions, update.totalActions];
	return total > 0 ? Math.min(1, done / total) : undefined;
}

/** The words screen readers hear for the running plans: only when a run starts or ends. */
export function runAnnouncement(running: readonly PlanUpdate[]): string {
	const [run] = running;
	if (!run) return '';
	return running.length > 1
		? `${String(running.length)} plans running`
		: `${runVerb(run.mode)} plan ${String(run.plan)}`;
}

/** The status bar's words for the running plans; empty when none runs. */
export function runStatusText(running: readonly PlanUpdate[]): string {
	const fraction = running.length === 1 ? runFraction(running[0]) : undefined;
	const words = runAnnouncement(running);
	return fraction === undefined ? words : `${words} — ${String(Math.floor(fraction * 100))}%`;
}

/** Whether `update` is the last one of its run. */
function isEnd(update: PlanUpdate): update is Extract<PlanUpdate, { type: 'Finished' | 'Failed' }> {
	return update.type === 'Finished' || update.type === 'Failed';
}

function tellEnd(update: Extract<PlanUpdate, { type: 'Finished' | 'Failed' }>) {
	const plan = `Plan ${String(update.plan)}`;
	const done = update.mode === 'Apply' ? 'applied' : 'undone';
	if (update.type === 'Failed') {
		toasts.show(`${plan}: could not be ${done}. ${update.error.message}`, 'error');
		return;
	}
	const left = update.skipped + update.failed;
	if (update.cancelled || update.stopped.length > 0) {
		toasts.show(`${plan}: stopped before it was finished`, 'warning');
	} else if (left > 0) {
		const changes = left === 1 ? '1 change was' : `${count.format(left)} changes were`;
		toasts.show(`${plan}: ${done}, ${changes} not made`, 'warning');
	} else {
		toasts.show(`${plan}: ${done}`, 'success');
	}
}

/** Plans being applied or undone in the backend, as the whole app sees them. */
export interface PlanRuns {
	/** The latest update of each running plan. */
	readonly running: readonly PlanUpdate[];
	/** The latest update of plan `id` since the app opened, also when its run has ended. */
	last(id: number): PlanUpdate | undefined;
	isRunning(id: number): boolean;
	/** Applies a plan, or goes on with it, if what is left is still what `token` named. */
	start(id: number, token: number, confirmed: string[]): Promise<void>;
	undo(id: number, confirmed: string[]): Promise<void>;
	cancel(id: number): Promise<void>;
	/** Follows plans already running (after a reload), and names those that stopped early. */
	init(): Promise<void>;
	/** Calls `listener` with the last update of every run that ends. */
	onFinished(listener: (update: PlanUpdate) => void): () => void;
}

/** Tracks plans run through `backend`, telling people when one ends. */
export function createPlanRuns(backend: Backend): PlanRuns {
	const latest = new SvelteMap<number, PlanUpdate>();
	const listeners = new SvelteSet<(update: PlanUpdate) => void>();

	const receive = (update: PlanUpdate) => {
		latest.set(update.plan, update);
		if (!isEnd(update)) return;
		tellEnd(update);
		for (const listener of [...listeners]) listener(update);
	};
	const run = async (
		id: number,
		mode: RunMode,
		begin: (onUpdate: (update: PlanUpdate) => void) => Promise<void>
	) => {
		// Updates can arrive before the command returns; a tiny plan may even have ended.
		const heard = { any: false };
		await begin((update) => {
			heard.any = true;
			receive(update);
		});
		if (!heard.any) latest.set(id, { type: 'Started', plan: id, mode, actions: 0, bytes: 0 });
	};
	const isRunning = (id: number) => {
		const update = latest.get(id);
		return update !== undefined && !isEnd(update);
	};

	return {
		get running() {
			return [...latest.values()].filter((update) => !isEnd(update));
		},
		last: (id) => latest.get(id),
		isRunning,
		start: (id, token, confirmed) =>
			run(id, 'Apply', (onUpdate) => backend.plans.start(id, token, confirmed, onUpdate)),
		undo: (id, confirmed) =>
			run(id, 'Undo', (onUpdate) => backend.plans.undo(id, confirmed, onUpdate)),
		cancel: (id) => backend.plans.cancel(id),
		async init() {
			for (const update of await backend.plans.running()) {
				if (isEnd(update)) continue;
				latest.set(update.plan, update);
				try {
					await backend.plans.attach(update.plan, receive);
				} catch (e) {
					// It ended between listing and attaching; anything else is worth saying.
					latest.delete(update.plan);
					const error = toApiError(e);
					if (error.kind !== 'NotFound')
						toasts.show(`Plan ${String(update.plan)}: ${error.message}`, 'error');
				}
			}
			for (const id of await backend.plans.unfinished()) {
				if (isRunning(id)) continue;
				toasts.show(
					`Plan ${String(id)} is not finished. Open Plans to continue or undo it.`,
					'warning',
					START_NOTICE_MS
				);
			}
		},
		onFinished(listener) {
			listeners.add(listener);
			return () => listeners.delete(listener);
		}
	};
}

const KEY = Symbol('sy-plan-runs');

/** Makes `runs` available to the components below the caller. */
export function providePlanRuns(runs: PlanRuns): void {
	setContext(KEY, runs);
}

/** The plan runs provided by an ancestor; throws when there are none. */
export function planRuns(): PlanRuns {
	const found = getContext<PlanRuns | undefined>(KEY);
	if (!found) throw new Error('no plan runs provided; call providePlanRuns in a parent');
	return found;
}
