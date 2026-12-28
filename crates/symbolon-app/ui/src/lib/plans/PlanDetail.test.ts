import { screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { ActionView, GroupView, MemoryPlan, PlanStatus } from '../api/index.ts';
import { expectNoAxeViolations } from '../../test/axe';
import { renderWithBackend } from '../../test/backend';
import { toasts } from '../feedback/toasts.svelte';
import { cleanFolder, groupTick } from './kinds';
import PlanDetail from './PlanDetail.svelte';

const group = (over: Partial<GroupView>): GroupView => ({
	side: 1,
	kind: 'New',
	actions: 1,
	bytes: 1024,
	ticked: 1,
	tickedBytes: 1024,
	noted: 0,
	notedTicked: 0,
	...over
});
const action = (id: number, over: Partial<ActionView>): ActionView => ({
	id,
	kind: 'New',
	ticked: true,
	note: null,
	status: 'Planned',
	side: 1,
	path: `new/${String(id)}.jpg`,
	from: null,
	size: 1024,
	detail: null,
	...over
});
const side = (label: string, role: 'Source' | 'Backup') => ({
	label,
	root: `/media/${label.toLowerCase()}`,
	subpath: '',
	role,
	removed: false
});

function plan(status: PlanStatus = 'Draft'): MemoryPlan {
	return {
		view: {
			header: {
				id: 7,
				status,
				createdMs: Date.now() - 5 * 60_000,
				finishedMs: null,
				sides: [side('Laptop', 'Source'), side('USB', 'Backup'), side('NAS', 'Backup')]
			},
			permissions: false,
			groups: [
				group({ actions: 1204, ticked: 1204, bytes: 2048, tickedBytes: 2048 }),
				group({ kind: 'Changed', actions: 2, ticked: 0, tickedBytes: 0, noted: 1 }),
				group({ kind: 'Moved' }),
				group({ kind: 'Extra', ticked: 0, tickedBytes: 0 }),
				group({ kind: 'Problem', ticked: 0, bytes: 0, tickedBytes: 0, noted: 1 }),
				group({ side: 2 })
			],
			done: 0,
			leftAlone: 0,
			failed: 0
		},
		actions: [
			action(1, {}),
			action(2, { kind: 'Changed', path: 'edited.txt', ticked: false }),
			action(3, { kind: 'Changed', path: 'Photos/todo.txt', ticked: false, note: 'BackupNewer' }),
			action(4, { kind: 'Moved', path: 'new/a.jpg', from: 'old/a.jpg' }),
			action(5, { kind: 'Extra', path: 'tmp/x.bin', ticked: false }),
			action(6, { kind: 'Problem', path: 'music', ticked: false, note: 'KindClash', size: null }),
			action(7, { side: 2 })
		]
	};
}

function review(status?: PlanStatus, planId = 7) {
	const rendered = renderWithBackend(PlanDetail, { planId }, { plans: [plan(status)] });
	const user = userEvent.setup();
	const card = async (name: string) => within(await screen.findByRole('region', { name }));
	const calls = (method: string) =>
		rendered.backend.calls.filter((c) => c.method === method).map((c) => c.args);
	const lastShown = () => calls('plans.actions').at(-1)?.[1];
	return { ...rendered, user, card, calls, lastShown };
}
const rowBox = (name: string) => screen.findByRole<HTMLInputElement>('checkbox', { name });

describe('plan review', () => {
	it('shows what would change on each backup', async () => {
		const { card, container } = review();
		const usb = await card('USB');
		expect(usb.getByText('/media/usb')).toBeTruthy();
		expect(usb.getByText('2.0 KiB to copy')).toBeTruthy();
		expect(usb.getByText('1,204')).toBeTruthy();
		expect(usb.getByText(/nothing is deleted/)).toBeTruthy();
		expect((await card('NAS')).getByText('1.0 KiB to copy')).toBeTruthy();
		expect(screen.getByRole('heading', { name: 'Laptop → USB, NAS' })).toBeTruthy();
		expect(screen.getByText('Draft')).toBeTruthy();
		expect(screen.getByText(/Made 5 minutes ago\. Nothing is written/)).toBeTruthy();
		expect(await screen.findByText('old/a.jpg → new/a.jpg')).toBeTruthy();
		expect(screen.getByText('Backup is newer')).toBeTruthy();
		expect(screen.getByText('7 shown')).toBeTruthy();
		await expectNoAxeViolations(container);
	});

	it('ticks a group without the files that need a look', async () => {
		const { user, card, calls } = review();
		const usb = await card('USB');
		await user.click(usb.getByRole('checkbox', { name: 'Changed files' }));
		expect(calls('plans.tick')).toEqual([
			[7, { type: 'Matching', filter: { kind: 'Changed', side: 1, noted: false } }, true]
		]);
		await waitFor(() => {
			expect(usb.getByRole<HTMLInputElement>('checkbox', { name: 'Changed files' }).checked).toBe(
				true
			);
		});
		await waitFor(async () => {
			expect((await rowBox('Apply edited.txt')).checked).toBe(true);
		});
		expect((await rowBox('Apply Photos/todo.txt')).checked).toBe(false);
	});

	it('ticks one change with Space and gives problems no checkbox', async () => {
		const { user, calls } = review();
		await rowBox('Apply edited.txt');
		expect(screen.queryByRole('checkbox', { name: 'Apply music' })).toBeNull();
		screen.getByRole('grid', { name: 'Changes' }).focus();
		await user.keyboard('j ');
		await waitFor(() => {
			expect(calls('plans.tick')).toEqual([[7, { type: 'Actions', ids: [2] }, true]]);
		});
	});

	it('shows a group, what needs a look, and a folder', async () => {
		const { user, card, lastShown } = review();
		const usb = await card('USB');
		await user.click(usb.getByRole('button', { name: 'Changed files' }));
		await waitFor(() => {
			expect(lastShown()).toEqual({ kind: 'Changed', side: 1 });
		});
		await user.click(usb.getByRole('button', { name: '1 needs a look, 0 ticked' }));
		await waitFor(() => {
			expect(lastShown()).toEqual({ kind: 'Changed', side: 1, noted: true });
		});
		await user.type(screen.getByRole('textbox', { name: 'In folder' }), '/Photos/{Enter}');
		await waitFor(() => {
			expect(lastShown()).toEqual({ kind: 'Changed', side: 1, noted: true, under: 'Photos' });
		});
	});

	it('ticks all shown, and those that need a look only when they are asked for', async () => {
		const { user, calls } = review();
		await rowBox('Apply edited.txt');
		await user.click(screen.getByRole('button', { name: 'Tick all shown' }));
		await user.click(screen.getByRole('button', { name: 'Untick all shown' }));
		await user.click(screen.getByRole('checkbox', { name: 'Only what needs a look' }));
		await user.click(screen.getByRole('button', { name: 'Tick all shown' }));
		await waitFor(() => {
			expect(calls('plans.tick')).toEqual([
				[7, { type: 'Matching', filter: { noted: false } }, true],
				[7, { type: 'Matching', filter: {} }, false],
				[7, { type: 'Matching', filter: { noted: true } }, true]
			]);
		});
	});

	it('is read-only once it is no draft', async () => {
		const { user, card, calls } = review('Applied');
		expect((await rowBox('Apply edited.txt')).disabled).toBe(true);
		const usb = await card('USB');
		expect(usb.getByRole<HTMLInputElement>('checkbox', { name: 'Changed files' }).disabled).toBe(
			true
		);
		expect(screen.queryByRole('button', { name: 'Tick all shown' })).toBeNull();
		screen.getByRole('grid', { name: 'Changes' }).focus();
		await user.keyboard(' ');
		expect(calls('plans.tick')).toEqual([]);
		expect(screen.getByRole('columnheader', { name: 'Status' })).toBeTruthy();
	});

	it('reads everything again when the plan changed elsewhere', async () => {
		const { user, backend, card } = review();
		const usb = await card('USB');
		const stored = backend.seed.plans?.[0];
		if (stored) stored.view.header.status = 'Discarded';
		await user.click(usb.getByRole('checkbox', { name: 'Changed files' }));
		expect(await screen.findByText('Discarded')).toBeTruthy();
		expect(toasts.items.at(-1)?.message).toContain('can no longer be changed');
	});

	it('says when there is no such plan', async () => {
		review('Draft', 8);
		expect(await screen.findByText('This plan no longer exists.')).toBeTruthy();
	});
});

describe('plan words', () => {
	it('cleans a typed folder', () => {
		for (const typed of ['Photos', 'Photos/', '/Photos', ' Photos ']) {
			expect(cleanFolder(typed)).toBe('Photos');
		}
		expect(cleanFolder('a/b/')).toBe('a/b');
		expect(cleanFolder(' / ')).toBeNull();
	});

	it('knows how much of a group is ticked', () => {
		expect(groupTick(group({ actions: 2, ticked: 2 }))).toBe('on');
		expect(groupTick(group({ actions: 2, ticked: 0 }))).toBe('off');
		expect(groupTick(group({ actions: 2, ticked: 1 }))).toBe('mixed');
		expect(groupTick(group({ actions: 2, ticked: 1, noted: 1, notedTicked: 1 }))).toBe('off');
		expect(groupTick(group({ actions: 2, ticked: 0, noted: 2 }))).toBe('none');
		expect(groupTick(group({ kind: 'Problem', actions: 2, ticked: 0 }))).toBe('none');
	});
});
