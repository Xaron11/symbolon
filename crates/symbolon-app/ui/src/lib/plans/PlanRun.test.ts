import { screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type {
	BackupView,
	GroupView,
	MemoryBackend,
	MemoryPlan,
	PlanStatus,
	PlanUpdate
} from '../api/index.ts';
import { expectNoAxeViolations } from '../../test/axe';
import { renderWithBackend } from '../../test/backend';
import PlanDetail from './PlanDetail.svelte';

const GIB = 1024 ** 3;
const group = (over: Partial<GroupView>): GroupView => ({
	side: 1,
	kind: 'New',
	actions: 1,
	bytes: 0,
	ticked: 1,
	tickedBytes: 0,
	noted: 0,
	notedTicked: 0,
	...over
});
const side = (label: string, role: 'Source' | 'Backup') => ({
	label,
	root: `/media/${label.toLowerCase()}`,
	subpath: '',
	role,
	removed: false
});
const place = (index: number, over: Partial<BackupView> = {}): BackupView => ({
	side: index,
	root: `/media/${['laptop', 'usb', 'nas'][index] ?? ''}`,
	state: { type: 'Ready' },
	freeBytes: index === 0 ? null : 200 * GIB,
	...over
});
const NOT_HERE = {
	root: null,
	freeBytes: null,
	state: { type: 'NotHere', status: { type: 'Missing' } }
} satisfies Partial<BackupView>;

function plan(status: PlanStatus): MemoryPlan {
	return {
		view: {
			header: {
				id: 7,
				status,
				createdMs: Date.now(),
				finishedMs: null,
				sides: [side('Laptop', 'Source'), side('USB', 'Backup'), side('NAS', 'Backup')]
			},
			permissions: false,
			groups: [
				group({ ticked: 1204, tickedBytes: 12.1 * GIB }),
				group({ kind: 'Changed', ticked: 37 }),
				group({ kind: 'Moved', ticked: 12 }),
				group({ kind: 'Extra', ticked: 58 }),
				group({ side: 2 })
			],
			done: 0,
			leftAlone: 0,
			failed: 0
		},
		actions: [
			{
				id: 1,
				kind: 'New',
				ticked: true,
				note: null,
				status: 'Planned',
				side: 1,
				path: 'new/1.jpg',
				from: null,
				size: 1,
				detail: null
			}
		],
		backups: [place(0), place(1), place(2)]
	};
}

function review(
	status: PlanStatus = 'Draft',
	prepare?: (plan: MemoryPlan) => void,
	before?: (backend: MemoryBackend) => void
) {
	const stored = plan(status);
	prepare?.(stored);
	const rendered = renderWithBackend(
		PlanDetail,
		{ planId: 7, navigate: vi.fn() },
		{ plans: [stored] },
		before
	);
	const user = userEvent.setup();
	const calls = (method: string) =>
		rendered.backend.calls.filter((c) => c.method === method).map((c) => c.args);
	const open = async (button: string, title: string) => {
		await user.click(await screen.findByRole('button', { name: button }));
		return within(await screen.findByRole('dialog', { name: title }));
	};
	return { ...rendered, stored, user, calls, open };
}
const apply = 'Apply';
const enabled = (button: HTMLElement) => !(button as HTMLButtonElement).disabled;

const started: PlanUpdate = {
	type: 'Started',
	plan: 7,
	mode: 'Apply',
	actions: 1253,
	bytes: 12.4 * GIB
};
const progress: PlanUpdate = {
	type: 'Progress',
	plan: 7,
	mode: 'Apply',
	actions: 412,
	bytes: 3.9 * GIB,
	totalActions: 1253,
	totalBytes: 12.4 * GIB,
	elapsedMs: 1000
};
const finished = (over: Partial<Extract<PlanUpdate, { type: 'Finished' }>> = {}): PlanUpdate => ({
	type: 'Finished',
	plan: 7,
	mode: 'Apply',
	done: 1251,
	skipped: 0,
	failed: 0,
	bytes: 0,
	withoutPermissions: 0,
	cancelled: false,
	stopped: [],
	leftFolders: [],
	...over
});

describe('applying a plan', () => {
	it('says what happens on each backup, and warns about space without blocking', async () => {
		const { open, calls, user } = review('Draft', (p) => {
			p.backups = [place(0), place(1, { freeBytes: 9 * GIB }), place(2)];
		});
		const dialog = await open('Apply…', 'Apply plan 7?');
		const usb = within(await dialog.findByRole('region', { name: 'USB' }));
		expect(usb.getByText('/media/usb')).toBeTruthy();
		for (const line of [
			'copy 1,204 files (12.1 GiB)',
			'replace 37 files',
			'move 12 files',
			'move 58 files to quarantine'
		]) {
			expect(usb.getByText(line)).toBeTruthy();
		}
		expect(usb.getByText(/Not enough space/)).toBeTruthy();
		const nas = within(dialog.getByRole('region', { name: 'NAS' }));
		expect(nas.getByText('copy 1 file (0 B)')).toBeTruthy();
		await expectNoAxeViolations(screen.getByRole('dialog'));
		await user.click(dialog.getByRole('button', { name: apply }));
		await waitFor(() => {
			expect(screen.queryByRole('dialog')).toBeNull();
		});
		expect(calls('plans.start')).toEqual([[7, expect.any(Number), []]]);
	});

	it('asks once whether a new backup is the right folder', async () => {
		const { open, calls, user } = review('Draft', (p) => {
			p.backups = [place(0), place(1), place(2, { state: { type: 'FirstTime' } })];
		});
		const dialog = await open('Apply…', 'Apply plan 7?');
		const box = await dialog.findByRole('checkbox', {
			name: '/media/nas is the right folder for NAS'
		});
		const button = dialog.getByRole('button', { name: apply });
		expect(enabled(button)).toBe(false);
		await user.click(box);
		await user.click(button);
		await waitFor(() => {
			expect(calls('plans.start')).toEqual([[7, expect.any(Number), ['NAS']]]);
		});
	});

	it('waits for a backup that is not here', async () => {
		const { open, stored, user } = review('Draft', (p) => {
			p.backups = [place(0), place(1), place(2, NOT_HERE)];
		});
		const dialog = await open('Apply…', 'Apply plan 7?');
		const nas = within(await dialog.findByRole('region', { name: 'NAS' }));
		expect(nas.getByText(/Not connected/)).toBeTruthy();
		expect(nas.getByText(/Connect its drive or share, then try again\./)).toBeTruthy();
		expect(enabled(dialog.getByRole('button', { name: apply }))).toBe(false);
		stored.backups = [place(0), place(1), place(2)];
		await user.click(dialog.getByRole('button', { name: 'Try again' }));
		await waitFor(() => {
			expect(enabled(dialog.getByRole('button', { name: apply }))).toBe(true);
		});
	});

	it('waits for the source, and not for a backup with nothing to do', async () => {
		const { open } = review('Draft', (p) => {
			p.view.groups = p.view.groups.filter((g) => g.side === 1);
			p.backups = [place(0, NOT_HERE), place(1), place(2, NOT_HERE)];
		});
		const dialog = await open('Apply…', 'Apply plan 7?');
		expect(
			within(await dialog.findByRole('region', { name: 'Laptop' })).getByText(/Not connected/)
		);
		expect(dialog.queryByRole('region', { name: 'NAS' })).toBeNull();
		expect(enabled(dialog.getByRole('button', { name: apply }))).toBe(false);
	});

	it('shows the new numbers when the plan changed meanwhile', async () => {
		const { open, backend, stored, user } = review();
		const dialog = await open('Apply…', 'Apply plan 7?');
		await dialog.findByText('replace 37 files');
		const changed = stored.view.groups.find((g) => g.kind === 'Changed');
		if (changed) changed.ticked = 36;
		// Another window was shown the plan since.
		await backend.plans.left(7, 'Apply');
		await user.click(dialog.getByRole('button', { name: apply }));
		expect(
			await dialog.findByText('The plan changed meanwhile. Check the numbers again.')
		).toBeTruthy();
		expect(await dialog.findByText('replace 36 files')).toBeTruthy();
		await user.click(dialog.getByRole('button', { name: apply }));
		await waitFor(() => {
			expect(screen.queryByRole('dialog')).toBeNull();
		});
	});

	it('cannot be applied once the source was removed, or with nothing ticked', async () => {
		const first = review('Draft', (p) => {
			const [source] = p.view.header.sides;
			if (source) source.removed = true;
		});
		expect(enabled(await screen.findByRole('button', { name: 'Apply…' }))).toBe(false);
		first.unmount();
		review('Draft', (p) => {
			for (const g of p.view.groups) g.ticked = 0;
		});
		expect(enabled(await screen.findByRole('button', { name: 'Apply…' }))).toBe(false);
	});

	it('shows how far it is and can be cancelled', async () => {
		const { runs, backend, stored, user, calls, container } = review();
		await screen.findByRole('button', { name: 'Apply…' });
		const { token } = await backend.plans.left(7, 'Apply');
		await runs.start(7, token, []);
		stored.view.header.status = 'Applying';
		backend.emitPlan(7, started);
		backend.emitPlan(7, progress);
		expect(
			await screen.findByText('Applying: 412 of 1,253 changes, 3.9 GiB of 12.4 GiB')
		).toBeTruthy();
		expect(screen.getByRole('progressbar', { name: 'Applying plan 7' })).toBeTruthy();
		expect(screen.queryByRole('region', { name: 'USB' })).toBeNull();
		for (const name of ['Apply…', 'Discard…', 'Continue…', 'Undo…', 'Tick all shown']) {
			expect(screen.queryByRole('button', { name })).toBeNull();
		}
		await expectNoAxeViolations(container);
		await user.click(screen.getByRole('button', { name: 'Cancel' }));
		expect(calls('plans.cancel')).toEqual([[7]]);
		backend.emitPlan(7, finished({ cancelled: true, done: 412 }));
		expect(await screen.findByRole('button', { name: 'Continue…' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Undo…' })).toBeTruthy();
		expect(screen.getByRole('region', { name: 'USB' })).toBeTruthy();
	});

	it('reads the plan at most once a second while it runs, and at its end', async () => {
		const { runs, backend, calls } = review();
		await screen.findByRole('button', { name: 'Apply…' });
		const { token } = await backend.plans.left(7, 'Apply');
		await runs.start(7, token, []);
		const before = calls('plans.get').length;
		for (let i = 0; i < 20; i++) {
			backend.emitPlan(7, { ...progress, actions: i });
			await new Promise((done) => setTimeout(done, 5));
		}
		const during = calls('plans.get').length;
		expect(during - before).toBeLessThanOrEqual(1);
		backend.emitPlan(7, finished());
		await waitFor(() => {
			expect(calls('plans.get').length).toBeGreaterThan(during);
		});
	});

	it('says what was done and shows what was left alone', async () => {
		const { runs, backend, stored, user, calls } = review();
		await screen.findByRole('button', { name: 'Apply…' });
		const { token } = await backend.plans.left(7, 'Apply');
		await runs.start(7, token, []);
		stored.view.header.status = 'Applied';
		Object.assign(stored.view, { done: 1251, leftAlone: 2 });
		const [row] = stored.actions;
		if (row)
			Object.assign(row, { status: 'Skipped', detail: 'the source file is no longer there' });
		backend.emitPlan(
			7,
			finished({
				skipped: 2,
				withoutPermissions: 3,
				stopped: [{ label: 'NAS', reason: 'the disk is full' }],
				leftFolders: [{ path: 'new', reason: 'it is not empty' }]
			})
		);
		expect(await screen.findByText('1,251 done · 2 left alone · 0 failed')).toBeTruthy();
		expect(screen.getByText('NAS: the disk is full')).toBeTruthy();
		expect(screen.getByText('new: it is not empty')).toBeTruthy();
		expect(screen.getByText(/3 files were copied without their permissions/)).toBeTruthy();
		await user.click(screen.getByRole('button', { name: 'Show what was left alone' }));
		await waitFor(() => {
			expect(calls('plans.actions').at(-1)?.[1]).toEqual({ leftAlone: true });
		});
		expect(await screen.findByText('Left alone: the source file is no longer there')).toBeTruthy();
		expect(
			screen.getByRole<HTMLInputElement>('checkbox', { name: 'Only what was left alone' }).checked
		).toBe(true);
	});

	it('shows a plan that already runs', async () => {
		const { runs } = review('Applying', undefined, (backend) => {
			void backend.plans.undo(7, [], () => undefined);
			backend.emitPlan(7, progress);
		});
		await runs.init();
		expect(await screen.findByText(/^Applying: 412 of 1,253 changes/)).toBeTruthy();
	});

	it('continues a plan that stopped early', async () => {
		const { open, user, calls } = review('Applying');
		expect(await screen.findByText('This plan is not finished.')).toBeTruthy();
		const dialog = await open('Continue…', 'Continue plan 7?');
		await dialog.findByText('replace 37 files');
		await user.click(dialog.getByRole('button', { name: 'Continue' }));
		await waitFor(() => {
			expect(calls('plans.start')).toHaveLength(1);
		});
	});
});

describe('undoing a plan', () => {
	it('says what returns and what goes to quarantine', async () => {
		const { open, user, calls } = review('Applied', (p) => {
			// Undoing needs no source.
			p.backups = [place(0, NOT_HERE), place(1), place(2)];
		});
		const dialog = await open('Undo…', 'Undo plan 7?');
		expect(
			dialog.getByText(
				'Old versions, moved and removed files return to their places. Copied files go to quarantine. Files changed since then are left alone.'
			)
		).toBeTruthy();
		const usb = within(await dialog.findByRole('region', { name: 'USB' }));
		for (const line of [
			'move 1,204 copied files to quarantine',
			'put back 37 old versions',
			'move 12 files back',
			'put back 58 files from quarantine'
		]) {
			expect(usb.getByText(line)).toBeTruthy();
		}
		await user.click(dialog.getByRole('button', { name: 'Undo' }));
		await waitFor(() => {
			expect(calls('plans.undo')).toEqual([[7, []]]);
		});
	});

	it('goes on with an undo that stopped early, and offers nothing after it', async () => {
		const first = review('Undoing');
		expect(await screen.findByRole('button', { name: 'Continue undoing…' })).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Continue…' })).toBeNull();
		first.unmount();
		review('Undone');
		await screen.findByText('Undone');
		expect(screen.queryByRole('button', { name: /Undo|Continue|Apply…/ })).toBeNull();
	});
});
