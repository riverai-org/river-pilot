import type { Parent, Root, RootContent, Text } from 'mdast';
import type { Plugin } from 'unified';

/** A time written with its zone, rendered as `<time class="local-time">` around the written text. */
interface LocalTime extends Parent {
  type: 'localTime';
  children: Text[];
}

declare module 'mdast' {
  interface PhrasingContentMap {
    localTime: LocalTime;
  }
  interface RootContentMap {
    localTime: LocalTime;
  }
}

const DAY = 86_400_000;
const sign = '[+\\-\u2212]';
const zone = `(?:Z|(?:\\s?[AaPp][Mm])?\\s?(?:UTC|GMT)(?:${sign}\\d{1,2}(?::?\\d{2})?)?)`;
/**
 * Times that name their zone: an ISO 8601 date and time with `Z`, a numeric offset, UTC or GMT,
 * and a time of day with `Z`, UTC or GMT (`18:53 UTC`, `6:53 PM GMT+1`). A bare numeric offset
 * needs the date, so the range `10:00-11:00 UTC` is not read as 10:00 at offset -11:00.
 */
const times = new RegExp(
  `(?<![\\p{L}\\p{N}_:.])(?:\\d{4}-\\d{2}-\\d{2}[T ]\\d{2}:\\d{2}(?::\\d{2}(?:[.,]\\d+)?)?(?:${sign}\\d{2}(?::?\\d{2})?|${zone})|\\d{1,2}:\\d{2}(?::\\d{2}(?:[.,]\\d+)?)?${zone})(?![\\p{L}\\p{N}_]|:\\d|${sign}\\d)`,
  'gu',
);
const fields = new RegExp(
  `^(?:(\\d{4})-(\\d{2})-(\\d{2})[T ])?(\\d{1,2}):(\\d{2})(?::(\\d{2})(?:[.,](\\d+))?)?(?:\\s?([AaPp])[Mm])?\\s?(?:Z|UTC|GMT)?(?:(${sign})(\\d{1,2})(?::?(\\d{2}))?)?$`,
  'u',
);

/**
 * The instant a written time names, in milliseconds. A time of day without a date is the
 * occurrence nearest `reference`, so `00:20 UTC` written at 23:50 UTC is the next day.
 */
export function writtenInstant(text: string, reference: number): number | undefined {
  const match = fields.exec(text);
  if (!match) return;
  const [, year, month, day, hourText, minute, second = '0', fraction = '', meridiem, offsetSign] =
    match;
  const [offsetHours, offsetMinutes] = [Number(match[10] ?? 0), Number(match[11] ?? 0)];
  let hour = Number(hourText);
  if (meridiem) {
    if (hour < 1 || hour > 12) return;
    hour = (hour % 12) + (/p/i.test(meridiem) ? 12 : 0);
  }
  if (hour > 23 || Number(minute) > 59 || Number(second) > 59) return;
  if (offsetHours > 14 || offsetMinutes > 59) return;
  const offset = (offsetSign === '+' ? 1 : -1) * (offsetHours * 60 + offsetMinutes) * 60_000;
  const milliseconds = Number(fraction.slice(0, 3).padEnd(3, '0'));
  if (year) {
    const wall = Date.UTC(+year, +month - 1, +day, hour, +minute, +second, milliseconds);
    const date = new Date(wall);
    if (
      date.getUTCFullYear() !== +year ||
      date.getUTCMonth() !== +month - 1 ||
      date.getUTCDate() !== +day
    )
      return;
    return wall - offset;
  }
  const zoned = new Date(reference + offset);
  const sameDay =
    Date.UTC(
      zoned.getUTCFullYear(),
      zoned.getUTCMonth(),
      zoned.getUTCDate(),
      hour,
      +minute,
      +second,
      milliseconds,
    ) - offset;
  return [sameDay - DAY, sameDay + DAY].reduce(
    (nearest, value) =>
      Math.abs(value - reference) < Math.abs(nearest - reference) ? value : nearest,
    sameDay,
  );
}

/**
 * Marks each time that names its zone so hovering it shows the reader's local time. The text is
 * unchanged. The tree depends only on the text, so a cached parse stays valid: the renderer places
 * a time of day by when the text was written (`writtenInstant`).
 */
export const remarkLocalTimes: Plugin<[], Root> = () => walk;

function walk(node: Root | RootContent) {
  if (!('children' in node) || ['link', 'linkReference', 'localTime'].includes(node.type)) return;
  node.children = node.children.flatMap((child) => {
    if (child.type === 'text') return mark(child);
    walk(child);
    return [child];
  }) as typeof node.children;
}

function mark(node: Text): RootContent[] {
  const children: RootContent[] = [];
  let offset = 0;
  for (const match of node.value.matchAll(times)) {
    // Whether a written time is possible does not depend on when it was written.
    if (writtenInstant(match[0], 0) === undefined) continue;
    if (match.index > offset)
      children.push({ type: 'text', value: node.value.slice(offset, match.index) });
    children.push({
      type: 'localTime',
      data: { hName: 'time', hProperties: { className: ['local-time'] } },
      children: [{ type: 'text', value: match[0] }],
    });
    offset = match.index + match[0].length;
  }
  if (!offset) return [node];
  if (offset < node.value.length) children.push({ type: 'text', value: node.value.slice(offset) });
  return children;
}

/** The reader's local date and time for an instant, with its zone, for its tooltip. */
export function localTimeTooltip(instant: number): string {
  const date = new Date(instant);
  return date.toLocaleString(undefined, {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    year: date.getFullYear() === new Date().getFullYear() ? undefined : 'numeric',
    hour: 'numeric',
    minute: '2-digit',
    second: date.getSeconds() ? '2-digit' : undefined,
    timeZoneName: 'short',
  });
}
