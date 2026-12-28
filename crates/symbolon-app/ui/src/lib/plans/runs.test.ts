import { describe, expect, it, vi } from 'vitest';
import {
	createMemoryBackend,
	type MemoryPlan,
	type PlanUpdate,
	type RunMode
} from '../api/index.ts';
import { toasts } from '../feedback/toasts.svelte';
import { createPlanRuns, runStatusText } from './runs.svelte';

const plan = (id: number): MemoryPlan => ({
	view: {
		header: { id, status: 'Draft', createdMs: 0, finishedMs: null, sides: [] },
		permissions: false,
		groups: [],
		done: 0,
		leftAlone: 0,
		failed: 0
	},
	actions: []
});
const progress = (over: Partial<Extract<PlanUpdate, { type: 'Progress' }>> = {}) =>
	({
		type: 'Progress',
		plan: 7,
		mode: 'Apply',
		actions: 1,
		bytes: 38,
		totalActions: 4,
		totalBytes: 100,
		elapsedMs: 10,
		...over
	}) satisfies PlanUpdate;
const finished = (over: Partial<Extract<PlanUpdate, { type: 'Finished' }>> = {}) =>
	({
		type: 'Finished',
		plan: 7,
		mode: 'Apply',
		done: 1251,
		skipped: 0,
		failed: 0,
		bytes: 100,
		withoutPermissions: 0,
		cancelled: false,
		stopped: [],
		leftFolders: [],
		...over
	}) satisfies PlanUpdate;
const started = (mode: RunMode = 'Apply'): PlanUpdate => ({
	type: 'Started',
	plan: 7,
	mode,
	actions: 4,
	bytes: 100
});
const lastToast = () => toasts.items.at(-1);

describe('runStatusText', () => {
	it('names the plan and how far it is', () => {
		expect(runStatusText([])).toBe('');
		expect(runStatusText([started()])).toBe('Applying plan 7');
		expect(runStatusText([progress()])).toBe('Applying plan 7 — 38%');
		expect(runStatusText([progress({ mode: 'Undo', bytes: 0, totalBytes: 0 })])).toBe(
			'Undoing plan 7 — 25%'
		);
		expect(runStatusText([progress(), progress({ plan: 8 })])).toBe('2 plans running');
	});
});

describe('plan runs', () => {
	it('follows a run to its end and remembers how it ended', async () => {
		const backend = createMemoryBackend({ plans: [plan(7)] });
		const runs = createPlanRuns(backend);
		const ended = vi.fn();
		runs.onFinished(ended);
		const { token } = await backend.plans.left(7, 'Apply');
		await runs.start(7, token, []);
		expect(runs.running).toHaveLength(1);
		backend.emitPlan(7, progress());
		expect(runs.last(7)).toEqual(progress());
		backend.emitPlan(7, finished());
		expect(runs.running).toEqual([]);
		expect(runs.last(7)).toEqual(finished());
		expect(ended).toHaveBeenCalledExactlyOnceWith(finished());
		expect(lastToast()).toMatchObject({ message: 'Plan 7: applied', tone: 'success' });
	});

	it('says how a run ended', async () => {
		const backend = createMemoryBackend({ plans: [plan(7)] });
		const runs = createPlanRuns(backend);
		const end = async (update: PlanUpdate) => {
			await runs.undo(7, []);
			backend.emitPlan(7, update);
			return lastToast();
		};
		expect(await end(finished({ mode: 'Undo' }))).toMatchObject({ message: 'Plan 7: undone' });
		expect(await end(finished({ cancelled: true }))).toMatchObject({
			message: 'Plan 7: stopped before it was finished',
			tone: 'warning'
		});
		expect(await end(finished({ stopped: [{ label: 'USB', reason: 'gone' }] }))).toMatchObject({
			tone: 'warning'
		});
		expect(await end(finished({ skipped: 2, failed: 1 }))).toMatchObject({
			message: 'Plan 7: applied, 3 changes were not made',
			tone: 'warning'
		});
		const error = { kind: 'Io', message: 'no room' } as const;
		expect(await end({ type: 'Failed', plan: 7, mode: 'Undo', error })).toMatchObject({
			message: 'Plan 7: could not be undone. no room',
			tone: 'error'
		});
	});

	it('follows running plans after a reload and names the unfinished ones', async () => {
		const backend = createMemoryBackend({ plans: [plan(7), plan(5)], unfinishedPlans: [5] });
		await backend.plans.undo(7, [], () => undefined);
		backend.emitPlan(7, progress());
		const runs = createPlanRuns(backend);
		await runs.init();
		expect(runs.running).toEqual([progress()]);
		expect(lastToast()).toMatchObject({
			message: 'Plan 5 is not finished. Open Plans to continue or undo it.',
			tone: 'warning'
		});
		backend.emitPlan(7, finished());
		expect(runs.running).toEqual([]);
	});
});
