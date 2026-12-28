import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { expectNoAxeViolations } from '../../test/axe';
import { text } from '../../test/snippet';
import { theme } from '../design/theme.svelte';
import ShellWithTable from '../../test/ShellWithTable.svelte';
import type { PlanRuns } from '../plans/runs.svelte';
import type { ScanState } from '../scans/scans.svelte';
import Shell from './Shell.svelte';

afterEach(() => {
	theme?.set('system');
	localStorage.clear();
});

function shell(pathname = '/locations') {
	const navigate = vi.fn();
	render(Shell, { pathname, navigate, children: text('View content') });
	return navigate;
}

describe('Shell', () => {
	it('marks the current section and offers a skip link', async () => {
		shell('/compare');
		expect(screen.getByRole('link', { name: /Compare/ }).getAttribute('aria-current')).toBe('page');
		expect(screen.getByRole('link', { name: /Locations/ }).hasAttribute('aria-current')).toBe(
			false
		);
		const skip = screen.getByRole('link', { name: 'Skip to content' });
		expect(skip.getAttribute('href')).toBe('#main');
		expect(document.getElementById('main')?.textContent).toContain('View content');
		await expectNoAxeViolations(document.body);
	});

	it('navigates with g sequences and Ctrl+digits', async () => {
		const user = userEvent.setup();
		const navigate = shell();
		await user.keyboard('gc');
		await user.keyboard('{Control>}2{/Control}');
		await user.keyboard('gp');
		await user.keyboard('{Control>}4{/Control}');
		expect(navigate.mock.calls).toEqual([['/compare'], ['/scans'], ['/plans'], ['/plans']]);
	});

	it('toggles the sidebar with Ctrl+B', async () => {
		const user = userEvent.setup();
		shell();
		const nav = screen.getByRole('navigation', { name: 'Sections' });
		expect(nav.dataset['collapsed']).toBeUndefined();
		await user.keyboard('{Control>}b{/Control}');
		expect(nav.dataset['collapsed']).toBe('true');
	});

	it('opens the palette with Ctrl+K and runs a command', async () => {
		const user = userEvent.setup();
		shell();
		await user.keyboard('{Control>}k{/Control}');
		const palette = await screen.findByRole('dialog', { name: 'Command palette' });
		const input = within(palette).getByRole('combobox');
		await waitFor(() => {
			expect(document.activeElement).toBe(input);
		});
		await user.type(input, 'theme dark');
		await user.keyboard('{Enter}');
		expect(theme?.preference).toBe('dark');
	});

	it('offers Add location in the palette', async () => {
		const user = userEvent.setup();
		const navigate = shell('/scans');
		await user.keyboard('{Control>}k{/Control}');
		const palette = await screen.findByRole('dialog', { name: 'Command palette' });
		await user.type(within(palette).getByRole('combobox'), 'add location');
		await user.keyboard('{Enter}');
		expect(navigate).toHaveBeenCalledWith('/locations?add');
	});

	it('opens the shortcut help with ?', async () => {
		const user = userEvent.setup();
		shell();
		await user.keyboard('?');
		expect(await screen.findByRole('dialog', { name: 'Keyboard shortcuts' })).toBeTruthy();
	});

	it('keeps section shortcuts working while a table has focus', async () => {
		const user = userEvent.setup();
		const navigate = vi.fn();
		render(ShellWithTable, { navigate });
		const grid = screen.getByRole('grid', { name: 'Files' });
		grid.focus();
		await user.keyboard(' ');
		await user.keyboard('gs');
		await user.keyboard('gl');
		expect(navigate.mock.calls).toEqual([['/scans'], ['/locations']]);
		expect(screen.getByRole('columnheader', { name: 'Name' }).getAttribute('aria-sort')).toBe(
			'none'
		);
		expect(grid.querySelector('[aria-selected="true"]')).not.toBeNull();
		await user.keyboard('?');
		expect(await screen.findByRole('dialog', { name: 'Keyboard shortcuts' })).toBeTruthy();
	});
});

describe('Shell scan status', () => {
	it('shows a running plan, linking to it, beside running scans', () => {
		const plans = {
			running: [{ type: 'Started' as const, plan: 7, mode: 'Apply' as const, actions: 1, bytes: 0 }]
		} as unknown as PlanRuns;
		const props = { pathname: '/', navigate: vi.fn(), children: text('x'), plans };
		const { unmount } = render(Shell, props);
		const link = screen.getByRole('link', { name: 'Applying plan 7' });
		expect(link.getAttribute('href')).toBe('/plans/7');
		expect(screen.queryByText('No scans running')).toBeNull();
		unmount();
		const scans = {
			running: [{ type: 'Started' as const, label: 'Photos', scanId: 1 }]
		} as unknown as ScanState;
		render(Shell, { ...props, scans });
		expect(screen.getByRole('link', { name: 'Applying plan 7' })).toBeTruthy();
		expect(screen.getByRole('link', { name: 'Scanning Photos' })).toBeTruthy();
	});

	it('shows running scans in the status bar, linking to Scans', () => {
		const navigate = vi.fn();
		const scanState = {
			running: [{ type: 'Started' as const, label: 'Photos', scanId: 1 }]
		} as unknown as ScanState;
		render(Shell, { pathname: '/locations', navigate, children: text('x'), scans: scanState });
		const link = screen.getByRole('link', { name: 'Scanning Photos' });
		expect(link.getAttribute('href')).toBe('/scans');
	});

	it('says no scans run without a scan state', () => {
		shell();
		expect(screen.getByRole('link', { name: 'No scans running' })).toBeTruthy();
	});
});
