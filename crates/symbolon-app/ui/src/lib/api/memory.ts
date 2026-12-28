import type { Backend } from './backend';
import { ApiError } from './errors';
import type {
	ActionFilter,
	ActionView,
	BackupView,
	BrowseChange,
	CompareRowView,
	DeviceView,
	DuplicateSetView,
	DuplicateTotalsView,
	EntryView,
	ExtensionView,
	LocationView,
	PlanUpdate,
	PlanView,
	QuarantinedFileView,
	QuarantineResult,
	QuarantineRunView,
	RecentScanView,
	ScanUpdate,
	SizeBucketView,
	SummaryView,
	TickRequest,
	TreeNodeView,
	VerifyUpdate,
	WarningView
} from './types';

/** What a comparison opened on a memory backend shows. */
export interface MemoryComparison {
	summary: SummaryView;
	rows: CompareRowView[];
	/** Children by parent key (`''` for the root). */
	tree?: Record<string, TreeNodeView[]>;
	extensions?: ExtensionView[];
	sizes?: SizeBucketView[];
	/** Duplicate groups per side. */
	duplicates?: DuplicateSetView[][];
	duplicateTotals?: DuplicateTotalsView[];
}

/** A stored plan. Its groups are given, and kept in step with the ticks of `actions`. */
export interface MemoryPlan {
	view: PlanView;
	actions: ActionView[];
	/** Where its sides are now; none by default. */
	backups?: BackupView[];
}

/** The data a memory backend serves; tests change it between calls. */
export interface MemorySeed {
	locations?: LocationView[];
	devices?: DeviceView[];
	recentScans?: RecentScanView[];
	/** Warnings by scan id. */
	warnings?: Record<number, WarningView[]>;
	/** Entries by location label, then by parent key (`''` for the root). */
	entries?: Record<string, Record<string, EntryView[]>>;
	comparison?: MemoryComparison;
	/** Newest first. */
	plans?: MemoryPlan[];
	/** What making a plan does: the new id, or an error. */
	createdPlan?: number | ApiError;
	/** Plans that stopped early. */
	unfinishedPlans?: number[];
	/** Location → its quarantine, or why it cannot be read. */
	quarantine?: Record<string, MemoryRun[] | ApiError>;
	/** What the folder picker returns; undefined means cancelled. */
	pickedFolder?: string;
}

/** A run in the quarantine of a location. */
export interface MemoryRun {
	view: QuarantineRunView;
	files: QuarantinedFileView[];
	/** Files that restoring or deleting leaves, with the reason. */
	left?: QuarantineResult['left'];
}

/** A call a memory backend served, recorded for tests. */
export interface BackendCall {
	method: string;
	args: unknown[];
}

/** A {@link Backend} over memory, for tests and the gallery, with ways to play the backend's part. */
export interface MemoryBackend extends Backend {
	readonly seed: MemorySeed;
	readonly calls: readonly BackendCall[];
	/** Sends `update` to whoever follows the scan of `label`; a final update ends the scan. */
	emitScan(label: string, update: ScanUpdate): void;
	/** Sends `update` to the opener of comparison `id`; `ResultsChanged` also updates its totals. */
	emitVerify(id: number, update: VerifyUpdate): void;
	/** Sends an update to everyone following plan `id`; an end stops the run. */
	emitPlan(id: number, update: PlanUpdate): void;
	/** Sends `change` to the browsers of `label`. */
	emitBrowse(label: string, change: BrowseChange): void;
}

const notFound = (what: string) => new ApiError('NotFound', `${what} not found`);

