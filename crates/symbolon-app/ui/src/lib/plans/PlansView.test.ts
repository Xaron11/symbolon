import { screen, waitFor } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { MemorySeed, PlanHeaderView } from '../api/index.ts';
import { expectNoAxeViolations } from '../../test/axe';
import { renderWithBackend } from '../../test/backend';
import PlansView from './PlansView.svelte';

const side = (label: string, role: 'Source' | 'Backup' | 'CompareOnly') => ({
	label,
	root: `/media/${label.toLowerCase()}`,
	subpath: '',
	role,
	removed: false
});
const header = (id: number, over: Partial<PlanHeaderView> = {}): PlanHeaderView => ({
	id,
	status: 'Draft',
	createdMs: Date.now() - 2 * 3_600_000,
	finishedMs: null,
	sides: [side('Laptop', 'Source'), side('USB', 'Backup'), side('NAS', 'Backup')],
	...over
});
const seed = (...headers: PlanHeaderView[]): MemorySeed => ({
	plans: headers.map((h) => ({
		view: { header: h, permissions: false, groups: [], done: 0, leftAlone: 0, failed: 0 },
		actions: []
	}))
});

describe('plans', () => {
	it('offers to go on with a plan that stopped early', async () => {
		const stopped = { ...seed(header(5, { status: 'Applying' })), unfinishedPlans: [5] };
		renderWithBackend(PlansView, { navigate: vi.fn() }, stopped);
		expect(await screen.findByText('Plan 5 is not finished.')).toBeTruthy();
		const link = screen.getByRole('link', { name: 'Continue or undo it' });
		expect(link.getAttribute('href')).toBe('/plans/5');
	});

	it('lists plans and opens one with a click', async () => {
		const navigate = vi.fn();
		const user = userEvent.setup();
		const applied = header(3, {
			status: 'Applied',
			finishedMs: Date.now() - 60_000,
			sides: [side('Phone', 'CompareOnly'), side('Laptop', 'Source'), side('USB', 'Backup')]
		});
		const { container } = renderWithBackend(PlansView, { navigate }, seed(header(7), applied));
		const row = await screen.findByText('Laptop → USB, NAS');
		expect(screen.getByText('Laptop → USB')).toBeTruthy();
		expect(screen.getByText('Draft')).toBeTruthy();
		expect(screen.getByText('2 hours ago', { selector: '[aria-rowindex="2"] *' })).toBeTruthy();
		expect(screen.getByText('1 minute ago')).toBeTruthy();
		await expectNoAxeViolations(container);
		await user.click(row);
		await waitFor(() => {
			expect(navigate).toHaveBeenCalledWith('/plans/7');
		});
	});

	it('says how to make the first plan', async () => {
		renderWithBackend(PlansView, { navigate: vi.fn() }, seed());
		expect(await screen.findByText('No plans yet')).toBeTruthy();
		expect(screen.getByText('Compare two locations, then choose Make a plan.')).toBeTruthy();
		expect(screen.getByRole('link', { name: 'Go to Compare' })).toBeTruthy();
	});
});
