import { formatBytes } from '../format';
import type {
	ActionStatus,
	ActionView,
	ChangeKind,
	GroupView,
	LocationStatus,
	NoteView,
	PlanHeaderView,
	PlanStatus,
	Role,
	RunMode
} from '../api/index.ts';

/** How a kind of change is shown. */
export interface KindInfo {
	readonly name: ChangeKind;
	/** Names the group: "New files". */
	readonly label: string;
	/** Names one change in the table: "New". */
	readonly change: string;
	/** Key of the `category.*` tokens it is colored with. */
	readonly token: string;
	/** What ticking the group does, where that is not plain. */
	readonly hint?: string;
}

/** Every kind of change, in the order the review lists them. */
export const KINDS: readonly KindInfo[] = [
	{ name: 'NewFolder', label: 'New folders', change: 'New folder', token: 'renamed' },
	{ name: 'New', label: 'New files', change: 'New', token: 'only-in' },
	{ name: 'Changed', label: 'Changed files', change: 'Changed', token: 'different' },
	{ name: 'Moved', label: 'Moved files', change: 'Moved', token: 'moved' },
	{
		name: 'Extra',
		label: 'Only in the backup',
		change: 'Only in backup',
		token: 'unverified',
		hint: "Ticked files move to the backup's quarantine; nothing is deleted."
	},
	{ name: 'Problem', label: 'Problems', change: 'Problem', token: 'collision' }
];

/** The display information for `name`. */
export function kindInfo(name: ChangeKind): KindInfo {
	const info = KINDS.find((k) => k.name === name);
	if (!info) throw new Error(`unknown kind ${name}`);
	return info;
}

const NOTES: Record<NoteView, string> = {
	BackupNewer: 'Backup is newer',
	BackupEdited: 'Backup was edited',
	KindClash: 'Another kind of file is in the way',
	Collision: 'Several files share this path',
	Unverified: 'Not verified',
	Symlink: 'Links are not copied',
	SeveralMatches: 'Same content at several paths',
	SourceUnread: 'Source could not be read here'
};

/** Why a change needs a look, in words. */
export function noteText(note: NoteView): string {
	return NOTES[note];
}

const PLAN_STATUS: Record<
	PlanStatus,
	{ label: string; tone: 'neutral' | 'accent' | 'warning' | 'success' }
> = {
	Draft: { label: 'Draft', tone: 'accent' },
	Applying: { label: 'Not finished', tone: 'warning' },
	Applied: { label: 'Applied', tone: 'success' },
	Undoing: { label: 'Undo not finished', tone: 'warning' },
	Undone: { label: 'Undone', tone: 'neutral' },
	Discarded: { label: 'Discarded', tone: 'neutral' }
};

/** The badge of a plan's status. */
export function planStatus(status: PlanStatus) {
	return PLAN_STATUS[status];
}

/** What a plan copies, by name: "Laptop → USB, NAS". */
export function planTitle(plan: PlanHeaderView): string {
	const labels = (role: Role) => plan.sides.filter((s) => s.role === role).map((s) => s.label);
	return `${labels('Source').join(', ')} → ${labels('Backup').join(', ')}`;
}

/** Why a location of a plan cannot be used now. */
export function notHereText(status: LocationStatus): string {
	switch (status.type) {
		case 'Moved':
			return `Found at ${status.to}; follow the move on its page`;
		case 'Ambiguous':
			return 'Found at several places; choose one on its page';
		case 'OtherDevice':
			return 'Another drive or folder is at its place';
		case 'Connected':
		case 'Missing':
		case 'DeviceNotAttached':
		case 'NotScannable':
			return 'Not connected';
	}
}

const ACTION_STATUS: Record<ActionStatus, string> = {
	Planned: 'Not done',
	Running: 'Not finished',
	Done: 'Done',
	Skipped: 'Left alone',
	Failed: 'Failed',
	Undone: 'Undone'
};

/** How far a change got, with the reason when it was left alone or failed. */
export function actionStatusText(action: ActionView): string {
	const label = ACTION_STATUS[action.status];
	return action.detail === null ? label : `${label}: ${action.detail}`;
}

/** The path key a typed folder names, or null for all folders. */
export function cleanFolder(text: string): string | null {
	const folder = text.trim().replace(/^\/+|\/+$/g, '');
	return folder === '' ? null : folder;
}

/** How many bytes the ticked changes of `groups` copy. */
export function copiedBytes(groups: readonly GroupView[]): number {
	return groups
		.filter((g) => g.kind === 'New' || g.kind === 'Changed')
		.reduce((sum, g) => sum + g.tickedBytes, 0);
}

/** What applying or undoing does with the ticked changes of `group`: "move 12 files". */
export function runLine(group: GroupView, mode: RunMode): string {
	const n = group.ticked;
	const things = (one: string, many: string) =>
		`${new Intl.NumberFormat('en-US').format(n)} ${n === 1 ? one : many}`;
	const files = things('file', 'files');
	const apply = mode === 'Apply';
	switch (group.kind) {
		case 'NewFolder': {
			const folders = things('folder', 'folders');
			if (apply) return `create ${folders}`;
			return `remove ${folders} if ${n === 1 ? 'it is' : 'they are'} empty`;
		}
		case 'New':
			return apply
				? `copy ${files} (${formatBytes(group.tickedBytes)})`
				: `move ${things('copied file', 'copied files')} to quarantine`;
		case 'Changed':
			return apply ? `replace ${files}` : `put back ${things('old version', 'old versions')}`;
		case 'Moved':
			return apply ? `move ${files}` : `move ${files} back`;
		case 'Extra':
			return apply ? `move ${files} to quarantine` : `put back ${files} from quarantine`;
		case 'Problem':
			return `leave ${files} alone`;
	}
}

/** How much of a group its checkbox stands for is ticked; `none` when it stands for nothing. */
export type GroupTick = 'on' | 'off' | 'mixed' | 'none';

/** The state of a group's checkbox, which stands for the changes that need no look. */
export function groupTick(group: GroupView): GroupTick {
	const plain = group.actions - group.noted;
	if (group.kind === 'Problem' || plain <= 0) return 'none';
	const ticked = group.ticked - group.notedTicked;
	return ticked <= 0 ? 'off' : ticked < plain ? 'mixed' : 'on';
}
