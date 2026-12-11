// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { CommandPalette } from '../src/CommandPalette';
import { buildCommands } from '../src/commands';
import { fileSearch } from '../src/fileSearch';
import { resolve } from '../src/keys';
import { defaultConfig, type Thread } from '../src/types';
import { OPEN_WORKSPACE_DOCUMENT } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

/** The file-search worker, answering only when the test says so. */
class HeldWorker {
  static held: (() => void)[] = [];
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror = null;
  private search = fileSearch([]);
  postMessage(data: { paths?: string[]; query?: string }) {
    if (data.paths) this.search = fileSearch(data.paths);
    const { query } = data;
    if (query !== undefined)
      HeldWorker.held.push(() =>
        this.onmessage?.({ data: { query, results: this.search(query) } }),
      );
  }
  terminate() {
    this.onmessage = null;
  }
}
const answerFiles = () => act(async () => HeldWorker.held.splice(0).forEach((answer) => answer()));

const thread = (id: string, title: string, extra: Partial<Thread> = {}) =>
  ({
    id,
    title,
    cwd: '/work/tidewatch',
    status: 'idle',
    placement: 'active',
    unread: false,
    lastUsedAt: id,
    ...extra,
  }) as Thread;
const open = thread('t1', 'Fix formatDuration rounding');
const threads = [
  open,
  thread('t2', 'Explain the extrema search', { status: 'running' }),
  ...Array.from({ length: 300 }, (_, index) => thread(`n${index}`, `Background job ${index}`)),
];
const files = [
  'README.md',
  ...Array.from({ length: 4000 }, (_, index) => `src/gen/part${index}.js`),
];

const handlers = {
  select: vi.fn(),
  openSettings: vi.fn(),
  refreshThread: vi.fn(),
  refreshAll: vi.fn(),
  stopAll: vi.fn(),
  close: vi.fn(),
};
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

/** Shows the palette over `current`, or over no thread for `null`. */
async function show(current: Thread | null = open) {
  await act(async () => {
    root.render(
      <CommandPalette
        config={defaultConfig}
        threads={threads}
        thread={current ?? undefined}
        split={false}
        needs={0}
        {...handlers}
      />,
    );
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('Worker', HeldWorker);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  Element.prototype.scrollIntoView = vi.fn();
  HeldWorker.held = [];
  vi.mocked(invoke).mockResolvedValue(files);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const input = () => document.querySelector<HTMLInputElement>('.commands input')!;
const options = () => [...document.querySelectorAll<HTMLElement>('.commands [role="option"]')];
const selected = () => document.querySelector<HTMLElement>('.commands [aria-selected="true"]');
const groups = () =>
  [...document.querySelectorAll('.commands [role="group"]')].map(
    (group) => group.querySelector('.commands-heading')!.firstChild!.textContent,
  );
const title = (row: Element | null) => row?.querySelector('.commands-title')?.textContent;

async function type(text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input(), text);
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function press(key: string, init: KeyboardEventInit = {}) {
  await act(async () => {
    input().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...init }));
  });
}

it('opens on suggestions, commands and recent threads, with the input focused', async () => {
  await show();
  expect(document.activeElement).toBe(input());
  expect(groups()).toEqual(['Suggested', 'Commands', 'Threads']);
  expect(title(selected())).toBe('Model picker');
  expect(selected()?.querySelector('kbd')?.textContent).toBe('⌘/');
  // Hundreds of threads, a handful of rows.
  expect(options().length).toBeLessThan(20);
});

it('counts the commands it has', async () => {
  await show();
  const count = buildCommands({
    config: defaultConfig,
    thread: open,
    split: false,
    ...handlers,
  }).length;
  expect(document.querySelector('.commands-count')?.textContent).toBe(`${count} commands`);
});

it('filters on the keystroke, and files arrive when the worker answers', async () => {
  await show();
  await type('rea');
  // Nothing has come back from the worker yet; the rest of the list is already filtered.
  expect(HeldWorker.held.length).toBeGreaterThan(0);
  expect(groups()).toEqual(['Suggested', 'Commands']);
  expect(options().map(title)).toContain('Move thread up');
  expect(options().map(title)).not.toContain('Toggle thread list');
  await answerFiles();
  expect(groups()).toEqual(['Suggested', 'Commands', 'Files']);
  expect(options().map(title)).toContain('README.md');
});

it('keeps the files it has on screen while the next search runs', async () => {
  await show();
  await type('readme');
  await answerFiles();
  expect(options().map(title)).toEqual(['README.md']);
  await type('readme.');
  expect(options().map(title)).toEqual(['README.md']);
});

it('moves with the arrows past what cannot run, and Enter runs the highlighted command', async () => {
  await show(null);
  const seen: unknown[] = [];
  const listener = (event: KeyboardEvent) => {
    const action = resolve(defaultConfig, event)?.action;
    if (action) seen.push(action);
  };
  await type('new thread');
  expect(title(selected())).toBe('New thread');
  await press('ArrowDown');
  expect(title(selected())).toBe('New thread with options');
  await press('ArrowUp');
  await press('ArrowUp');
  expect(title(selected())).toBe('New debug thread on this machine');
  window.addEventListener('keydown', listener);
  try {
    await press('Enter');
  } finally {
    window.removeEventListener('keydown', listener);
  }
  expect(handlers.close).toHaveBeenCalledOnce();
  expect(seen).toEqual(['new_debug_thread']);
});

