import { screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApiError, type LocationKind, type MemoryRun, type MemorySeed } from '../api/index.ts';
import { expectNoAxeViolations } from '../../test/axe';
import { location, renderWithBackend } from '../../test/backend';
import LocationDetail from './LocationDetail.svelte';
import { runDate } from './quarantine';

const GIB = 1024 ** 3;
const run = (runId: string, files: number, bytes: number, over: Partial<MemoryRun> = {}) =>
	({
		view: { runId, files, bytes, unfinishedPlan: null },
		files: [
			{ path: 'notes/todo.txt', size: 2048 },
			{ path: 'gone.txt', size: null }
		],
		...over
	}) satisfies MemoryRun;
const NEW = '20261228-101500-0a1b2c3d';
const OLD = '20261101-080000-4e5f6071';
const runs = () => [run(NEW, 57, GIB), run(OLD, 1, 0.2 * GIB)];

async function quarantine(content: MemoryRun[] | ApiError = runs(), kind: LocationKind = 'Folder') {
	const seed: MemorySeed = {
		locations: [location('NAS', { kind })],
		quarantine: { NAS: content }
	};
	const rendered = renderWithBackend(LocationDetail, { label: 'NAS', navigate: vi.fn() }, seed);
	const user = userEvent.setup();
	const calls = (method: string) =>
		rendered.backend.calls.filter((c) => c.method === method).map((c) => c.args);
	await screen.findByRole('tab', { name: 'Browse' });
	const open = () => user.click(screen.getByRole('tab', { name: 'Quarantine' }));
	const row = async (id: string) =>
		within(await screen.findByRole('listitem', { name: runDate(id) }));
	return { ...rendered, seed, user, calls, open, row };
}
const enabled = (button: HTMLElement) => !(button as HTMLButtonElement).disabled;

