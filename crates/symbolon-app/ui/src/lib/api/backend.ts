import type {
	ActionFilter,
	ActionView,
	ApiFilter,
	BackupView,
	BrowseChange,
	CompareOpened,
	CompareRequest,
	CompareRowView,
	DeviceView,
	DuplicateSetView,
	DuplicateTotalsView,
	EntryView,
	ExtensionView,
	HashPolicy,
	LocationView,
	NewLocationRequest,
	NewPlanRequest,
	PlanHeaderView,
	PlanLeft,
	PlanUpdate,
	QuarantinedFileView,
	QuarantineResult,
	QuarantineRunView,
	PlanView,
	RecentScanView,
	RowOrder,
	ScanBrief,
	RunMode,
	ScanUpdate,
	SizeBucketView,
	StatsView,
	SummaryView,
	TickRequest,
	TreeNodeView,
	VerifyUpdate,
	WarningView
} from './types';

/**
 * Everything screens ask of Symbolon (ADR-0021 §2). One implementation per transport: Tauri
 * commands now, HTTP later, memory in tests. Every method rejects with an `ApiError`.
 */
export interface Backend {
	readonly system: {
		/** Asks for a folder with the system's picker; undefined when cancelled. */
		pickFolder(): Promise<string | undefined>;
	};
	readonly locations: {
		list(): Promise<LocationView[]>;
		add(request: NewLocationRequest): Promise<LocationView>;
		rename(label: string, newLabel: string): Promise<LocationView>;
		remove(label: string): Promise<void>;
		setHashPolicy(label: string, policy: HashPolicy): Promise<LocationView>;
		/** Points a moved location at its device's new place, or at candidate `choice`. */
		followMove(label: string, choice?: number): Promise<LocationView>;
		stats(label: string): Promise<StatsView>;
	};
	readonly devices: {
		list(): Promise<DeviceView[]>;
	};
	readonly scans: {
		start(label: string, onUpdate: (update: ScanUpdate) => void): Promise<void>;
		/** Follows a scan already running; the latest update arrives at once. */
		attach(label: string, onUpdate: (update: ScanUpdate) => void): Promise<void>;
		/** The latest update of every running scan. */
		running(): Promise<ScanUpdate[]>;
		pause(label: string): Promise<void>;
		resume(label: string): Promise<void>;
		cancel(label: string): Promise<void>;
		recent(offset: number, limit: number): Promise<RecentScanView[]>;
		/** One scan with its location's label; undefined when there is none. */
		get(scanId: number): Promise<RecentScanView | undefined>;
		recentCount(): Promise<number>;
		ofLocation(label: string, offset: number, limit: number): Promise<ScanBrief[]>;
		countOfLocation(label: string): Promise<number>;
		warnings(scanId: number, offset: number, limit: number): Promise<WarningView[]>;
		warningCount(scanId: number): Promise<number>;
	};
	readonly browse: {
		childCount(label: string, parent: string): Promise<number>;
		children(label: string, parent: string, offset: number, limit: number): Promise<EntryView[]>;
		/** Calls `onChange` while scans of `label` write; returns the function that stops it. */
		subscribe(label: string, onChange: (change: BrowseChange) => void): () => void;
	};
	readonly compare: {
		open(request: CompareRequest, onUpdate: (update: VerifyUpdate) => void): Promise<CompareOpened>;
		close(id: number): Promise<void>;
		/** Closes every open comparison; a window that starts again calls it for those it lost. */
		closeAll(): Promise<void>;
		verify(id: number): Promise<void>;
		cancelVerify(id: number): Promise<void>;
		summary(id: number, filter: ApiFilter): Promise<SummaryView>;
		count(id: number, filter: ApiFilter): Promise<number>;
		rows(
			id: number,
			filter: ApiFilter,
			order: RowOrder,
			offset: number,
			limit: number
		): Promise<CompareRowView[]>;
		childCount(id: number, filter: ApiFilter, parent: string): Promise<number>;
		children(
			id: number,
			filter: ApiFilter,
			parent: string,
			offset: number,
			limit: number
		): Promise<TreeNodeView[]>;
		byExtension(id: number, filter: ApiFilter): Promise<ExtensionView[]>;
		sizeHistogram(id: number, filter: ApiFilter): Promise<SizeBucketView[]>;
		duplicates(
			id: number,
			side: number,
			offset: number,
			limit: number
		): Promise<DuplicateSetView[]>;
		duplicateTotals(id: number): Promise<DuplicateTotalsView[]>;
	};
	readonly plans: {
		/** Plans, newest first. */
		list(offset: number, limit: number): Promise<PlanHeaderView[]>;
		count(): Promise<number>;
		get(id: number): Promise<PlanView>;
		/** Where the source and the backups are now; a sleeping drive can take seconds to answer. */
		backups(id: number): Promise<BackupView[]>;
		discard(id: number): Promise<void>;
		actionCount(id: number, filter: ActionFilter): Promise<number>;
		/** Changes matching `filter`, in the order they are applied. */
		actions(id: number, filter: ActionFilter, offset: number, limit: number): Promise<ActionView[]>;
		/** Ticks or unticks changes of a draft; returns how many changed. */
		tick(id: number, request: TickRequest, ticked: boolean): Promise<number>;
		/** Makes a plan from an open comparison and returns its id. */
		create(request: NewPlanRequest): Promise<number>;
		/** What applying or undoing would do now. */
		left(id: number, mode: RunMode): Promise<PlanLeft>;
		/**
		 * Applies a plan, or goes on with one that stopped early, if what is left is still what
		 * `token` named. `confirmed` are the new backups whose folder is right.
		 */
		start(
			id: number,
			token: number,
			confirmed: string[],
			onUpdate: (update: PlanUpdate) => void
		): Promise<void>;
		undo(id: number, confirmed: string[], onUpdate: (update: PlanUpdate) => void): Promise<void>;
		/** Follows a running plan, for a window that returned. */
		attach(id: number, onUpdate: (update: PlanUpdate) => void): Promise<void>;
		/** The latest update of every running plan. */
		running(): Promise<PlanUpdate[]>;
		cancel(id: number): Promise<void>;
		/** Plans that stopped early, newest first, without the running ones. */
		unfinished(): Promise<number[]>;
	};
	/** What plans replaced or removed in a location. Everything here reads the location's drive. */
	readonly quarantine: {
		/** Newest first. */
		runs(label: string): Promise<QuarantineRunView[]>;
		fileCount(label: string, run: string): Promise<number>;
		files(
			label: string,
			run: string,
			offset: number,
			limit: number
		): Promise<QuarantinedFileView[]>;
		/** Moves the files of a run back, unless something is at their place. */
		restore(label: string, run: string): Promise<QuarantineResult>;
		/** Deletes the files of these runs for good. */
		empty(label: string, runs: string[]): Promise<QuarantineResult>;
	};
}
