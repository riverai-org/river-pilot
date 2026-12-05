type Format = 'full' | 'date' | 'time' | 'datetime';

/**
 * The `time` format. Building a formatter for each time costs more than the
 * rest of a history row, so one formatter serves them all. It is pinned to
 * UTC and given the local hour and minute, so it shows the local clock in
 * whatever zone the machine is in now, not the zone it was built in.
 */
let clock: Intl.DateTimeFormat | undefined;
const clockTime = (date: Date) =>
  (clock ??= new Intl.DateTimeFormat(undefined, {
    hour: 'numeric',
    minute: '2-digit',
    timeZone: 'UTC',
  })).format(Date.UTC(2000, 0, 1, date.getHours(), date.getMinutes()));

export function localTimestamp(at?: string, format: Format = 'full'): string | undefined {
  if (!at) return undefined;
  const date = new Date(at);
  if (!Number.isFinite(date.getTime())) return undefined;
  if (format === 'time') return clockTime(date);
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(yesterday.getDate() - 1);
  const day =
    date.toDateString() === today.toDateString()
      ? 'Today'
      : date.toDateString() === yesterday.toDateString()
        ? 'Yesterday'
        : undefined;
  if (day) {
    if (format === 'date') return day;
    if (format === 'datetime') return `${day}, ${clockTime(date)}`;
    return `${day}, ${date.toLocaleTimeString()}`;
  }
  if (format === 'date')
    return date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  if (format === 'datetime') {
    const datePart =
      date.getFullYear() === today.getFullYear()
        ? date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
        : date.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
    return `${datePart}, ${clockTime(date)}`;
  }
  return date.toLocaleString();
}

export function Timestamp({ at, format = 'full' }: { at?: string; format?: Format }) {
  const title = localTimestamp(at);
  if (!title || !at) return null;
  return (
    <time dateTime={new Date(at).toISOString()} title={title}>
      {format === 'full' ? title : localTimestamp(at, format)}
    </time>
  );
}
