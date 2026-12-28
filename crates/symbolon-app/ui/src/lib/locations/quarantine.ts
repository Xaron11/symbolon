const NAME = /^(\d{4})(\d\d)(\d\d)-(\d\d)(\d\d)(\d\d)-[0-9a-f]+(-undo)?$/;

/** When a run began, in local time, from its name, which has it in UTC; the name if it has none. */
export function runDate(runId: string): string {
	const parts = NAME.exec(runId);
	if (!parts) return runId;
	const [, year, month, day, hour, minute, second, undo] = parts;
	const iso = `${year ?? ''}-${month ?? ''}-${day ?? ''}T${hour ?? ''}:${minute ?? ''}:${second ?? ''}Z`;
	const date = new Date(iso);
	if (Number.isNaN(date.getTime())) return runId;
	const text = date.toLocaleString('en-US', { dateStyle: 'medium', timeStyle: 'short' });
	return undo ? `${text} (undo)` : text;
}
