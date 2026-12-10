import type { Thread } from './types';

export function sleepPreset(preset: 'hour' | 'tomorrow' | 'week', now = new Date()): Date {
  if (preset === 'hour') return new Date(now.getTime() + 60 * 60 * 1000);
  return new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + (preset === 'week' ? 7 : 1),
    9,
  );
}

export function localDateTime(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

export function sleepDeadline(input: string, now = new Date()): string {
  const date = new Date(input);
  if (!Number.isFinite(date.getTime()) || localDateTime(date) !== input)
    throw new Error(
      'Choose a valid local date and time. That time may not exist during a clock change.',
    );
  if (date <= now) throw new Error('Choose a wake time in the future.');
  return date.toISOString();
}

/**
 * The wake time's format. Building a formatter costs tens of microseconds,
 * more than the rest of a sidebar row, and every sleeping row shows a wake
 * time, so one formatter serves them all until the language changes. As
 * `Timestamp`'s clock, it is pinned to UTC and given the local date and time,
 * so it shows the local clock in whatever zone the machine is in now, not the
 * zone it was built in.
 */
let wakeClock: { language: string; format: Intl.DateTimeFormat } | undefined;

export function formatWakeTime(until: string): string | undefined {
  const date = new Date(until);
  if (!Number.isFinite(date.getTime())) return undefined;
  return formatLocalWakeDate(date);
}

function formatLocalWakeDate(until: Date): string {
  const language = typeof navigator === 'undefined' ? '' : navigator.language;
  if (wakeClock?.language !== language)
    wakeClock = {
      language,
      format: new Intl.DateTimeFormat(undefined, {
        month: 'short',
        day: 'numeric',
        hour: 'numeric',
        minute: '2-digit',
        timeZone: 'UTC',
      }),
    };
  return wakeClock.format.format(
    Date.UTC(
      until.getFullYear(),
      until.getMonth(),
      until.getDate(),
      until.getHours(),
      until.getMinutes(),
    ),
  );
}

export function sleepLabel(sleep: NonNullable<Thread['sleep']>): string {
  const time = formatLocalWakeDate(new Date(sleep.until));
  return `${sleep.pending ? 'Sleep after reply' : 'Sleeping'} · ${time}`;
}