/** A backend serving `seed` from memory. */
export function createMemoryBackend(seed: MemorySeed = {}): MemoryBackend {
	const calls: BackendCall[] = [];
	const record = (method: string, ...args: unknown[]) => {
		calls.push({ method, args });
	};
	const scanListeners = new Map<string, ((update: ScanUpdate) => void)[]>();
	const latest = new Map<string, ScanUpdate>();
	const browsers = new Map<string, Set<(change: BrowseChange) => void>>();
	const open = new Map<number, (update: VerifyUpdate) => void>();
	let nextId = 1;

	const location = (label: string) => {
		const found = (seed.locations ??= []).find((l) => l.label === label);
		if (!found) throw notFound(`location ${label}`);
		return found;
	};
	const comparison = (id: number) => {
		if (!open.has(id) || !seed.comparison) throw notFound(`comparison ${String(id)}`);
		return seed.comparison;
	};
	const plan = (id: number) => {
		const found = seed.plans?.find((p) => p.view.header.id === id);
		if (!found) throw notFound(`plan ${String(id)}`);
		return found;
	};
	const draft = (id: number) => {
		const found = plan(id);
		if (found.view.header.status !== 'Draft')
			throw new ApiError('PlanChanged', `plan ${String(id)} can no longer be changed`);
		return found;
	};
	const planListeners = new Map<number, ((update: PlanUpdate) => void)[]>();
	const latestPlan = new Map<number, PlanUpdate>();
	/** Plan → the token its numbers were last shown with. */
	const shownPlans = new Map<number, number>();
	const run = (id: number, confirmed: string[], onUpdate: (update: PlanUpdate) => void) => {
		const { view, backups = [] } = plan(id);
		const fresh = backups.find((b) => b.state.type === 'FirstTime');
		const label = fresh && view.header.sides[fresh.side]?.label;
		if (label !== undefined && !confirmed.includes(label))
			throw new ApiError('NeedsConfirmation', `${label} is written to for the first time`);
		planListeners.set(id, [onUpdate]);
	};
	const quarantined = (label: string) => {
		const found = seed.quarantine?.[label] ?? [];
		if (found instanceof ApiError) throw found;
		return found;
	};
	const quarantinedRun = (label: string, id: string) => {
		const found = quarantined(label).find((r) => r.view.runId === id);
		if (!found) throw notFound(`run ${id}`);
		if (found.view.unfinishedPlan !== null)
			throw new ApiError(
				'PlanChanged',
				`plan ${String(found.view.unfinishedPlan)} is not finished`
			);
		return found;
	};
	/** Takes the files of `runs` out, except those that stay. */
	const takeOut = (label: string, runs: string[]): QuarantineResult => {
		const chosen = runs.map((id) => quarantinedRun(label, id));
		const left = chosen.flatMap((r) => r.left ?? []);
		if (seed.quarantine)
			seed.quarantine[label] = quarantined(label).filter((r) => !chosen.includes(r) || r.left);
		return {
			files: chosen.reduce((sum, r) => sum + r.view.files, 0) - left.length,
			bytes: chosen.reduce((sum, r) => sum + r.view.bytes, 0),
			left
		};
	};
	const page = <T>(items: readonly T[], offset: number, limit: number) =>
		items.slice(offset, offset + limit);
	const resolve = <T>(work: () => T): Promise<T> => {
		try {
			return Promise.resolve(work());
		} catch (error) {
			return Promise.reject(error instanceof Error ? error : new Error(String(error)));
		}
	};

	const backend: MemoryBackend = {
		seed,
		calls,
		system: {
			pickFolder: () => resolve(() => (record('system.pickFolder'), seed.pickedFolder))
		},
		locations: {
			list: () => resolve(() => (record('locations.list'), [...(seed.locations ?? [])])),
			add: (request) =>
				resolve(() => {
					record('locations.add', request);
					const list = (seed.locations ??= []);
					if (list.some((l) => l.label === request.label)) {
						throw new ApiError(
							'AlreadyExists',
							`a location labelled "${request.label}" already exists`
						);
					}
					const view: LocationView = {
						label: request.label,
						root:
							request.kind.type === 'Folder'
								? request.kind.path
								: `android:${request.kind.serial}:${request.kind.path}`,
						kind: request.kind.type,
						status: { type: 'Connected' },
						hashPolicy: request.hashPolicy,
						hashAlgo: request.hashAlgo ?? 'blake3',
						lastScan: null,
						stats: { files: 0, dirs: 0, symlinks: 0, bytes: 0, verifiedFiles: 0, partialFiles: 0 }
					};
					list.push(view);
					return view;
				}),
			rename: (label, newLabel) =>
				resolve(() => {
					record('locations.rename', label, newLabel);
					const found = location(label);
					found.label = newLabel;
					return found;
				}),
			remove: (label) =>
				resolve(() => {
					record('locations.remove', label);
					location(label);
					if (scanListeners.has(label))
						throw new ApiError('AlreadyScanning', 'Stop the scan first.');
					seed.locations = (seed.locations ?? []).filter((l) => l.label !== label);
				}),
			setHashPolicy: (label, policy) =>
				resolve(() => {
					record('locations.setHashPolicy', label, policy);
					const found = location(label);
					found.hashPolicy = policy;
					return found;
				}),
			followMove: (label, choice) =>
				resolve(() => {
					record('locations.followMove', label, choice);
					const found = location(label);
					found.status = { type: 'Connected' };
					return found;
				}),
			stats: (label) => resolve(() => (record('locations.stats', label), location(label).stats))
		},
		devices: {
			list: () => resolve(() => (record('devices.list'), [...(seed.devices ?? [])]))
		},
		scans: {
			start: (label, onUpdate) =>
				resolve(() => {
					record('scans.start', label);
					location(label);
					if (scanListeners.has(label)) {
						throw new ApiError(
							'AlreadyScanning',
							`location "${label}" is already being scanned or written to`
						);
					}
					scanListeners.set(label, [onUpdate]);
				}),
			attach: (label, onUpdate) =>
				resolve(() => {
					record('scans.attach', label);
					const listeners = scanListeners.get(label);
					if (!listeners) throw notFound(`scan of ${label}`);
					listeners.push(onUpdate);
					const last = latest.get(label);
					if (last) onUpdate(last);
				}),
			running: () =>
				resolve(() => {
					record('scans.running');
					return [...scanListeners.keys()].flatMap((label) => latest.get(label) ?? []);
				}),
			pause: (label) =>
				resolve(() => {
					record('scans.pause', label);
				}),
			resume: (label) =>
				resolve(() => {
					record('scans.resume', label);
				}),
			cancel: (label) =>
				resolve(() => {
					record('scans.cancel', label);
				}),
			recent: (offset, limit) =>
				resolve(
					() => (record('scans.recent', offset, limit), page(seed.recentScans ?? [], offset, limit))
				),
			recentCount: () => resolve(() => (seed.recentScans ?? []).length),
			get: (scanId) =>
				resolve(() => (seed.recentScans ?? []).find((r) => r.scan.scanId === scanId)),
			ofLocation: (label, offset, limit) =>
				resolve(() =>
					page(
						(seed.recentScans ?? []).filter((r) => r.label === label).map((r) => r.scan),
						offset,
						limit
					)
				),
			countOfLocation: (label) =>
				resolve(() => (seed.recentScans ?? []).filter((r) => r.label === label).length),
			warnings: (scanId, offset, limit) =>
				resolve(() => page(seed.warnings?.[scanId] ?? [], offset, limit)),
			warningCount: (scanId) => resolve(() => (seed.warnings?.[scanId] ?? []).length)
		},
		browse: {
			childCount: (label, parent) => resolve(() => (seed.entries?.[label]?.[parent] ?? []).length),
			children: (label, parent, offset, limit) =>
				resolve(() => {
					record('browse.children', label, parent, offset, limit);
					return page(seed.entries?.[label]?.[parent] ?? [], offset, limit);
				}),
			subscribe(label, onChange) {
				record('browse.subscribe', label);
				const set = browsers.get(label) ?? new Set();
				set.add(onChange);
				browsers.set(label, set);
				return () => set.delete(onChange);
			}
		},
		compare: {
			open: (request, onUpdate) =>
				resolve(() => {
					record('compare.open', request);
					if (!seed.comparison) throw new ApiError('InvalidInput', 'nothing to compare');
					const id = nextId++;
					open.set(id, onUpdate);
					return {
						id,
						sides: request.sides.map((side) => ({
							label: side.label,
							subpath: side.subpath ?? null
						})),
						summary: seed.comparison.summary
					};
				}),
			close: (id) =>
				resolve(() => {
					record('compare.close', id);
					if (!open.delete(id)) throw notFound(`comparison ${String(id)}`);
				}),
			closeAll: () =>
				resolve(() => {
					record('compare.closeAll');
					open.clear();
				}),
			verify: (id) => resolve(() => void (record('compare.verify', id), comparison(id))),
			cancelVerify: (id) =>
				resolve(() => void (record('compare.cancelVerify', id), comparison(id))),
			summary: (id) => resolve(() => comparison(id).summary),
			count: (id, filter) =>
				resolve(() => {
					record('compare.count', id, filter);
					return filtered(comparison(id).rows, filter.categories).length;
				}),
			rows: (id, filter, order, offset, limit) =>
				resolve(() => {
					record('compare.rows', id, filter, order, offset, limit);
					const rows = [...filtered(comparison(id).rows, filter.categories)].sort((a, b) =>
						order.by === 'Size' ? (a.size ?? -1) - (b.size ?? -1) : a.key.localeCompare(b.key)
					);
					if (order.desc) rows.reverse();
					return page(rows, offset, limit);
				}),
			childCount: (id, filter, parent) =>
				resolve(
					() => (
						record('compare.childCount', id, filter, parent),
						(comparison(id).tree?.[parent] ?? []).length
					)
				),
			children: (id, filter, parent, offset, limit) =>
				resolve(() => {
					record('compare.children', id, filter, parent, offset, limit);
					return page(comparison(id).tree?.[parent] ?? [], offset, limit);
				}),
			byExtension: (id) => resolve(() => comparison(id).extensions ?? []),
			sizeHistogram: (id) => resolve(() => comparison(id).sizes ?? []),
			duplicates: (id, side, offset, limit) =>
				resolve(() => page(comparison(id).duplicates?.[side] ?? [], offset, limit)),
			duplicateTotals: (id) => resolve(() => comparison(id).duplicateTotals ?? [])
		},
		plans: {
			list: (offset, limit) =>
				resolve(() =>
					page(
						(seed.plans ?? []).map((p) => p.view.header),
						offset,
						limit
					)
				),
			count: () => resolve(() => (seed.plans ?? []).length),
			get: (id) => resolve(() => (record('plans.get', id), structuredClone(plan(id).view))),
			backups: (id) => resolve(() => (record('plans.backups', id), plan(id).backups ?? [])),
			discard: (id) =>
				resolve(() => {
					record('plans.discard', id);
					const found = draft(id);
					found.view.header.status = 'Discarded';
					found.view.groups = [];
					found.actions = [];
				}),
			actionCount: (id, filter) => resolve(() => plan(id).actions.filter(shows(filter)).length),
			actions: (id, filter, offset, limit) =>
				resolve(() => {
					record('plans.actions', id, filter, offset, limit);
					return structuredClone(page(plan(id).actions.filter(shows(filter)), offset, limit));
				}),
			tick: (id, request, ticked) =>
				resolve(() => {
					record('plans.tick', id, request, ticked);
					return tick(draft(id), request, ticked);
				}),
			create: (request) =>
				resolve(() => {
					record('plans.create', request);
					if (seed.createdPlan instanceof ApiError) throw seed.createdPlan;
					return seed.createdPlan ?? 1;
				}),
			left: (id, mode) =>
				resolve(() => {
					record('plans.left', id, mode);
					const token = nextId++;
					shownPlans.set(id, token);
					const groups = plan(id).view.groups.filter((g) => g.ticked > 0);
					return structuredClone({ token, groups });
				}),
			start: (id, token, confirmed, onUpdate) =>
				resolve(() => {
					record('plans.start', id, token, confirmed);
					if (shownPlans.get(id) !== token)
						throw new ApiError('PlanChanged', `plan ${String(id)} changed since it was shown`);
					run(id, confirmed, onUpdate);
				}),
			undo: (id, confirmed, onUpdate) =>
				resolve(() => {
					record('plans.undo', id, confirmed);
					run(id, confirmed, onUpdate);
				}),
			attach: (id, onUpdate) =>
				resolve(() => {
					record('plans.attach', id);
					const listeners = planListeners.get(id);
					if (!listeners) throw notFound(`run of plan ${String(id)}`);
					listeners.push(onUpdate);
					const last = latestPlan.get(id);
					if (last) onUpdate(last);
				}),
			running: () => resolve(() => (record('plans.running'), [...latestPlan.values()])),
			cancel: (id) =>
				resolve(() => {
					record('plans.cancel', id);
				}),
			unfinished: () =>
				resolve(() => (record('plans.unfinished'), [...(seed.unfinishedPlans ?? [])]))
		},
		quarantine: {
			runs: (label) =>
				resolve(() => (record('quarantine.runs', label), quarantined(label).map((r) => r.view))),
			fileCount: (label, run) =>
				resolve(() => quarantined(label).find((r) => r.view.runId === run)?.files.length ?? 0),
			files: (label, run, offset, limit) =>
				resolve(() => {
					record('quarantine.files', label, run, offset, limit);
					const files = quarantined(label).find((r) => r.view.runId === run)?.files ?? [];
					return page(files, offset, limit);
				}),
			restore: (label, run) =>
				resolve(() => (record('quarantine.restore', label, run), takeOut(label, [run]))),
			empty: (label, runs) =>
				resolve(() => (record('quarantine.empty', label, runs), takeOut(label, runs)))
		},
		emitScan(label, update) {
			latest.set(label, update);
			for (const listener of scanListeners.get(label) ?? []) listener(update);
			if (update.type === 'Finished' || update.type === 'Failed') {
				scanListeners.delete(label);
				latest.delete(label);
			}
		},
		emitVerify(id, update) {
			if (update.type === 'ResultsChanged' && seed.comparison) {
				seed.comparison.summary = update.summary;
			}
			open.get(id)?.(update);
		},
		emitPlan(id, update) {
			const listeners = planListeners.get(id) ?? [];
			const ended = update.type === 'Finished' || update.type === 'Failed';
			if (ended) {
				planListeners.delete(id);
				latestPlan.delete(id);
			} else latestPlan.set(id, update);
			for (const listener of listeners) listener(update);
		},
		emitBrowse(label, change) {
			for (const listener of browsers.get(label) ?? []) listener(change);
		}
	};
	return backend;
}

