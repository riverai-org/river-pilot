import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ActivityTiming, requestTiming } from '../src/ActivityTiming';
import { localTimestamp, Timestamp } from '../src/Timestamp';
import { WorkContent, workTimeline } from '../src/WorkBlock';
import type { Item } from '../src/types';

const at = (seconds: number) => new Date(seconds * 1000).toISOString();
const item = (
  id: string,
  kind: Item['kind'],
  seconds?: number,
  patch: Partial<Item> = {},
): Item => ({
  id,
  threadId: 'thread',
  kind,
  state: 'complete',
  text: '',
  at: seconds === undefined ? undefined : at(seconds),
  ...patch,
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllEnvs();
});

describe('activity time markers', () => {
  it('marks each new minute of work without splitting grouped tools', () => {
    const items = [
      item('thought', 'reasoning', 10),
      item('read-a', 'tool', 20, { tool: { name: 'read_file', arguments: { path: 'a' } } }),
      item('read-b', 'tool', 65, { tool: { name: 'read_file', arguments: { path: 'b' } } }),
      item('edit', 'tool', 70, { tool: { name: 'edit_file', arguments: {} } }),
      item('next-thought', 'reasoning', 75),
      item('command', 'tool', 181, { tool: { name: 'bash', arguments: {} } }),
    ];
    const timeline = workTimeline(items);
    expect(timeline.map(({ at }) => at)).toEqual([at(10), undefined, at(70), undefined, at(181)]);
    expect(timeline.map(({ entry }) => entry.kind)).toEqual([
      'thoughts',
      'exploration',
      'edits',
      'thoughts',
      'tool',
    ]);
    const html = renderToStaticMarkup(
      createElement(WorkContent, {
        run: { kind: 'work', id: 'work', items, continuing: true, compactionsBefore: 0 },
      }),
    );
    expect(html).toContain(`title="${localTimestamp(at(10))}"`);
    expect([...html.matchAll(/<time dateTime="([^"]+)"/g)].map((match) => match[1])).toEqual([
      at(10),
      at(70),
      at(181),
    ]);
  });

  it('skips missing, invalid, and out-of-order times without suppressing the next marker', () => {
    const timeline = workTimeline([
      item('untimed', 'reasoning'),
      item('invalid', 'tool', undefined, { at: 'invalid' }),
      item('first', 'reasoning', 125),
      item('late', 'tool', 60),
      item('next', 'reasoning', 180),
    ]);
    expect(timeline.map(({ at }) => at)).toEqual([
      undefined,
      undefined,
      at(125),
      undefined,
      at(180),
    ]);
    expect(workTimeline([item('untimed', 'reasoning'), item('timed', 'reasoning', 60)])[0].at).toBe(
      at(60),
    );
  });

  it.each(['UTC', 'America/Los_Angeles', 'Asia/Tokyo'])(
    'uses the local minute clock in %s and preserves exact hover times',
    (zone) => {
      vi.stubEnv('TZ', zone);
      const value = '2026-09-30T03:42:37.000Z';
      const clock = new Date(value).toLocaleTimeString(undefined, {
        hour: 'numeric',
        minute: '2-digit',
      });
      expect(localTimestamp(value, 'time')).toBe(clock);
      const html = renderToStaticMarkup(createElement(Timestamp, { at: value, format: 'time' }));
      expect(html).toContain(`>${clock}</time>`);
      expect(html).toContain(`dateTime="${value}"`);
      expect(html).toContain(`title="${localTimestamp(value)}"`);
    },
  );

  it('marks midnight rather than comparing clock labels alone', () => {
    expect(
      workTimeline([item('before', 'reasoning', 86399), item('after', 'tool', 86401)]).map(
        ({ at }) => at,
      ),
    ).toEqual([at(86399), at(86401)]);
  });
});

