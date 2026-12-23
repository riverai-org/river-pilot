import { createElement, type ComponentProps } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { setHostsForTest } from '../src/hosts';
import { ThreadIndicator } from '../src/ThreadIndicator';
import { waitingForLabel } from '../src/ThreadWaits';
import type { Status } from '../src/types';

describe('thread indicator', () => {
  it('shows a running thread on a host that stopped answering as not responding, not spinning', () => {
    setHostsForTest({
      self: { id: 'mac', name: 'mac' },
      hosts: [
        {
          id: 'vm',
          name: 'vm',
          state: 'connected',
          quietSince: new Date(Date.now() - 20_000).toISOString(),
        },
      ],
      config: { defaultHost: '', hosts: [] },
    });
    const silent = renderToStaticMarkup(
      createElement(ThreadIndicator, { status: 'running', unread: false, host: 'vm' }),
    );
    expect(silent).toContain('aria-label="vm not responding"');
    expect(silent).toContain('data-indicator="host-silent"');
    expect(silent).not.toContain('data-indicator="spinner"');
    setHostsForTest({
      self: { id: 'mac', name: 'mac' },
      hosts: [{ id: 'vm', name: 'vm', state: 'connected' }],
      config: { defaultHost: '', hosts: [] },
    });
    expect(
      renderToStaticMarkup(
        createElement(ThreadIndicator, { status: 'running', unread: false, host: 'vm' }),
      ),
    ).toContain('data-indicator="spinner"');
  });
  it.each([false, true])(
    'shows undismissed alerts independently of unread=%s and drafts',
    (unread) => {
      const markup = renderToStaticMarkup(
        createElement(ThreadIndicator, { status: 'idle', unread, alerts: 2, draft: 'Later' }),
      );
      expect(markup).toContain(`aria-label="2 undismissed alerts${unread ? ' · Unread' : ''}"`);
      expect(markup).toContain(' alert"');
      expect(markup).not.toContain(' draft"');
    },
  );
  it.each(['running', 'waiting', 'delegating', 'failed', 'disconnected', 'killed'] as const)(
    'preserves %s while alerts remain outstanding',
    (status) => {
      const props = { status, unread: false };
      expect(renderToStaticMarkup(createElement(ThreadIndicator, { ...props, alerts: 1 }))).toBe(
        renderToStaticMarkup(createElement(ThreadIndicator, props)),
      );
    },
  );
  it('shows an armed persistent thread as waiting and a paused one as stopped', () => {
    const sleep = { until: '2099-01-01T00:00:00Z', reminder: 'tick', pending: false, tick: true };
    const armed = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        persistent: { tickSecs: 3600 },
        sleep,
        alerts: 1,
        draft: 'Later',
      }),
    );
    expect(armed).toMatch(/aria-label="Persistent · armed · next tick [^"]+"/);
    expect(armed).toContain(' armed"');
    expect(armed).toContain('data-shape="dashed-ring"');
    expect(armed).toContain('data-indicator="armed"');
    const rearmed = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'disconnected',
        unread: false,
        persistent: { tickSecs: 3600 },
        sleep,
      }),
    );
    expect(rearmed).toMatch(/aria-label="Persistent · armed · next tick [^"]+"/);
    expect(rearmed).toContain('data-indicator="armed"');
    const quotaCooldown = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'failed',
        unread: false,
        persistent: { tickSecs: 3600, failures: 1, retryAfter: sleep.until },
        sleep,
      }),
    );
    expect(quotaCooldown).toMatch(/aria-label="Persistent · quota cooldown · next tick [^"]+"/);
    expect(quotaCooldown).toContain('data-indicator="armed"');
    const paused = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        persistent: { tickSecs: 3600 },
        queuePaused: true,
      }),
    );
    expect(paused).toContain('aria-label="Persistent · paused"');
    expect(paused).toContain('data-shape="square"');
    expect(paused).not.toContain('data-indicator="armed"');
    const reminder = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        persistent: { tickSecs: 3600 },
        sleep: { ...sleep, tick: false },
      }),
    );
    expect(reminder).toContain('class="thread-indicator sleeping"');
    const running = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'running',
        unread: false,
        persistent: { tickSecs: 3600 },
      }),
    );
    expect(running).toContain('thread-spinner-arc');
  });
  it('returns to the idle ring when the last alert is dismissed', () => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, { status: 'idle', unread: false, alerts: 0 }),
    );
    expect(markup).toContain('aria-label="Idle"');
    expect(markup).not.toContain(' alert"');
  });
  it.each(['A prompt to finish later', '还有一个问题'])(
    'shows an idle draft indicator for %s',
    (draft) => {
      const markup = renderToStaticMarkup(
        createElement(ThreadIndicator, { status: 'idle', unread: false, draft }),
      );
      expect(markup).toContain('aria-label="Unsent draft"');
      expect(markup).toContain('class="thread-indicator idle draft"');
    },
  );
  it.each(['', '  \n\t'])('keeps the idle ring for an empty draft', (draft) => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, { status: 'idle', unread: false, draft }),
    );
    expect(markup).toContain('aria-label="Idle"');
    expect(markup).not.toContain('idle draft');
  });
  it.each<ComponentProps<typeof ThreadIndicator>>([
    { status: 'running', unread: false },
    { status: 'waiting', unread: false },
    { status: 'delegating', unread: false },
    { status: 'failed', unread: false },
    { status: 'disconnected', unread: false },
    { status: 'killed', unread: false },
    { status: 'idle', unread: true },
    { status: 'idle', unread: false, parent: 'Owner' },
    { status: 'idle', unread: false, delegatedStatus: 'working' },
    {
      status: 'idle',
      unread: false,
      sleep: { until: '2030-01-01T09:00:00Z', reminder: 'Review', pending: false },
    },
  ])('preserves higher-priority indicators: %j', (props) => {
    const before = renderToStaticMarkup(createElement(ThreadIndicator, props));
    expect(
      renderToStaticMarkup(createElement(ThreadIndicator, { ...props, draft: 'Unsent' })),
    ).toBe(before);
  });
  it.each<ComponentProps<typeof ThreadIndicator>>([
    { status: 'running', unread: true, working: 'Waiting on 2 tools' },
    { status: 'delegating', unread: true, delegatedStatus: 'working' },
    { status: 'idle', unread: true, delegatedStatus: 'ready' },
  ])('shows an unread dot without hiding outstanding work: %j', (props) => {
    const markup = renderToStaticMarkup(createElement(ThreadIndicator, props));
    expect(markup).toContain('thread-unread-dot');
    expect(markup).toMatch(/aria-label="[^"]+ · Unread"/);
    const read = renderToStaticMarkup(createElement(ThreadIndicator, { ...props, unread: false }));
    expect(read).not.toContain('thread-unread-dot');
    if (props.status === 'running') {
      expect(markup).toContain('Waiting on 2 tools · Unread');
      expect(markup).toContain('thread-spinner-arc');
    }
  });
  it('distinguishes waiting on peers from being a subthread', () => {
    const waiting = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'delegating',
        unread: true,
        waitingOn: 'Waiting on Image mirror',
      }),
    );
    expect(waiting).toContain('data-indicator="thread-wait"');
    expect(waiting).toContain('Waiting on Image mirror · Unread');
    expect(waiting).not.toContain('Requested by');
    const child = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        parent: 'Cluster setup',
      }),
    );
    expect(child).not.toContain('data-indicator="thread-wait"');
    expect(child).toContain('Requested by Cluster setup');
    const parent = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        delegatedStatus: 'working',
      }),
    );
    expect(parent).toContain('data-indicator="thread-wait"');
  });
  it.each(['idle', 'running', 'waiting', 'failed', 'disconnected', 'killed'] as const)(
    'uses the same %s glyph for a parent and a child',
    (status) => {
      const render = (parent?: string) =>
        renderToStaticMarkup(
          createElement(ThreadIndicator, {
            status,
            unread: false,
            parent,
          }),
        ).match(/<svg.*<\/svg>/)?.[0];
      expect(render('Owner')).toBe(render());
    },
  );
  it('uses distinct shapes for questions, failures, peer waits, and review waits', () => {
    const states: [ComponentProps<typeof ThreadIndicator>, string][] = [
      [{ status: 'waiting', unread: false }, 'question'],
      [{ status: 'failed', unread: false }, 'failure'],
      [{ status: 'delegating', unread: false }, 'thread-wait'],
      [
        {
          status: 'idle',
          unread: false,
          delegation: 'result_ready',
          parent: 'Owner',
        },
        'review-wait',
      ],
    ];
    const glyphs = states.map(([props, indicator]) => {
      const markup = renderToStaticMarkup(createElement(ThreadIndicator, props));
      expect(markup).toContain(`data-indicator="${indicator}"`);
      return markup.match(/<svg.*<\/svg>/)?.[0];
    });
    expect(new Set(glyphs).size).toBe(states.length);
  });
  it('distinguishes delegated results from independent completion', () => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        parent: 'Editor',
        delegation: 'result_ready',
      }),
    );
    expect(markup).toContain('Requested by Editor · Awaiting parent review');
    expect(markup).not.toContain('aria-label="Idle"');
  });
  it('shows an acknowledged standing child as settled, not awaiting review', () => {
    // Its parent accepted its last delivery without ending the delegation.
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        parent: 'Editor',
        delegation: 'result_ready',
        acknowledged: 'd1',
      }),
    );
    expect(markup).not.toContain('Awaiting parent review');
    expect(markup).not.toContain('data-indicator="review-wait"');
  });
  it('prioritizes blocked descendants over a result awaiting review', () => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        parent: 'Owner',
        delegation: 'result_ready',
        delegatedStatus: 'blocked',
      }),
    );
    expect(markup).toContain('Delegated work needs attention');
    expect(markup).toContain('data-indicator="thread-wait"');
    expect(markup).not.toContain('data-indicator="review-wait"');
  });
  it('distinguishes an open task from idle by shape, not just color', () => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        nudge: { task: 'Open request' },
      }),
    );
    expect(markup).toContain('data-indicator="open-task"');
    expect(markup).toContain('data-shape="dashed-ring"');
  });
  it.each([
    [{}, 'Waiting to merge PR #35880'],
    [{ unread: true }, 'Waiting to merge PR #35880 · Unread'],
    [{ draft: 'Later' }, 'Waiting to merge PR #35880'],
  ])('draws an idle thread that still waits as waiting, not as finished: %j', (patch, label) => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, {
        status: 'idle',
        unread: false,
        waitingOn: 'Waiting to merge PR #35880',
        ...patch,
      }),
    );
    expect(markup).toContain(`aria-label="${label}"`);
    expect(markup).toContain('data-shape="dashed-ring"');
    expect(markup).toContain('data-tone="muted"');
  });
  it('keeps outstanding child work visible when the parent is idle', () => {
    const markup = renderToStaticMarkup(
      createElement(ThreadIndicator, { status: 'idle', unread: false, delegatedStatus: 'working' }),
    );
    expect(markup).toContain('Waiting on delegated work');
    expect(markup).not.toContain('aria-label="Idle"');
  });
  it.each<[Status, boolean, string]>([
    ['idle', false, 'Idle'],
    ['idle', true, 'Unread'],
    ['running', false, 'Working'],
    ['running', true, 'Working · Unread'],
    ['delegating', false, 'Waiting on threads'],
    ['delegating', true, 'Waiting on threads · Unread'],
    ['waiting', false, 'Waiting for input'],
    ['waiting', true, 'Waiting for input · Unread'],
    ['failed', false, 'Failed'],
    ['failed', true, 'Failed · Unread'],
    ['disconnected', false, 'Disconnected'],
    ['disconnected', true, 'Disconnected · Unread'],
    ['killed', false, 'Stopped'],
    ['killed', true, 'Stopped · Unread'],
  ])('renders %s with unread=%s as one accessible indicator', (status, unread, label) => {
    const markup = renderToStaticMarkup(createElement(ThreadIndicator, { status, unread }));
    expect(markup).toContain('role="img"');
    expect(markup).toContain(`aria-label="${label}"`);
    expect(markup).toContain(`title="${label}"`);
    expect(markup).toContain(`class="thread-indicator ${status}${unread ? ' unread' : ''}"`);
    const expectedSvgs = status === 'running' || status === 'idle' ? 2 : 1;
    expect(markup.match(/<svg /g)).toHaveLength(expectedSvgs);
    expect(markup.match(/aria-hidden="true"/g)).toHaveLength(expectedSvgs);
    expect(markup.includes('thread-spinner-arc')).toBe(status === 'running' || status === 'idle');
    if (status === 'idle') {
      expect(markup).toContain('data-indicator="spinner" data-visible="false"');
      expect(markup).toContain('data-indicator="idle" data-visible="true"');
      expect((markup.match(/<circle /g) ?? []).length).toBe(unread ? 3 : 2);
      expect((markup.match(/<path /g) ?? []).length).toBe(0);
      expect(markup).toContain('data-indicator="idle"');
      if (unread) expect(markup).toContain('thread-unread-dot');
    }
  });
});

it('says only that a thread waits when its computer keeps the reason to itself', () => {
  expect(waitingForLabel({ status: 'idle', waitingFor: {} }, {})).toBe('Waiting');
  expect(waitingForLabel({ status: 'idle' }, {})).toBeUndefined();
  expect(waitingForLabel({ status: 'running', waitingFor: {} }, {})).toBeUndefined();
});
