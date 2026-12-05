// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import { ThreadLabel } from '../src/ThreadLabel';
import { ThreadTooltip } from '../src/ThreadTooltip';
import { ThreadIndicator, threadIndicatorState } from '../src/ThreadIndicator';
import type { Thread, ThreadActivity } from '../src/types';

const thread: Thread = {
  id: 'owner',
  title: 'A long thread title that must stay complete in the hover text',
  cwd: '/repo',
  model: 'gpt-6-astra',
  effort: 'high',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'running',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  lastUsedAt: '2026-10-21T01:00:00Z',
};
const edits: ThreadActivity = {
  edits: 3,
  added: 1102,
  removed: 537,
  files: ['a', 'b', 'c', 'd', 'e'],
};

it('renders only the title in the row and moves status, edits, model and last-used to hover', () => {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <>
      <button className="thread-select" aria-describedby={`thread-tooltip-${thread.id}`}>
        <ThreadLabel thread={thread} />
      </button>
      <ThreadTooltip thread={thread} status="Working" edits={edits} />
    </>,
  );
  const button = container.querySelector('button')!;
  expect(button.textContent).toBe(thread.title);
  expect(button.querySelector('small, br, .thread-status, .thread-activity')).toBeNull();
  expect(button.querySelector('.thread-label')?.children).toHaveLength(1);
  expect(button.hasAttribute('title')).toBe(false);
  const tooltip = container.querySelector(`[id="${button.getAttribute('aria-describedby')}"]`)!;
  expect(tooltip.getAttribute('role')).toBe('tooltip');
  expect([...tooltip.children].map((line) => line.textContent)).toEqual([
    thread.title,
    'Working',
    'no warp',
    '+1,102 −537 · 5 files (recorded edits, not a Git diff)',
    'gpt-6-astra · high',
    `Last used ${new Date(thread.lastUsedAt!).toLocaleString()}`,
  ]);
});

it('shows the authority marker, and no hold icon, in a held row; the hold is in the tooltip', () => {
  const delegated = { ...thread, delegate: true, hold: 'Review decision' };
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(<ThreadLabel thread={delegated} />);
  expect(container.querySelector('[aria-label="Acts for you"]')).not.toBeNull();
  expect(
    [...container.querySelectorAll('svg')].map((icon) => icon.getAttribute('aria-label')),
  ).toEqual(['Acts for you']);
  expect(container.querySelector('.thread-held, [aria-label^="Hold"]')).toBeNull();
  expect(container.querySelector('small, br')).toBeNull();
  container.innerHTML = renderToStaticMarkup(<ThreadTooltip thread={delegated} status="Idle" />);
  expect(
    [...container.querySelectorAll('[role="tooltip"] > div')].map((line) => line.textContent),
  ).toEqual(expect.arrayContaining(['Acts for you', 'Hold: Review decision']));
});

it.each([
  [{ alerts: 2 }, '2 undismissed alerts'],
  [{ nudge: { task: 'Pending review' } }, 'Idle with open task · Pending review'],
  [{ draft: 'Draft' }, 'Unsent draft'],
  [{ persistent: { tickSecs: 3600 }, queuePaused: true }, 'Persistent · paused'],
])('keeps the indicator explanation without a second native tooltip: %j', (patch, label) => {
  const props = { status: 'idle' as const, unread: false, ...patch };
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <>
      <ThreadIndicator {...props} nativeTooltip={false} />
      <ThreadTooltip thread={thread} status="idle" indicator={threadIndicatorState(props).label} />
    </>,
  );
  expect(container.querySelector('[title], title')).toBeNull();
  expect(container.querySelector('[role="tooltip"]')?.textContent).toContain(label);
  expect(container.querySelector('[role="img"]')?.getAttribute('aria-label')).toBe(label);
});

it('keeps the full compact-row warp name in the rendered tooltip', () => {
  const warp = {
    id: 'warp',
    name: 'A long warp name that is truncated in a compact row',
    color: 1,
    style: { accent: '#ffaa00' },
  };
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <>
      <ThreadLabel thread={thread} warp={warp} />
      <ThreadTooltip thread={thread} status="idle" warp={warp} />
    </>,
  );
  expect(container.querySelector('[title], title')).toBeNull();
  expect(
    [...container.querySelectorAll('[role="tooltip"] > div')].map((line) => line.textContent),
  ).toContain(`Warp: ${warp.name}`);
  expect(
    container
      .querySelector<HTMLElement>('.thread-tooltip-swatch')
      ?.style.getPropertyValue('--warp'),
  ).toBe(warp.style.accent);
  expect(container.querySelector('.thread-tooltip .thread-indicator')).toBeNull();
});

it('keeps remote, publication and moved-copy details in the tooltip and omits absent metadata', () => {
  expect(
    renderToStaticMarkup(
      <ThreadTooltip thread={{ ...thread, lastUsedAt: undefined }} status="Idle" />,
    ),
  ).not.toMatch(/undefined|Last used|recorded edits/);
  const tooltip = renderToStaticMarkup(
    <ThreadTooltip
      thread={{
        ...thread,
        movedTo: { host: 'peer', name: 'Work Mac', at: '2026-10-21T00:00:00Z' },
      }}
      status="Idle"
    />,
  );
  expect(tooltip).toContain('Moved to Work Mac · Read-only here');
});