/** Whether `filter` shows an action, as the backend decides it. */
function shows(filter: ActionFilter): (action: ActionView) => boolean {
	const under = filter.under ?? '';
	const beneath = (path: string) => path === under || path.startsWith(`${under}/`);
	return (a) =>
		(filter.kind == null || a.kind === filter.kind) &&
		(filter.side == null || a.side === filter.side) &&
		(filter.noted == null || (a.note !== null) === filter.noted) &&
		(filter.ticked == null || a.ticked === filter.ticked) &&
		(!filter.leftAlone || a.status === 'Skipped' || a.status === 'Failed') &&
		(under === '' || beneath(a.path) || (a.from !== null && beneath(a.from)));
}

function tick(plan: MemoryPlan, request: TickRequest, ticked: boolean): number {
	const chosen =
		request.type === 'Matching'
			? shows(request.filter)
			: (a: ActionView) => request.ids.includes(a.id);
	const changed = plan.actions.filter(
		(a) => a.kind !== 'Problem' && a.ticked !== ticked && chosen(a)
	);
	const by = ticked ? 1 : -1;
	for (const action of changed) {
		action.ticked = ticked;
		const group = plan.view.groups.find((g) => g.kind === action.kind && g.side === action.side);
		if (!group) continue;
		group.ticked += by;
		group.tickedBytes += by * (action.size ?? 0);
		if (action.note !== null) group.notedTicked += by;
	}
	return changed.length;
}

function filtered(rows: readonly CompareRowView[], categories: readonly string[] | undefined) {
	return categories && categories.length > 0
		? rows.filter((row) => categories.includes(row.category))
		: rows;
}
