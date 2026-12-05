import { afterEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { ThreadIndicator } from '../src/ThreadIndicator';
import { localDateTime, sleepDeadline, sleepLabel, sleepPreset } from '../src/threadSleep';

const timezone = process.env.TZ;
afterEach(() => {
  if (timezone === undefined) delete process.env.TZ;
  else process.env.TZ = timezone;
  vi.unstubAllGlobals();
});

describe('thread sleep', () => {
  it('keeps tomorrow and next week at local 9 AM across a clock change', () => {
    process.env.TZ = 'America/New_York';
    const now = new Date(2027, 2, 13, 23, 30);
    expect(localDateTime(sleepPreset('tomorrow', now))).toBe('2027-03-14T09:00');
    expect(localDateTime(sleepPreset('week', now))).toBe('2027-03-20T09:00');
    expect(sleepPreset('hour', now).getTime() - now.getTime()).toBe(3600000);
  });

  it('converts the chosen local time to an absolute deadline', () => {
    process.env.TZ = 'Asia/Kolkata';
    expect(sleepDeadline('2027-01-01T09:00', new Date('2026-12-31T00:00:00Z'))).toBe(
      '2027-01-01T03:30:00.000Z',
    );
  });

  it('rejects invalid, past, and nonexistent local times', () => {
    process.env.TZ = 'America/New_York';
    const now = new Date(2027, 2, 1);
    for (const input of ['', 'invalid', '2027-02-30T09:00', '2027-03-14T02:30', '2027-02-28T09:00'])
      expect(() => sleepDeadline(input, now)).toThrow();
  });

  it('rolls tomorrow over the year boundary', () => {
    expect(localDateTime(sleepPreset('tomorrow', new Date(2026, 11, 31, 23, 30)))).toBe(
      '2027-01-01T09:00',
    );
  });

  it('labels a wake time as a formatter built for it in the zone the machine is in now', () => {
    // What the label said when it built a formatter for each call.
    const built = (sleep: { until: string; pending: boolean }) =>
      `${sleep.pending ? 'Sleep after reply' : 'Sleeping'} · ${new Intl.DateTimeFormat(undefined, {
        month: 'short',
        day: 'numeric',
        hour: 'numeric',
        minute: '2-digit',
      }).format(new Date(sleep.until))}`;
    const instants = [
      '2027-01-01T09:00:00Z',
      '2027-01-01T00:05:00Z',
      '2026-12-31T23:59:00Z',
      // Either side of New York's spring and autumn clock changes.
      '2027-03-14T06:59:00Z',
      '2027-03-14T07:00:00Z',
      '2027-11-07T05:30:00Z',
      '2027-11-07T06:30:00Z',
      // Lord Howe moves its clock by half an hour.
      '2027-04-03T14:59:00Z',
      '2027-04-03T15:00:00Z',
      '2027-07-15T12:34:56.789Z',
    ];
    // One formatter serves every zone in turn, so each label is checked in a
    // zone other than the one its formatter was built in.
    for (const zone of ['UTC', 'America/New_York', 'Asia/Kolkata', 'Australia/Lord_Howe', 'UTC']) {
      process.env.TZ = zone;
      for (const until of instants)
        for (const pending of [false, true]) {
          const sleep = { until, reminder: 'Review', pending };
          expect(sleepLabel(sleep), `${zone} ${until}`).toBe(built(sleep));
        }
    }
    expect(() => sleepLabel({ until: 'never', reminder: '', pending: false })).toThrow(RangeError);
  });

  it('builds its wake-time formatter again only when the language changes', () => {
    let built = 0;
    class Counting extends Intl.DateTimeFormat {
      constructor(...args: ConstructorParameters<typeof Intl.DateTimeFormat>) {
        super(...args);
        built++;
      }
    }
    vi.stubGlobal('Intl', Object.create(Intl, { DateTimeFormat: { value: Counting } }));
    const sleep = { until: '2027-01-01T09:00:00Z', reminder: 'Review', pending: false };
    // Languages no earlier test can have cached a formatter for, whatever the machine's.
    vi.stubGlobal('navigator', { language: 'en-x-first' });
    sleepLabel(sleep);
    sleepLabel(sleep);
    expect(built).toBe(1);
    // A language change, as the webview's `languagechange` brings, takes the new default.
    vi.stubGlobal('navigator', { language: 'fr-x-second' });
    sleepLabel(sleep);
    sleepLabel(sleep);
    expect(built).toBe(2);
  });

  it('shows a dashed ring and wake time only after sleep takes effect', () => {
    const sleep = { until: '2027-01-01T09:00:00Z', reminder: 'Review changes', pending: false };
    const sleeping = renderToStaticMarkup(
      createElement(ThreadIndicator, { status: 'idle', unread: false, sleep }),
    );
    expect(sleeping).toContain('thread-indicator sleeping');
    expect(sleeping).toContain(sleepLabel(sleep));
    expect(sleeping).toContain('data-shape="dashed-ring"');
    const pending = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'running',
        unread: false,
        sleep: { ...sleep, pending: true },
      }),
    );
    expect(pending).toContain('thread-indicator running');
    expect(pending).toContain('data-shape="arc"');
    expect(pending).not.toContain('thread-indicator sleeping');
  });
});