it('gives the focus back before the command runs, so the command decides where it lands', async () => {
  const before = document.createElement('button');
  const target = document.createElement('button');
  document.body.append(before, target);
  before.focus();
  await show();
  const listener = (event: KeyboardEvent) => {
    if (resolve(defaultConfig, event)?.action === 'focus_composer') target.focus();
  };
  window.addEventListener('keydown', listener);
  try {
    await type('focus composer');
    // The palette leaves the tree as it closes, as it does in the window.
    handlers.close.mockImplementation(() => root.render(null));
    await press('Enter');
    expect(document.activeElement).toBe(target);
  } finally {
    window.removeEventListener('keydown', listener);
    before.remove();
    target.remove();
  }
});

it('does not run a command the window cannot run now', async () => {
  await show(null);
  await type('model picker');
  expect(options().map(title)).toEqual(['Model picker']);
  expect(selected()).toBeNull();
  await press('Enter');
  await act(async () => options()[0].click());
  expect(handlers.close).not.toHaveBeenCalled();
});

it('Tab narrows to the highlighted group, then steps through the others', async () => {
  await show();
  await type('re');
  await answerFiles();
  expect(groups()).toEqual(['Suggested', 'Commands', 'Threads', 'Files', 'Settings']);
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  expect(selected()?.closest('[role="group"]')?.textContent).toContain('Threads');
  await press('Tab');
  expect(groups()).toEqual(['Threads']);
  expect(document.querySelector('.commands-scope')?.textContent).toBe('Threads');
  expect(document.activeElement).toBe(input());
  await press('Tab');
  expect(groups()).toEqual(['Files']);
  await press('Tab', { shiftKey: true });
  await press('Tab', { shiftKey: true });
  expect(groups()).toEqual(['Commands']);
  // Backspace in the empty box widens again.
  await type('');
  await press('Backspace');
  expect(groups()).toEqual(['Suggested', 'Commands', 'Threads']);
});

it('opens the chosen thread', async () => {
  await show();
  await type('extrema');
  expect(options().map(title)).toEqual(['Explain the extrema search']);
  await press('Enter');
  expect(handlers.close).toHaveBeenCalledOnce();
  expect(handlers.select).toHaveBeenCalledExactlyOnceWith('t2');
});

it('opens the chosen file in the open thread, as quick open does', async () => {
  await show();
  const opened: unknown[] = [];
  const listener = (event: Event) => opened.push((event as CustomEvent).detail);
  window.addEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  try {
    await type('readme');
    await answerFiles();
    await act(async () => options()[0].click());
  } finally {
    window.removeEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  }
  expect(vi.mocked(invoke)).toHaveBeenCalledWith(
    'list_workspace_files',
    expect.objectContaining({ cwd: '/work/tidewatch' }),
  );
  expect(opened).toEqual([{ document: 'README.md', threadId: 't1' }]);
  expect(handlers.close).toHaveBeenCalledOnce();
});

it('opens an absolute path to a file on the host, as quick open does', async () => {
  const report = '/srv/data/ada/study/REPORT.md';
  vi.mocked(invoke).mockImplementation(async (command, args) =>
    command === 'classify_path' ? { path: (args as { path: string }).path, kind: 'file' } : files,
  );
  await show();
  const opened: unknown[] = [];
  const listener = (event: Event) => opened.push((event as CustomEvent).detail);
  window.addEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  try {
    await type(report);
    await answerFiles();
    await act(async () => new Promise((resolve) => setTimeout(resolve, 200)));
    expect(groups()).toContain('Files');
    const row = options().find((option) => title(option) === report)!;
    await act(async () => row.click());
  } finally {
    window.removeEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  }
  expect(opened).toEqual([{ document: report, threadId: 't1' }]);
});

it('lists no files without an open thread', async () => {
  await show(null);
  await type('readme');
  expect(vi.mocked(invoke)).not.toHaveBeenCalled();
  const scope = () => document.querySelector('.commands-scope')?.textContent;
  const visited = [scope()];
  for (let step = 0; step < 4; step += 1) {
    await press('Tab');
    visited.push(scope());
  }
  expect(visited).toEqual(['All', 'Commands', 'Threads', 'Settings', 'All']);
});

it('finds moved settings by the names they had before', async () => {
  await show();
  for (const [query, name, page] of [
    ['hosts', 'Hosts', 'Settings'],
    ['phones', 'Phones', 'Settings'],
    ['connections', 'Hosts', 'Settings'],
    ['connections', 'Phones', 'Settings'],
    ['providers', 'Providers', 'Providers'],
    ['web search', 'Web search', 'Agent'],
  ]) {
    await type(query);
    const row = options().find((option) => title(option) === name);
    expect(row, query).toBeDefined();
    expect(row!.textContent).toContain(page);
  }
});

it('opens Settings on the chosen group', async () => {
  await show();
  await type('phones');
  expect(options().map(title)).toEqual(['Phones']);
  await press('Enter');
  expect(handlers.openSettings).toHaveBeenCalledExactlyOnceWith({
    page: 'phones',
  });
});

it('Escape closes it before anything open beneath', async () => {
  await show();
  const beneath = vi.fn();
  window.addEventListener('keydown', beneath);
  try {
    await press('Escape', { cancelable: true });
  } finally {
    window.removeEventListener('keydown', beneath);
  }
  expect(handlers.close).toHaveBeenCalledOnce();
  expect(beneath.mock.calls[0][0].defaultPrevented).toBe(true);
});

it('says so when the files cannot be listed', async () => {
  vi.mocked(invoke).mockRejectedValue(new Error('host unreachable'));
  await show();
  await press('Tab');
  await press('Tab');
  await press('Tab');
  expect(groups()).toEqual(['Files']);
  expect(document.querySelector('.commands [role="status"]')?.textContent).toContain(
    'host unreachable',
  );
});
