// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { ThreadTitles } from '../src/hooks';
import { StatusStats } from '../src/StatusStats';
import type { ActivityPart, StatusStats as Stats } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/api', () => ({ workflow: vi.fn() }));

const now = Date.parse('2026-10-21T04:00:00Z');
const owner = {
  id: 'owner',
  title: 'Ship status metrics: keyboard and layout',
};
const waiting: ActivityPart = {
  kind: 'thread',
  id: 'waiting',
  title: 'Pick release: staging or production',
  label: 'Pick release',
  status: 'waiting',
  warp: null,
};
const running: ActivityPart = {
  kind: 'thread',
  id: 'running',
  title: 'Compile desktop: check all targets',
  label: 'Compile desktop',
  status: 'running',
  warp: { id: 'release', name: 'Release engineering', color: 3 },
};
type DetailPr = NonNullable<Stats['details']>['prs'][number];
const pr = (number: number, patch: Partial<DetailPr> = {}): DetailPr => ({
  id: `pr-${number}`,
  threadId: owner.id,
  url: `https://github.com/acme/river-pilot/pull/${number}`,
  number,
  title: `Feature ${number}: complete title with more detail`,
  owner,
  green: true,
  state: 'OPEN',
  isDraft: false,
  headRefName: 'feature',
  headRefOid: 'abc',
  baseRefName: 'main',
  reviewDecision: '',
  checks: 'passed',
  mergeable: 'MERGEABLE',
  mergedAt: null,
  error: null,
  lastCheckedAt: new Date(now).toISOString(),
  ...patch,
});
const stats = (): Stats => ({
  threads: { running: 1, waiting: 1, idle: 0, failed: 0 },
  warpsActive: 1,
  prs: { open: 2, green: 1, awaitingApproval: 0 },
  questionsPending: 1,
  workersSpawnedToday: 0,
  prsMergedToday: 0,
  details: {
    prs: [pr(42), pr(43, { green: false, checks: 'failed' })],
    waiting: [waiting],
    running: [running],
  },
});
const openThread = vi.fn();
const fail = vi.fn();
const opened = new Set<HTMLElement>();
let root: Root;
let container: HTMLDivElement;