describe('quarantine of a location', () => {
	it('is read when it is opened, and shows runs with their files', async () => {
		const { open, calls, row, user, container } = await quarantine();
		expect(calls('quarantine.runs')).toEqual([]);
		await open();
		expect(await screen.findByText('58 files · 1.2 GiB in 2 runs')).toBeTruthy();
		const newest = await row(NEW);
		expect(newest.getByText('57 files · 1.0 GiB')).toBeTruthy();
		await user.click(newest.getByRole('button', { name: runDate(NEW) }));
		expect(await screen.findByText('notes/todo.txt')).toBeTruthy();
		expect(screen.getByText('2.0 KiB')).toBeTruthy();
		expect(screen.getByText('Restored or deleted')).toBeTruthy();
		await expectNoAxeViolations(container);
	});

	it('restores a run and lists what stayed', async () => {
		const left = [{ path: 'notes/todo.txt', reason: 'there is already something at its path' }];
		const { open, calls, row, user } = await quarantine([run(NEW, 58, GIB, { left })]);
		await open();
		await user.click((await row(NEW)).getByRole('button', { name: 'Restore' }));
		expect(await screen.findByText('57 files restored, 1 file stayed in quarantine')).toBeTruthy();
		expect(screen.getByText('notes/todo.txt: there is already something at its path')).toBeTruthy();
		expect(calls('quarantine.restore')).toEqual([['NAS', NEW]]);
		expect(calls('quarantine.runs')).toHaveLength(2);
	});

	it('deletes only after asking', async () => {
		const { open, calls, user } = await quarantine();
		await open();
		await user.click(await screen.findByRole('button', { name: 'Empty quarantine…' }));
		let dialog = within(await screen.findByRole('dialog', { name: 'Empty the quarantine?' }));
		expect(
			dialog.getByText('Delete 58 files (1.2 GiB) for good? This cannot be undone.')
		).toBeTruthy();
		await user.click(dialog.getByRole('button', { name: 'Cancel' }));
		await waitFor(() => {
			expect(screen.queryByRole('dialog')).toBeNull();
		});
		expect(calls('quarantine.empty')).toEqual([]);
		await user.click(screen.getByRole('button', { name: 'Empty quarantine…' }));
		dialog = within(await screen.findByRole('dialog'));
		await user.click(dialog.getByRole('button', { name: 'Delete for good' }));
		expect(await screen.findByText('The quarantine is empty.')).toBeTruthy();
		expect(calls('quarantine.empty')).toEqual([['NAS', [NEW, OLD]]]);
	});

	it('deletes one run', async () => {
		const { open, calls, row, user } = await quarantine();
		await open();
		await user.click((await row(OLD)).getByRole('button', { name: 'Delete…' }));
		const dialog = within(await screen.findByRole('dialog', { name: 'Delete this run?' }));
		expect(dialog.getByText(/^Delete 1 file \(205 MiB\) for good\?/)).toBeTruthy();
		await user.click(dialog.getByRole('button', { name: 'Delete for good' }));
		await waitFor(() => {
			expect(calls('quarantine.empty')).toEqual([['NAS', [OLD]]]);
		});
	});

	it('keeps the files of a plan that is not finished', async () => {
		const busy = run(NEW, 57, GIB);
		const view = { ...busy.view, unfinishedPlan: 7 };
		const { open, calls, row, user } = await quarantine([{ ...busy, view }, run(OLD, 1, GIB)]);
		await open();
		const newest = await row(NEW);
		expect(newest.getByText('Plan 7 is not finished; continue or undo it first.')).toBeTruthy();
		expect(enabled(newest.getByRole('button', { name: 'Restore' }))).toBe(false);
		expect(enabled(newest.getByRole('button', { name: 'Delete…' }))).toBe(false);
		await user.click(screen.getByRole('button', { name: 'Empty quarantine…' }));
		const dialog = within(await screen.findByRole('dialog'));
		expect(dialog.getByText(/^Delete 1 file/)).toBeTruthy();
		await user.click(dialog.getByRole('button', { name: 'Delete for good' }));
		await waitFor(() => {
			expect(calls('quarantine.empty')).toEqual([['NAS', [OLD]]]);
		});
	});

	it('frees a run once its plan is finished', async () => {
		const busy = run(NEW, 57, GIB);
		const view = { ...busy.view, unfinishedPlan: 7 };
		const { open, row, seed, runs: plans, backend } = await quarantine([{ ...busy, view }]);
		seed.plans = [
			{
				view: {
					header: { id: 7, status: 'Applying', createdMs: 0, finishedMs: null, sides: [] },
					permissions: false,
					groups: [],
					done: 0,
					leftAlone: 0,
					failed: 0
				},
				actions: []
			}
		];
		await open();
		expect(enabled((await row(NEW)).getByRole('button', { name: 'Restore' }))).toBe(false);
		await plans.undo(7, []);
		seed.quarantine = { NAS: [busy] };
		backend.emitPlan(7, {
			type: 'Failed',
			plan: 7,
			mode: 'Undo',
			error: { kind: 'Io', message: 'gone' }
		});
		await waitFor(async () => {
			expect(enabled((await row(NEW)).getByRole('button', { name: 'Restore' }))).toBe(true);
		});
	});

	it('says to connect a missing drive, and tries again', async () => {
		const { open, seed, user } = await quarantine(new ApiError('Unavailable', 'not here'));
		await open();
		expect(await screen.findByText('Connect its drive or share, then try again.')).toBeTruthy();
		seed.quarantine = { NAS: [] };
		await user.click(screen.getByRole('button', { name: 'Try again' }));
		expect(await screen.findByText('The quarantine is empty.')).toBeTruthy();
	});

	it('is only there for folders', async () => {
		await quarantine([], 'Android');
		expect(screen.queryByRole('tab', { name: 'Quarantine' })).toBeNull();
	});
});

describe('runDate', () => {
	it('reads the time from the name of a run, and copes with other names', () => {
		const local = new Date(Date.UTC(2026, 11, 28, 10, 15)).toLocaleString('en-US', {
			dateStyle: 'medium',
			timeStyle: 'short'
		});
		expect(runDate(NEW)).toBe(local);
		expect(runDate(`${NEW}-undo`)).toBe(`${local} (undo)`);
		expect(runDate('mine')).toBe('mine');
		expect(runDate('20261399-991500-0a1b2c3d')).toBe('20261399-991500-0a1b2c3d');
	});
});
