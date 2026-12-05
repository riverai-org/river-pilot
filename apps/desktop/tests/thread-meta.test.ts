import { describe, expect, it } from 'vitest';
import { shortAge, threadMeta } from '../src/ThreadMeta';

const now = new Date(2026, 10, 17, 12, 0).getTime();
const at = (minutesAgo: number) => new Date(now - minutesAgo * 60_000).toISOString();
const idle = { status: 'idle', lastUsedAt: at(6) } as const;

describe('sidebar row meta', () => {
  it.each([
    [0, 'now'],
    [6, '6m'],
    [59, '59m'],
    [60, '1h'],
    [23 * 60, '23h'],
    [30 * 60, 'Yesterday'],
  ])('shortens %s minutes ago to %s', (minutes, text) => {
    expect(shortAge(at(minutes), now)).toBe(text);
  });

  it('names the day once it is older than yesterday', () => {
    const old = new Date(2026, 10, 12, 9, 0);
    expect(shortAge(old.toISOString(), now)).toBe(
      old.toLocaleDateString(undefined, { month: 'short', day: 'numeric' }),
    );
  });

  it('says when an idle thread was last used', () => {
    expect(threadMeta(idle, now)).toEqual({ text: '6m' });
  });

  it.each(['waiting', 'failed', 'disconnected', 'killed'] as const)(
    'says nothing for a %s thread, whose shape already says it',
    (status) => {
      expect(threadMeta({ ...idle, status }, now)).toBeUndefined();
    },
  );

  it('says nothing for a delegating thread so the title keeps the row width', () => {
    expect(threadMeta({ ...idle, status: 'delegating' }, now)).toBeUndefined();
    expect(threadMeta({ ...idle, delegation: 'working' }, now)).toEqual({ text: '6m' });
  });

  it('says a finished subthread is finished, not how old it is', () => {
    expect(threadMeta({ ...idle, delegation: 'finished' }, now)?.text).toBe('Finished');
  });

  it('says nothing for a working or sleeping thread', () => {
    expect(threadMeta({ ...idle, status: 'running' }, now)).toBeUndefined();
    const sleep = { until: at(-60), reminder: 'Review', pending: false };
    expect(threadMeta({ ...idle, sleep }, now)).toBeUndefined();
  });
});
