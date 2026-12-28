import { describe, expect, it } from 'vitest';
import type { ApiError } from './errors';
import { createMemoryBackend, type MemorySeed } from './memory';
import { planActions, planHeaders } from './sources';
import type { ActionView, ScanUpdate } from './types';

describe('memory backend', () => {
	it('adds, lists and refuses duplicate labels like the bridge', async () => {
		const b = createMemoryBackend();
		const request = {
			label: 'Photos',
			kind: { type: 'Folder' as const, path: '/photos' },
			hashPolicy: 'Lazy' as const,
			ignorePatterns: []
		};
		await b.locations.add(request);
		await expect(b.locations.list()).resolves.toHaveLength(1);
		const error = await b.locations.add(request).catch((e: unknown) => e);
		expect((error as ApiError).kind).toBe('AlreadyExists');
	});

	it('streams scan updates to followers and ends on Finished', async () => {
		const b = createMemoryBackend();
		await b.locations.add({
			label: 'Photos',
			kind: { type: 'Folder', path: '/p' },
			hashPolicy: 'Lazy',
			ignorePatterns: []
		});
		const seen: ScanUpdate[] = [];
		await b.scans.start('Photos', (u) => seen.push(u));
		b.emitScan('Photos', { type: 'Started', label: 'Photos', scanId: 1 });
		const late: ScanUpdate[] = [];
		await b.scans.attach('Photos', (u) => late.push(u));
		expect(late).toEqual([{ type: 'Started', label: 'Photos', scanId: 1 }]);
		await expect(b.scans.running()).resolves.toHaveLength(1);
		await expect(b.locations.remove('Photos')).rejects.toMatchObject({ kind: 'AlreadyScanning' });
		b.emitScan('Photos', {
			type: 'Finished',
			label: 'Photos',
			scanId: 1,
			status: 'Completed',
			files: 1,
			bytes: 1,
			hashedFiles: 0,
			warnings: 0,
			elapsedMs: 5
		});
		expect(seen).toHaveLength(2);
		await expect(b.scans.running()).resolves.toEqual([]);
	});

	it('closed comparisons are not found', async () => {
		const b = createMemoryBackend({
			comparison: { summary: { categories: [], onlyIn: [] }, rows: [] }
		});
		const { id } = await b.compare.open(
			{
				sides: [{ label: 'a' }, { label: 'b' }],
				nfc: false,
				caseInsensitive: false,
				duplicates: false
			},
			() => undefined
		);
		await b.compare.close(id);
		await expect(b.compare.count(id, {})).rejects.toMatchObject({ kind: 'NotFound' });
	});
});

describe('memory backend system', () => {
	it('pickFolder returns the seeded folder', async () => {
		await expect(createMemoryBackend({ pickedFolder: '/p' }).system.pickFolder()).resolves.toBe(
			'/p'
		);
		await expect(createMemoryBackend().system.pickFolder()).resolves.toBeUndefined();
	});
});

describe('memory plans', () => {
	const action = (id: number, over: Partial<ActionView> = {}): ActionView => ({
		id,
		kind: 'Changed',
		ticked: true,
		note: null,
		status: 'Planned',
		side: 1,
		path: `d/${String(id)}`,
		from: null,
		size: 10,
		detail: null,
		...over
	});
	const group = {
		side: 1,
		kind: 'Changed' as const,
		actions: 2,
		bytes: 20,
		ticked: 1,
		tickedBytes: 10,
		noted: 1,
		notedTicked: 0
	};
	const seed = (): MemorySeed => ({
		plans: [
			{
				view: {
					header: { id: 7, status: 'Draft', createdMs: 0, finishedMs: null, sides: [] },
					permissions: false,
					groups: [{ ...group }],
					done: 0,
					leftAlone: 0,
					failed: 0
				},
				actions: [action(1), action(2, { note: 'BackupNewer', ticked: false, path: 'e' })]
			}
		]
	});

	it('ticks what a filter shows and keeps the totals in step', async () => {
		const backend = createMemoryBackend(seed());
		const tick = (noted: boolean, ticked: boolean) =>
			backend.plans.tick(7, { type: 'Matching', filter: { kind: 'Changed', noted } }, ticked);
		await expect(tick(false, true)).resolves.toBe(0);
		await expect(tick(true, true)).resolves.toBe(1);
		const { groups } = await backend.plans.get(7);
		expect(groups).toEqual([{ ...group, ticked: 2, tickedBytes: 20, notedTicked: 1 }]);
	});

	it('serves a plan page by page through its sources', async () => {
		const backend = createMemoryBackend(seed());
		const source = planActions(backend, 7, { under: 'd' });
		await expect(source.count()).resolves.toBe(1);
		await expect(source.rows(0, 10)).resolves.toMatchObject([{ id: 1 }]);
		await expect(planHeaders(backend).rows(0, 10)).resolves.toMatchObject([{ id: 7 }]);
	});

	it('plays a run to everyone who follows it', async () => {
		const backend = createMemoryBackend(seed());
		const first: string[] = [];
		const returned: string[] = [];
		const { token } = await backend.plans.left(7, 'Apply');
		await expect(backend.plans.start(7, token + 1, [], () => undefined)).rejects.toMatchObject({
			kind: 'PlanChanged'
		});
		await backend.plans.start(7, token, [], (u) => first.push(u.type));
		backend.emitPlan(7, { type: 'Started', plan: 7, mode: 'Apply', actions: 1, bytes: 10 });
		await expect(backend.plans.running()).resolves.toMatchObject([{ plan: 7 }]);
		await backend.plans.attach(7, (u) => returned.push(u.type));
		backend.emitPlan(7, {
			type: 'Failed',
			plan: 7,
			mode: 'Apply',
			error: { kind: 'Io', message: 'gone' }
		});
		expect(first).toEqual(['Started', 'Failed']);
		expect(returned).toEqual(['Started', 'Failed']);
		await expect(backend.plans.running()).resolves.toEqual([]);
	});

	it('refuses to change a plan that is no draft', async () => {
		const backend = createMemoryBackend(seed());
		await backend.plans.discard(7);
		await expect(backend.plans.discard(7)).rejects.toMatchObject({ kind: 'PlanChanged' });
		await expect(backend.plans.get(8)).rejects.toMatchObject({ kind: 'NotFound' });
	});
});
