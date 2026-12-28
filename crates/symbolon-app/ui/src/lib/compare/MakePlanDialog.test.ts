import { screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { ApiError, type CompareRowView, type LocationView, type MemorySeed } from '../api/index.ts';
import { expectNoAxeViolations } from '../../test/axe';
import { location, renderWithBackend } from '../../test/backend';
import CompareView from './CompareView.svelte';

const row = (key: string, category: CompareRowView['category']): CompareRowView => ({
	key,
	display: key,
	category,
	presence: [0, 1],
	assumed: false,
	size: 10,
	cells: []
});

const seed = (locations: LocationView[]): MemorySeed => ({
	locations,
	createdPlan: 7,
	comparison: {
		summary: {
			categories: [
				{ category: 'identical', rows: 1, entries: 2, bytes: 20, assumedRows: 0 },
				{ category: 'different', rows: 2, entries: 4, bytes: 40, assumedRows: 0 },
				{ category: 'unverified', rows: 812, entries: 1624, bytes: 40, assumedRows: 0 }
			],
			onlyIn: []
		},
		rows: [row('a.jpg', 'different'), row('b.jpg', 'different'), row('same.jpg', 'identical')]
	}
});

/** An open comparison of `locations` whose verification has ended as `end`. */
async function compared(
	locations = [location('Laptop'), location('USB')],
	end: 'Done' | 'Cancelled' | 'running' = 'Done'
) {
	const navigate = vi.fn();
	const sides = locations.map((l) => l.label).join(',');
	const rendered = renderWithBackend(
		CompareView,
		{ query: new URLSearchParams({ sides }), navigate },
		seed(locations)
	);
	const button = await screen.findByRole<HTMLButtonElement>('button', { name: 'Make a plan…' });
	if (end !== 'running') {
		rendered.backend.emitVerify(1, { type: end });
		await waitFor(() => {
			expect(button.disabled).toBe(false);
		});
	}
	const created = () =>
		rendered.backend.calls.filter((c) => c.method === 'plans.create').map((c) => c.args[0]);
	return { ...rendered, navigate, button, created, user: userEvent.setup() };
}

const dialog = () => screen.findByRole('dialog', { name: 'Make a plan' });

describe('making a plan', () => {
	it('waits until the comparison is verified', async () => {
		const { button } = await compared(undefined, 'running');
		expect(button.disabled).toBe(true);
		expect(button.title).toBe('Wait until the comparison is verified, or cancel the verification.');
	});

	it('plans everything from the first location to the second and opens the plan', async () => {
		const { user, button, created, navigate } = await compared();
		await user.click(button);
		const form = within(await dialog());
		expect(form.queryByText(/not verified/)).toBeNull();
		await expectNoAxeViolations(await dialog());
		await user.click(await form.findByRole('button', { name: 'Make plan' }));
		await waitFor(() => {
			expect(navigate).toHaveBeenCalledWith('/plans/7');
		});
		expect(created()).toEqual([
			{ comparison: 1, roles: ['Source', 'Backup'], rows: { type: 'All' }, permissions: false }
		]);
	});

	it('plans the picked rows, which survive sorting and filters', async () => {
		const { user, button, created } = await compared();
		await user.click(await screen.findByRole('checkbox', { name: 'Pick a.jpg' }));
		expect(screen.queryByRole('checkbox', { name: 'Pick same.jpg' })).toBeNull();
		await user.click(screen.getByRole('button', { name: 'Size' }));
		await waitFor(() => {
			expect(screen.getByRole<HTMLInputElement>('checkbox', { name: 'Pick a.jpg' }).checked).toBe(
				true
			);
		});
		const filters = within(screen.getByRole('group', { name: 'Filters' }));
		await user.click(filters.getByRole('button', { name: 'Identical' }));
		expect(await screen.findByText('1 row picked')).toBeTruthy();
		await user.click(button);
		const form = within(await dialog());
		expect(form.getByRole<HTMLInputElement>('radio', { name: 'The picked row' }).checked).toBe(
			true
		);
		await user.click(await form.findByRole('button', { name: 'Make plan' }));
		await waitFor(() => {
			expect(created()).toMatchObject([{ rows: { type: 'Keys', keys: ['a.jpg'] } }]);
		});
	});

	it('plans what the filters show', async () => {
		const { user, button, created } = await compared();
		const filters = within(screen.getByRole('group', { name: 'Filters' }));
		await user.click(filters.getByRole('button', { name: 'Different' }));
		await user.click(button);
		const form = within(await dialog());
		await user.click(form.getByRole('radio', { name: 'Only what the filters show' }));
		await user.click(form.getByRole('checkbox', { name: 'Copy permissions too' }));
		await user.click(await form.findByRole('button', { name: 'Make plan' }));
		await waitFor(() => {
			expect(created()).toMatchObject([
				{
					rows: { type: 'Matching', filter: { categories: ['different'] } },
					permissions: true
				}
			]);
		});
	});

	it('offers only folders as backups and leaves the choice open for several', async () => {
		const { user, button, created } = await compared([
			location('Laptop'),
			location('USB'),
			location('Old', { kind: 'Imported' })
		]);
		await user.click(button);
		const form = within(await dialog());
		const old = await form.findByRole<HTMLInputElement>('checkbox', { name: 'Old' });
		expect(old.disabled).toBe(true);
		const make = form.getByRole<HTMLButtonElement>('button', { name: 'Make plan' });
		expect(make.disabled).toBe(true);
		await user.click(form.getByRole('checkbox', { name: 'USB' }));
		await user.click(make);
		await waitFor(() => {
			expect(created()).toMatchObject([{ roles: ['Source', 'Backup', 'CompareOnly'] }]);
		});
	});

	it('says how many files were not verified after a cancel', async () => {
		const { user, button } = await compared(undefined, 'Cancelled');
		await user.click(button);
		expect(
			await screen.findByText('812 files were not verified. They will be listed as problems.')
		).toBeTruthy();
	});

	it('says when there is nothing to do', async () => {
		const { user, button, backend, navigate } = await compared();
		backend.seed.createdPlan = new ApiError('NothingToDo', 'the backups already match');
		await user.click(button);
		await user.click(await screen.findByRole('button', { name: 'Make plan' }));
		expect(
			await screen.findByText('These rows already match; there is nothing to do.')
		).toBeTruthy();
		expect(navigate).not.toHaveBeenCalled();
	});
});