function toggle(element: HTMLElement, open: boolean) {
  if (opened.has(element) === open) return;
  if (open) opened.add(element);
  else opened.delete(element);
  element.dispatchEvent(
    Object.assign(new Event('toggle'), {
      oldState: open ? 'closed' : 'open',
      newState: open ? 'open' : 'closed',
    }),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  vi.setSystemTime(now);
  vi.clearAllMocks();
  vi.mocked(openUrl).mockResolvedValue(undefined);
  Object.assign(HTMLElement.prototype, {
    showPopover: vi.fn(function (this: HTMLElement) {
      for (const element of opened) {
        if (element !== this) toggle(element, false);
      }
      toggle(this, true);
    }),
    hidePopover: vi.fn(function (this: HTMLElement) {
      toggle(this, false);
    }),
    togglePopover: vi.fn(function (this: HTMLElement) {
      if (opened.has(this)) this.hidePopover();
      else this.showPopover();
      return opened.has(this);
    }),
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  opened.clear();
  for (const method of ['showPopover', 'hidePopover', 'togglePopover'])
    Reflect.deleteProperty(HTMLElement.prototype, method);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const render = async (value = stats()) =>
  act(async () =>
    root.render(
      <ThreadTitles value={{ [owner.id]: 'A current title that must not replace the core title' }}>
        <StatusStats stats={value} openThread={openThread} fail={fail} />
      </ThreadTitles>,
    ),
  );
const trigger = (id: string) =>
  container.querySelector<HTMLButtonElement>(`[data-stat="${id}"] > button`)!;
const popover = (id: string) =>
  document.getElementById(trigger(id).getAttribute('popovertarget')!)!;
const click = async (element: HTMLElement) => act(async () => element.click());
const key = async (element: HTMLElement, value: string) =>
  act(async () => {
    const event = new KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true });
    element.dispatchEvent(event);
    if (
      !event.defaultPrevented &&
      element instanceof HTMLButtonElement &&
      ['Enter', ' '].includes(value)
    )
      element.click();
  });

it('uses core counts and labels without fetching another index', async () => {
  const value = stats();
  value.prs.open = 9;
  value.threads.running = 7;
  await render(value);
  expect(
    [...container.querySelectorAll('.status-stat-value')].map((item) => item.textContent),
  ).toEqual(['9', '1', '1', '7', String(value.threads.idle)]);
  expect(
    [...container.querySelectorAll('.status-stat-label')].map((item) => item.textContent),
  ).toEqual(['Open', 'Green', 'Waiting', 'Running', 'Idle']);
  expect(workflow).not.toHaveBeenCalled();
  expect(container.querySelectorAll('.status-stat-trigger .thread-pr-icon')).toHaveLength(2);
  expect(container.querySelector('.status-stat-trigger .status-dot.waiting')).not.toBeNull();
  expect(container.querySelector('.status-stat-trigger .status-dot.running')).not.toBeNull();
});

it('uses native popovers and permits only one open dropdown', async () => {
  await render();
  expect(popover('prs-open').getAttribute('popover')).toBe('auto');
  expect(trigger('prs-open').getAttribute('aria-haspopup')).toBe('dialog');
  await click(trigger('prs-open'));
  expect(trigger('prs-open').getAttribute('aria-expanded')).toBe('true');
  expect(opened.has(popover('prs-open'))).toBe(true);
  await click(trigger('waiting'));
  expect(trigger('prs-open').getAttribute('aria-expanded')).toBe('false');
  expect(trigger('waiting').getAttribute('aria-expanded')).toBe('true');
  expect(opened.size).toBe(1);
  await click(trigger('waiting'));
  expect(opened.size).toBe(0);
});

it('ellipsizes long PR titles with CSS and shows the full title on hover', async () => {
  const title = `fix(core): ${'keep every word of a long pull request title '.repeat(4).trim()}`;
  const value = stats();
  value.details!.prs = [pr(42, { title })];
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await render(value);
    const text = popover('prs-open').querySelector<HTMLElement>('a .truncated')!;
    expect(text.textContent).toBe(title);
    expect(text.title).toBe(title);
    expect(getComputedStyle(text).textOverflow).toBe('ellipsis');
    expect(getComputedStyle(text).whiteSpace).toBe('nowrap');
    expect(getComputedStyle(text).overflow).toBe('hidden');
  } finally {
    style.remove();
  }
});

it('shows full PR titles including scope prefixes, review glyphs and owner chips', async () => {
  await render();
  const links = popover('prs-open').querySelectorAll<HTMLAnchorElement>('a');
  expect(links).toHaveLength(2);
  expect(links[0].querySelector('strong')?.textContent).toBe('#42');
  expect(links[0].querySelector('.truncated')?.textContent).toBe(pr(42).title);
  expect(links[0].title).toContain(pr(42).title);
  expect(links[0].querySelector('.thread-pr-icon.passed')).not.toBeNull();
  expect(links[1].querySelector('.thread-pr-icon.failed')).not.toBeNull();
  expect(links[1].getAttribute('aria-label')).toContain('Checks failed');
  const owners = popover('prs-open').querySelectorAll<HTMLButtonElement>(
    '[data-link-kind="thread"]',
  );
  expect(owners).toHaveLength(2);
  expect(owners[0].textContent).toBe(`@${owner.title}`);
  expect(owners[0].title).toBe(owner.title);
  expect([...popover('prs-green').querySelectorAll('a')].map((link) => link.href)).toEqual([
    pr(42).url,
  ]);
});

it('keeps draft suffixes and core order in Open PRs and excludes non-green entries from Green PRs', async () => {
  const value = stats();
  value.details!.prs = [
    pr(42),
    pr(44, { green: false, mergeable: 'CONFLICTING' }),
    pr(43, { isDraft: true, green: false }),
  ];
  value.prs.open = 3;
  await render(value);
  const open = [...popover('prs-open').querySelectorAll('a')];
  expect(open.map((link) => link.href)).toEqual(value.details!.prs.map((pr) => pr.url));
  expect(open.at(-1)?.textContent).toContain('(draft)');
  expect([...popover('prs-green').querySelectorAll('a')].map((link) => link.href)).toEqual([
    pr(42).url,
  ]);
  expect(trigger('prs-open').getAttribute('aria-label')).toBe('3 Open PRs');
  expect(trigger('prs-green').getAttribute('aria-label')).toBe('1 Green PRs');
});

it('marks stale PR observations without a client-side fetch', async () => {
  await render();
  await click(trigger('prs-open'));
  await act(async () => vi.advanceTimersByTime(150_000));
  const link = popover('prs-open').querySelector('a')!;
  expect(link.querySelector('.thread-pr-icon.passed.stale')).not.toBeNull();
  expect(link.getAttribute('aria-label')).toContain('Stale');
  expect(workflow).not.toHaveBeenCalled();
});

it('renders Running and Waiting threads as Live history thread chips with full tooltips', async () => {
  await render();
  for (const [stat, thread, indicator] of [
    ['running', running, 'running'],
    ['waiting', waiting, 'waiting'],
  ] as const) {
    const chip = popover(stat).querySelector<HTMLButtonElement>('.status-stat-thread > button')!;
    expect(chip.className).toBe(
      `message-reference status-link status-link-thread${thread.warp ? ' status-warp-cue' : ''}`,
    );
    expect(chip.style.getPropertyValue('--warp')).toBe(thread.warp ? 'var(--warp-3)' : '');
    expect(chip.textContent).toBe(`@${thread.title}`);
    expect(chip.hasAttribute('title')).toBe(false);
    const tooltip = document.getElementById(chip.getAttribute('aria-describedby')!)!;
    expect(tooltip.classList.contains('thread-tooltip')).toBe(true);
    expect(tooltip.querySelector('strong')?.textContent).toBe(thread.title);
    expect(tooltip.querySelector('.thread-indicator')?.classList.contains(indicator)).toBe(true);
    expect(tooltip.querySelector('.thread-tooltip-warp')?.textContent).toBe(
      thread.warp ? `Warp: ${thread.warp.name}` : 'no warp',
    );
  }
});

it('opens PRs in the browser and owner chips in their thread independently', async () => {
  await render();
  await click(trigger('prs-open'));
  await click(popover('prs-open').querySelector('a')!);
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(pr(42).url);
  expect(openThread).not.toHaveBeenCalled();
  expect(opened.size).toBe(0);
  await click(trigger('prs-green'));
  await click(popover('prs-green').querySelector('button')!);
  expect(openThread).toHaveBeenCalledExactlyOnceWith(owner.id);
  expect(openUrl).toHaveBeenCalledTimes(1);
  expect(opened.size).toBe(0);
});

it('reports browser failures through fail', async () => {
  const error = new Error('Browser unavailable');
  vi.mocked(openUrl).mockRejectedValueOnce(error);
  await render();
  await click(trigger('prs-open'));
  await click(popover('prs-open').querySelector('a')!);
  expect(fail).toHaveBeenCalledExactlyOnceWith(error);
});

it.each([
  ['waiting', waiting],
  ['running', running],
])('opens the %s thread list with full titles and full-title tooltips', async (id, thread) => {
  await render();
  await click(trigger(id));
  const buttons = popover(id).querySelectorAll<HTMLButtonElement>('button');
  expect(buttons).toHaveLength(1);
  expect(buttons[0].textContent).toBe(`@${thread.title}`);
  expect(
    document.getElementById(buttons[0].getAttribute('aria-describedby')!)?.querySelector('strong')
      ?.textContent,
  ).toBe(thread.title);
  await click(buttons[0]);
  expect(openThread).toHaveBeenCalledExactlyOnceWith(thread.id);
  expect(opened.size).toBe(0);
});

it.each(['Enter', ' '])(
  'opens from native button activation with %j and restores focus on Escape',
  async (activation) => {
    await render();
    trigger('prs-open').focus();
    await key(trigger('prs-open'), activation);
    expect(opened.has(popover('prs-open'))).toBe(true);
    expect(document.activeElement).toBe(popover('prs-open').querySelector('a'));
    await key(document.activeElement as HTMLElement, 'Escape');
    expect(opened.size).toBe(0);
    expect(document.activeElement).toBe(trigger('prs-open'));
    expect(trigger('prs-open').getAttribute('aria-expanded')).toBe('false');
  },
);

it('moves keyboard focus through PR links and owners, including wrapped edges', async () => {
  await render();
  await key(trigger('prs-open'), 'ArrowDown');
  const targets = [...popover('prs-open').querySelectorAll<HTMLElement>('a, button')];
  expect(document.activeElement).toBe(targets[0]);
  await key(targets[0], 'ArrowDown');
  expect(document.activeElement).toBe(targets[1]);
  await key(targets[1], 'End');
  expect(document.activeElement).toBe(targets.at(-1));
  await key(document.activeElement as HTMLElement, 'ArrowRight');
  expect(document.activeElement).toBe(targets[0]);
  await key(targets[0], 'ArrowUp');
  expect(document.activeElement).toBe(targets.at(-1));
  await key(document.activeElement as HTMLElement, 'Home');
  expect(document.activeElement).toBe(targets[0]);
  await key(targets[0], 'Escape');
  await key(trigger('prs-open'), 'ArrowUp');
  expect(document.activeElement).toBe(targets.at(-1));
});

it('moves through waiting threads and activates the selected thread', async () => {
  const value = stats();
  value.details!.waiting.push({
    kind: 'thread',
    id: 'second',
    label: 'Second decision',
    title: 'Second decision: full title',
  });
  value.threads.waiting = 2;
  await render(value);
  await key(trigger('waiting'), 'ArrowDown');
  const buttons = popover('waiting').querySelectorAll<HTMLButtonElement>('button');
  await key(buttons[0], 'ArrowDown');
  expect(document.activeElement).toBe(buttons[1]);
  await key(buttons[1], 'Enter');
  expect(openThread).toHaveBeenCalledExactlyOnceWith('second');
  expect(opened.size).toBe(0);
});

it('keeps zero totals accessible and shows explicit empty states', async () => {
  const value = stats();
  value.prs = { open: 0, green: 0, awaitingApproval: 0 };
  value.threads = { running: 0, waiting: 0, idle: 0, failed: 0 };
  value.details = { prs: [], waiting: [], running: [] };
  await render(value);
  for (const [id, message] of [
    ['prs-open', 'No open pull requests.'],
    ['prs-green', 'No green pull requests.'],
    ['waiting', 'No waiting threads.'],
    ['running', 'No running threads.'],
  ]) {
    expect(trigger(id).disabled).toBe(false);
    await key(trigger(id), 'Enter');
    expect(popover(id).querySelector('p')?.textContent).toBe(message);
    expect(document.activeElement).toBe(popover(id));
    await key(popover(id), 'ArrowDown');
    await key(popover(id), 'Escape');
    expect(document.activeElement).toBe(trigger(id));
  }
});

it('does not present missing detail payloads as empty results', async () => {
  const value = stats();
  delete value.details;
  await render(value);
  await click(trigger('prs-open'));
  expect(popover('prs-open').querySelector('p')?.textContent).toBe('Details unavailable.');
  expect(popover('prs-open').querySelectorAll('a, button')).toHaveLength(0);
});

it('updates counts and open dropdowns from the next core snapshot', async () => {
  await render();
  await click(trigger('prs-open'));
  const value = stats();
  value.prs.open = 0;
  value.details!.prs = [];
  await render(value);
  expect(trigger('prs-open').getAttribute('aria-expanded')).toBe('true');
  expect(trigger('prs-open').querySelector('.status-stat-value')?.textContent).toBe('0');
  expect(popover('prs-open').querySelectorAll('a')).toHaveLength(0);
  expect(popover('prs-open').textContent).toContain('No open pull requests.');
});