describe('request timing', () => {
  it('includes gaps and overlapping work across assistant messages, but not older requests', () => {
    const items = [
      item('old', 'user', 0),
      item('request', 'user', 100),
      item('thought', 'reasoning', 110, { doneAt: at(200) }),
      item('tool', 'tool', 120, { doneAt: at(500) }),
      item('update', 'assistant', 300, { text: 'Progress' }),
      item('next-tool', 'tool', 310, { doneAt: at(350) }),
    ];
    expect(requestTiming(items)).toEqual({ startedAt: at(100), lastStepAt: at(500) });
    vi.useFakeTimers();
    vi.setSystemTime(1600 * 1000);
    const html = renderToStaticMarkup(createElement(ActivityTiming, { items }));
    expect(html).toContain('Elapsed 25m</span></div>');
    expect(html.indexOf('<time')).toBeLessThan(html.indexOf('Elapsed 25m'));
    expect(html).toContain(`dateTime="${at(500)}"`);
  });

  it('leads with the running tools, so they come and go without moving the timing', () => {
    const items = [item('request', 'user', 100), item('tool', 'tool', 120)];
    vi.useFakeTimers();
    vi.setSystemTime(1600 * 1000);
    const chip = createElement('button', { className: 'running-count' });
    const html = renderToStaticMarkup(createElement(ActivityTiming, { items }, chip));
    // The line ends at the box's right edge: what follows the chip is what stays put.
    expect(html).toContain('Elapsed 25m</span></div>');
    expect(html.indexOf('running-count')).toBeGreaterThan(-1);
    expect(html.indexOf('running-count')).toBeLessThan(html.indexOf('<time'));
  });

  it("shows the host's silence instead of elapsed time while it does not answer", () => {
    const items = [item('request', 'user', 100), item('tool', 'tool', 120)];
    vi.useFakeTimers();
    vi.setSystemTime(1600 * 1000);
    const html = renderToStaticMarkup(
      createElement(ActivityTiming, { items, silent: 'vm not responding for 20 s' }),
    );
    expect(html).toContain('vm not responding for 20 s');
    expect(html).not.toContain('Elapsed');
  });

  it('shows no elapsed time while the model waits only on background tool calls', () => {
    const items = [item('request', 'user', 100), item('watch', 'tool', 110)];
    vi.useFakeTimers();
    vi.setSystemTime(40_000 * 1000);
    const html = renderToStaticMarkup(
      createElement(ActivityTiming, { items, waitingOnTools: true }),
    );
    expect(html).toContain(`dateTime="${at(110)}"`);
    expect(html).not.toContain('Elapsed');
  });

  it('does not restart on question answers or peer messages', () => {
    expect(
      requestTiming([
        item('request', 'user', 10),
        item('answer', 'user', 100, { answerTo: 'question' }),
        item('peer', 'user', 200, { from: 'another-thread' }),
      ]),
    ).toEqual({ startedAt: at(10), lastStepAt: at(200) });
  });

  it('starts a new clock for a new request and restores timing from saved items', () => {
    const items = [
      item('old', 'user', 10),
      item('new', 'user', 100),
      item('thought', 'reasoning', 110),
    ];
    expect(requestTiming(JSON.parse(JSON.stringify(items)))).toEqual({
      startedAt: at(100),
      lastStepAt: at(110),
    });
  });

  it('handles delegated work and untimed imports without inventing timestamps', () => {
    expect(requestTiming([item('delegated', 'user', 20, { from: 'parent' })])).toEqual({
      startedAt: at(20),
      lastStepAt: at(20),
    });
    for (const items of [
      [],
      [item('imported', 'user')],
      [item('invalid', 'user', undefined, { at: 'invalid' })],
    ]) {
      expect(requestTiming(items)).toBeUndefined();
      expect(renderToStaticMarkup(createElement(ActivityTiming, { items }))).toBe('');
    }
    expect(requestTiming([item('valid', 'user', 0), item('new-untimed', 'user')])).toBeUndefined();
  });
});
