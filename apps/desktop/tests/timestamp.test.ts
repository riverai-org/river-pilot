import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { localTimestamp, Timestamp } from '../src/Timestamp';

const at = '2026-09-26T00:30:00.000Z';
beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2027-01-15T12:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllEnvs();
});

describe('local timestamps', () => {
  it.each([
    ['UTC', '2026-09-27T12:00:00Z', '2026-09-27T00:15:00Z', 'Today'],
    ['UTC', '2026-09-27T12:00:00Z', '2026-09-26T23:45:00Z', 'Yesterday'],
    ['America/Los_Angeles', '2026-09-27T07:30:00Z', '2026-09-27T06:30:00Z', 'Yesterday'],
    ['Asia/Tokyo', '2026-09-27T00:30:00Z', '2026-09-26T16:00:00Z', 'Today'],
    ['America/Los_Angeles', '2026-03-09T07:30:00Z', '2026-03-08T08:15:00Z', 'Yesterday'],
    ['America/Los_Angeles', '2026-11-02T08:30:00Z', '2026-11-01T07:15:00Z', 'Yesterday'],
  ])('labels local calendar days in %s at %s', (zone, now, value, day) => {
    vi.stubEnv('TZ', zone);
    vi.setSystemTime(new Date(now));
    expect(localTimestamp(value, 'date')).toBe(day);
    expect(localTimestamp(value, 'datetime')).toBe(`${day}, ${localTimestamp(value, 'time')}`);
    expect(localTimestamp(value)).toBe(`${day}, ${new Date(value).toLocaleTimeString()}`);
    expect(renderToStaticMarkup(createElement(Timestamp, { at: value }))).toContain(
      `dateTime="${new Date(value).toISOString()}"`,
    );
  });

  it.each(['2027-01-13T12:00:00Z', '2027-01-16T12:00:00Z'])(
    'leaves every other date unchanged: %s',
    (value) => {
      expect(localTimestamp(value)).toBe(new Date(value).toLocaleString());
      expect(localTimestamp(value, 'date')).toBe(
        new Date(value).toLocaleDateString(undefined, { month: 'short', day: 'numeric' }),
      );
      expect(localTimestamp(value, 'datetime')).toBe(
        `${new Date(value).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })}, ${localTimestamp(value, 'time')}`,
      );
    },
  );

  it('includes the year in datetime format for dates from another calendar year', () => {
    vi.stubEnv('TZ', 'UTC');
    const priorYear = '2026-09-26T14:05:00Z';
    expect(localTimestamp(priorYear, 'datetime')).toBe(
      `${new Date(priorYear).toLocaleDateString(undefined, {
        timeZone: 'UTC',
        month: 'short',
        day: 'numeric',
        year: 'numeric',
      })}, ${localTimestamp(priorYear, 'time')}`,
    );
  });
  it.each(['America/Los_Angeles', 'Asia/Tokyo', 'UTC'])(
    'displays UTC instants in %s, keeping UTC in the datetime attribute',
    (zone) => {
      vi.stubEnv('TZ', zone);
      const expected = new Date(at).toLocaleString(undefined, { timeZone: zone });
      expect(localTimestamp(at)).toBe(expected);
      const markup = renderToStaticMarkup(createElement(Timestamp, { at }));
      expect(markup).toContain(`dateTime="${at}"`);
      expect(markup).toContain(`title="${expected}"`);
      expect(markup).toContain(`>${expected}</time>`);
      expect(localTimestamp(at, 'date')).toBe(
        new Date(at).toLocaleDateString(undefined, {
          timeZone: zone,
          month: 'short',
          day: 'numeric',
        }),
      );
    },
  );

  it('uses the offset at each instant across daylight-saving changes', () => {
    vi.stubEnv('TZ', 'America/Los_Angeles');
    for (const value of [
      '2026-03-08T09:30:00Z',
      '2026-03-08T10:30:00Z',
      '2026-11-01T08:30:00Z',
      '2026-11-01T09:30:00Z',
    ]) {
      expect(localTimestamp(value)).toBe(
        new Date(value).toLocaleString(undefined, { timeZone: 'America/Los_Angeles' }),
      );
    }
  });

  it('does not invent dates for history without a known timestamp', () => {
    for (const value of [undefined, '', 'invalid']) {
      expect(localTimestamp(value)).toBeUndefined();
      expect(renderToStaticMarkup(createElement(Timestamp, { at: value }))).toBe('');
    }
  });
});
