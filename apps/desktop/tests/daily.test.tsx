// @vitest-environment jsdom
import { act as reactAct } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Daily } from '../src/Daily';
import { DailyGutter, anchorItem, placeMoments } from '../src/DailyGutter';
import {
  dayMarkdown,
  indentPlace,
  outdentPlace,
  outlineKey,
  rows,
  shiftDate,
} from '../src/dailyOutline';
import { DailyWriter, OPEN_DAILY, unsavedDaily } from '../src/dailyWriter';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import { act, backend } from '../src/api';
import {
  defaultConfig,
  type DailyBlock,
  type DailyDay,
  type DailyMoment,
  type DailyOp,
  type Item,
  type Thread,
} from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn().mockResolvedValue({ path: '/runs/plots/loss.md', kind: 'file' }),
}));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));

const block = (id: string, patch: Partial<DailyBlock> = {}): DailyBlock => ({
  id,
  date: '2026-10-16',
  position: 1,
  text: id,
  author: 'user',
  createdAt: '2026-10-16T00:00:00Z',
  updatedAt: '2026-10-16T00:00:00Z',
  revision: 1,
  ...patch,
});

const threads = [{ id: 't1', title: 'Loss curves' } as Thread];
const opened = vi.fn();
/** As the workspace pane resolves them: a thread's files from its workspace, yours from the
 * pane thread's. */
const filesOf = (author: string) => {
  const owner = threads.some((thread) => thread.id === author) ? author : 'pane';
  return {
    cwd: owner === 'pane' ? '/pane' : '/runs',
    host: null,
    openDocument: (path: string) => opened(owner, path),
  };
};
const day = (blocks: DailyBlock[], patch: Partial<DailyDay> = {}): DailyDay => ({
  date: '2026-10-16',
  today: '2026-10-16',
  blocks,
  pages: [],
  unread: blocks.filter((item) => item.unread).length,
  unreadDates: blocks.some((item) => item.unread) ? ['2026-10-16'] : [],
  ...patch,
});

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  vi.mocked(act).mockResolvedValue(undefined);
});
afterEach(async () => {
  await reactAct(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const ops = () =>
  vi
    .mocked(act)
    .mock.calls.map(([action]) => (action as { op: DailyOp }).op)
    .filter(Boolean);
const button = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (item) => item.getAttribute('aria-label') === label || item.textContent?.trim() === label,
  )!;
const settle = () => reactAct(async () => {});

async function render(data: DailyDay, select = vi.fn()) {
  vi.mocked(backend).mockResolvedValue(data);
  await reactAct(async () =>
    root.render(
      <Daily threads={threads} warps={[]} filesOf={filesOf} select={select} fail={vi.fn()} />,
    ),
  );
  return select;
}

async function editRow(index: number) {
  const rendered = container.querySelectorAll<HTMLElement>('.daily-rendered')[index];
  await reactAct(async () => rendered.click());
  return container.querySelector<HTMLTextAreaElement>('textarea.daily-text')!;
}

async function press(area: HTMLTextAreaElement, key: string, init: KeyboardEventInit = {}) {
  await reactAct(async () => {
    area.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...init }));
  });
  await settle();
}

function type(area: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  setter.call(area, value);
  area.dispatchEvent(new Event('input', { bubbles: true }));
}

it('orders nested blocks for reading and computes indent and outdent places', () => {
  const blocks = [
    block('a', { position: 1 }),
    block('c', { position: 2 }),
    block('b', { parent: 'a', position: 1 }),
  ];
  expect(rows(blocks).map((row) => [row.block.id, row.depth])).toEqual([
    ['a', 0],
    ['b', 1],
    ['c', 0],
  ]);
  expect(indentPlace(blocks, 'c')).toEqual({ under: 'a', after: 'b' });
  expect(indentPlace(blocks, 'a'), 'the first sibling has nothing to nest under').toBeUndefined();
  expect(outdentPlace(blocks, 'b')).toEqual({ under: undefined, after: 'a' });
  expect(outdentPlace(blocks, 'a')).toBeUndefined();
  expect(dayMarkdown('2026-10-16', [...blocks, block('d', { checked: true, position: 3 })])).toBe(
    '# 2026-10-16\n\n- [ ] a\n  - [ ] b\n- [ ] c\n- [x] d\n',
  );
  expect(shiftDate('2026-10-31', 1)).toBe('2026-11-01');
  expect(shiftDate('2026-03-01', -1)).toBe('2026-02-28');
});

it('maps outline keys from the caret and the block', () => {
  const at = (start: number, length: number, more: { nested?: boolean } = {}) => ({
    start,
    end: start,
    length,
    nested: false,
    ...more,
  });
  const key = (key: string, init: Partial<KeyboardEvent> = {}) =>
    ({
      key,
      shiftKey: false,
      metaKey: false,
      ctrlKey: false,
      altKey: false,
      ...init,
    }) as KeyboardEvent;
  expect(outlineKey(key('Enter'), at(3, 5), defaultConfig)).toBe('split');
  expect(
    outlineKey(key('Enter', { shiftKey: true }), at(3, 5), defaultConfig),
    'Shift+Enter is a line break',
  ).toBeUndefined();
  expect(outlineKey(key('Enter', { metaKey: true }), at(3, 5), defaultConfig)).toBe('toggle');
  expect(outlineKey(key('Tab'), at(0, 5), defaultConfig)).toBe('indent');
  expect(outlineKey(key('Tab', { shiftKey: true }), at(0, 5), defaultConfig)).toBe('outdent');
  expect(outlineKey(key('Backspace'), at(0, 0), defaultConfig)).toBe('remove');
  expect(outlineKey(key('Backspace'), at(0, 4, { nested: true }), defaultConfig)).toBe('outdent');
  expect(
    outlineKey(key('Backspace'), at(2, 4), defaultConfig),
    'ordinary deletion',
  ).toBeUndefined();
  expect(outlineKey(key('ArrowUp'), at(0, 4), defaultConfig)).toBe('previous');
  expect(outlineKey(key('ArrowDown'), at(4, 4), defaultConfig)).toBe('next');
  expect(outlineKey(key('ArrowDown'), at(1, 4), defaultConfig)).toBeUndefined();
  const rebound = {
    ...defaultConfig,
    keybindings: {
      bindings: { daily_toggle: ['mod+d'], daily_indent: ['alt+arrowright'] },
      errors: [],
    },
  };
  expect(outlineKey(key('d', { metaKey: true }), at(0, 4), rebound)).toBe('toggle');
  expect(outlineKey(key('Enter', { metaKey: true }), at(3, 5), rebound)).toBeUndefined();
  expect(outlineKey(key('ArrowRight', { altKey: true }), at(0, 5), rebound)).toBe('indent');
  expect(outlineKey(key('Tab'), at(0, 5), rebound)).toBeUndefined();
});

it('sends writes in order, coalesces typing, and edits at the latest revision', async () => {
  const sent: DailyOp[] = [];
  const gates: (() => void)[] = [];
  const idle = vi.fn();
  const writer = new DailyWriter(
    (op) => {
      sent.push(op);
      return new Promise((resolve) =>
        gates.push(() =>
          resolve(op.op === 'edit' ? { id: op.block, revision: op.revision + 1 } : undefined),
        ),
      );
    },
    vi.fn(),
    idle,
    vi.fn(),
    vi.fn(),
  );
  writer.known([{ id: 'a', revision: 4 }]);
  writer.edit('a', 'r');
  writer.edit('a', 'ru');
  writer.edit('a', 'run');
  expect(writer.busy).toBe(true);
  expect(sent).toEqual([{ op: 'edit', block: 'a', revision: 4, text: 'r' }]);
  gates.shift()!();
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  expect(sent[1]).toEqual({ op: 'edit', block: 'a', revision: 5, text: 'run' });
  gates.shift()!();
  await vi.waitFor(() => expect(idle).toHaveBeenCalledOnce());
  expect(writer.busy).toBe(false);

  // A rejected edit stalls the queue and keeps the user's text for a retry.
  const tried: DailyOp[] = [];
  let reject = true;
  const failed = vi.fn();
  const conflicted = new DailyWriter(
    (op) => {
      tried.push(op);
      if (reject) return Promise.reject(new Error('Revision conflict'));
      return Promise.resolve(op.op === 'edit' ? { id: op.block, revision: op.revision + 1 } : null);
    },
    failed,
    vi.fn(),
    (text) => ({ op: 'insert', date: '2026-10-16', id: 'kept', text }),
    vi.fn(),
  );
  conflicted.known([{ id: 'a', revision: 2 }]);
  conflicted.edit('a', 'mine');
  conflicted.op({ op: 'insert', date: '2026-10-16', id: 'n', text: 'new' });
  await vi.waitFor(() => expect(failed).toHaveBeenCalledOnce());
  expect(conflicted.busy, 'stalled until resumed').toBe(true);
  expect(conflicted.drafts.get('a')).toBe('mine');
  expect([...conflicted.inserts]).toEqual(['n']);
  reject = false;
  conflicted.resume([{ id: 'a', revision: 3 }]);
  await vi.waitFor(() => expect(conflicted.busy).toBe(false));
  expect(tried.slice(1)).toEqual([
    { op: 'edit', block: 'a', revision: 3, text: 'mine' },
    { op: 'insert', date: '2026-10-16', id: 'n', text: 'new' },
  ]);
});

it('keeps text it cannot save as a new item and goes on with later writes', async () => {
  const tried: DailyOp[] = [];
  const failing = new Set(['gone', 'orphan']);
  const failed = vi.fn();
  const unsaved = vi.fn();
  const writer = new DailyWriter(
    (op) => {
      tried.push(op);
      const block = ('block' in op ? op.block : 'id' in op ? op.id : undefined) ?? '';
      return failing.has(block)
        ? Promise.reject(new Error(`No block ${block}`))
        : Promise.resolve(op.op === 'edit' ? { id: op.block, revision: op.revision + 1 } : null);
    },
    failed,
    vi.fn(),
    (text) => ({ op: 'insert', date: '2026-10-16', id: `kept-${text}`, text }),
    unsaved,
  );
  // An agent deleted the block the user is typing in: one retry, then the
  // text moves to a new item instead of retrying forever.
  writer.edit('gone', 'my notes');
  await vi.waitFor(() => expect(failed).toHaveBeenCalledOnce());
  writer.edit('other', 'still saves');
  writer.resume([]);
  await vi.waitFor(() => expect(writer.busy).toBe(false));
  expect(tried.filter((op) => op.op === 'edit' && op.block === 'gone')).toHaveLength(2);
  expect(tried).toContainEqual({ op: 'edit', block: 'other', revision: 1, text: 'still saves' });
  expect(tried.at(-1)).toEqual({
    op: 'insert',
    date: '2026-10-16',
    id: 'kept-my notes',
    text: 'my notes',
  });

  // A new item whose place is gone keeps its latest text the same way.
  writer.op({ op: 'insert', date: '2026-10-16', id: 'orphan', under: 'gone', text: 'draft' });
  writer.edit('orphan', 'draft, longer');
  await vi.waitFor(() => expect(writer.busy).toBe(false));
  expect(tried.filter((op) => op.op === 'edit' && op.block === 'orphan')).toHaveLength(0);
  expect(tried.at(-1)).toMatchObject({ op: 'insert', text: 'draft, longer' });
  expect(unsaved).not.toHaveBeenCalled();

  // When the new item cannot be saved either, the text goes to the user.
  failing.add('lost');
  failing.add('kept-last words');
  writer.op({ op: 'insert', date: '2026-10-16', id: 'lost', under: 'gone', text: 'last words' });
  await vi.waitFor(() => expect(unsaved).toHaveBeenCalledWith('last words'));
  expect(writer.busy).toBe(false);
});

it('recovers a stalled queue on a later read and offers unsaved text back', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  await render(day([block('a', { revision: 1 })]));
  vi.mocked(act).mockRejectedValueOnce(new Error('Revision conflict'));
  vi.mocked(backend).mockRejectedValueOnce(new Error('offline'));
  const area = await editRow(0);
  await reactAct(async () => type(area, 'mine'));
  await vi.waitFor(() => expect(container.textContent).toContain('Could not load Daily'));
  vi.mocked(backend).mockResolvedValue(day([block('a', { revision: 4, text: 'theirs' })]));
  await reactAct(async () => vi.advanceTimersByTime(3000));
  await vi.waitFor(() =>
    expect(ops()).toContainEqual({ op: 'edit', block: 'a', revision: 4, text: 'mine' }),
  );
  expect(container.textContent).not.toContain('Could not load Daily');
  vi.useRealTimers();
});

it('edits the outline with Enter, Tab, Shift+Tab, Cmd+Enter, and Backspace', async () => {
  await render(day([block('first', { position: 1 }), block('second', { position: 2 })]));
  let area = await editRow(1);
  area.setSelectionRange(3, 3);
  await press(area, 'Enter');
  expect(container.querySelectorAll('.daily-row')).toHaveLength(3);
  const insert = ops().find((op) => op.op === 'insert')!;
  expect(insert).toMatchObject({ after: 'second', text: 'ond' });
  expect(insert, 'every item is a checkbox').not.toHaveProperty('checkbox');
  expect(container.querySelectorAll('.daily-row input[type="checkbox"]')).toHaveLength(3);
  expect(ops()).toContainEqual({ op: 'edit', block: 'second', revision: 1, text: 'sec' });

  area = container.querySelector<HTMLTextAreaElement>('textarea.daily-text')!;
  expect(area.value).toBe('ond');
  await press(area, 'Tab');
  expect(ops()).toContainEqual({
    op: 'move',
    block: insert.op === 'insert' && insert.id,
    under: 'second',
    after: undefined,
  });
  expect(
    container.querySelectorAll<HTMLElement>('.daily-row')[2].style.getPropertyValue('--depth'),
  ).toBe('1');
  await press(area, 'Tab', { shiftKey: true });
  expect(
    container.querySelectorAll<HTMLElement>('.daily-row')[2].style.getPropertyValue('--depth'),
  ).toBe('0');

  await press(area, 'Enter', { metaKey: true });
  expect(ops().at(-1)).toMatchObject({ op: 'check', checked: true });
  expect(
    container.querySelectorAll<HTMLInputElement>('.daily-row input[type="checkbox"]')[2].checked,
  ).toBe(true);
  await reactAct(async () => type(area, ''));
  area.setSelectionRange(0, 0);
  await press(area, 'Backspace');
  expect(container.querySelectorAll('.daily-row')).toHaveLength(2);
  expect(ops().at(-1)).toMatchObject({ op: 'delete' });
});

it('links carried items to their days and marks what threads wrote', async () => {
  const select = await render(
    day([
      block('Continue group size scaling study', {
        carriedFrom: { date: '2026-10-15', block: 'old' },
      }),
      block('Run size 64', {
        parent: 'Continue group size scaling study',
        author: 't1',
      }),
    ]),
  );
  const carried = container.querySelector<HTMLButtonElement>('.daily-link')!;
  expect(carried.textContent).toContain('Oct 15');
  expect(container.querySelectorAll('.daily-author')).toHaveLength(1);
  await reactAct(async () => button('Written by Loss curves').click());
  expect(select).toHaveBeenCalledWith('t1');
  await reactAct(async () => carried.click());
  await settle();
  expect(backend).toHaveBeenLastCalledWith('daily', { date: '2026-10-15' });
});

it('marks an earlier day carried and counts unread agent changes until opened', async () => {
  await render(
    day(
      [
        block('reward penalty', { carriedTo: '2026-10-17' }),
        block('Penalize invalid calls', { author: 't1', unread: true, position: 2 }),
      ],
      { today: '2026-10-17' },
    ),
  );
  expect(container.querySelector('.daily-row.carried')?.textContent).toContain('Oct 17');
  expect(button('1 unread on Daily')).toBeDefined();
  expect(button('Today')).toBeDefined();
  await editRow(1);
  expect(ops()).toContainEqual({ op: 'seen', block: 'Penalize invalid calls' });
  expect(container.querySelector('.daily-unread')).toBeNull();
});

it('anchors a pointer to the daily call that made it and places pointers', () => {
  const moment: DailyMoment = {
    id: 'b',
    kind: 'block',
    date: '2026-10-16',
    label: 'Run size 64',
    at: '2026-10-16T00:10:00Z',
    unread: false,
  };
  const item = (id: string, at: string, patch: Partial<Item> = {}) =>
    ({ id, at, kind: 'assistant', text: '', state: 'complete', threadId: 't1', ...patch }) as Item;
  const items = [
    item('ask', '2026-10-16T00:00:00Z', { kind: 'user' }),
    item('call', '2026-10-16T00:09:59Z', {
      kind: 'tool',
      tool: { name: 'daily', arguments: {} },
      doneAt: '2026-10-16T00:10:01Z',
    }),
    item('reply', '2026-10-16T00:20:00Z'),
  ];
  expect(anchorItem(moment, items)).toBe('call');
  expect(anchorItem({ ...moment, at: '2026-10-16T00:30:00Z' }, items)).toBe('reply');
  const moments = ['a', 'b', 'c'].map((id) => ({ ...moment, id }));
  expect(
    placeMoments(
      moments,
      new Map<string, number | undefined>([
        ['a', undefined],
        ['b', 100],
        ['c', 900],
      ]),
      500,
    ),
  ).toEqual([
    { moment: moments[0], edge: 'top' },
    { moment: moments[1], y: 100 },
    { moment: moments[2], edge: 'bottom' },
  ]);
});

it('shows a pointer per Daily item a thread wrote and opens it on Daily', async () => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const moments: DailyMoment[] = [
    { id: 'b', kind: 'block', date: '2026-10-16', label: 'Run size 64', at: 'a', unread: true },
    { id: 'p', kind: 'page', date: '2026-10-16', label: 'Scaling', at: 'b', unread: false },
  ];
  vi.mocked(backend).mockResolvedValue(moments);
  const requests: unknown[] = [];
  const listener = (event: Event) => requests.push((event as CustomEvent).detail);
  window.addEventListener(OPEN_DAILY, listener);
  const scroller = { current: document.createElement('div') };
  try {
    await reactAct(async () =>
      root.render(<DailyGutter thread={threads[0]} items={[]} scroller={scroller} />),
    );
    expect(backend).toHaveBeenCalledWith('daily_moments', { thread: 't1' });
    const pointers = [...container.querySelectorAll<HTMLButtonElement>('.daily-pointer')];
    expect(pointers.map((pointer) => pointer.textContent)).toEqual(['Run size 64', 'Scaling']);
    expect(pointers[0].classList.contains('unread')).toBe(true);
    await reactAct(async () => pointers[0].click());
    await reactAct(async () => pointers[1].click());
    expect(requests).toEqual([
      { date: '2026-10-16', block: 'b' },
      { date: '2026-10-16', page: 'p' },
    ]);
    vi.mocked(backend).mockResolvedValue([]);
    await reactAct(async () =>
      root.render(
        <DailyGutter thread={{ ...threads[0], id: 't2' }} items={[]} scroller={scroller} />,
      ),
    );
    expect(container.querySelector('.daily-gutter')).toBeNull();
  } finally {
    window.removeEventListener(OPEN_DAILY, listener);
  }
});

it('rereads the day when the session with the core comes back', async () => {
  const handlers = new Map<string, () => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event as string, handler as () => void);
    return () => {};
  });
  await render(day([block('a', { text: 'before the outage' })]));
  expect(container.textContent).toContain('before the outage');
  expect(handlers.has('river-pilot-resync')).toBe(true);

  // The daemon rewrote the day while the ssh session was down.
  vi.mocked(backend).mockResolvedValue(day([block('a', { text: 'changed during outage' })]));
  await reactAct(async () => handlers.get('river-pilot-resync')!());
  await settle();
  expect(container.textContent).toContain('changed during outage');
  expect(container.textContent).not.toContain('before the outage');
});

it('retries a Daily load that failed while disconnected once the session returns', async () => {
  const handlers = new Map<string, () => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event as string, handler as () => void);
    return () => {};
  });
  vi.mocked(backend).mockRejectedValueOnce(new Error('Disconnected from vm-ada'));
  await reactAct(async () =>
    root.render(
      <Daily threads={threads} warps={[]} filesOf={filesOf} select={vi.fn()} fail={vi.fn()} />,
    ),
  );
  await settle();
  expect(container.textContent).toContain('Could not load Daily');

  vi.mocked(backend).mockResolvedValue(day([block('a', { text: 'loaded after reconnect' })]));
  await reactAct(async () => handlers.get('river-pilot-resync')!());
  await settle();
  expect(container.textContent).toContain('loaded after reconnect');
  expect(container.textContent).not.toContain('Could not load Daily');
});

it('keeps unsaved text across views until the user retries or discards it', async () => {
  unsavedDaily.add('first draft');
  unsavedDaily.add('second draft');
  await render(day([]));
  expect(container.querySelector('[aria-label="Not saved"]')?.textContent).toContain('first draft');
  await reactAct(async () => root.unmount());
  root = createRoot(container);
  await render(day([]));
  expect(
    container.querySelectorAll('[aria-label="Not saved"] li'),
    'a new view still offers both',
  ).toHaveLength(2);
  expect(JSON.parse(localStorage.getItem('river-pilot-daily-unsaved')!)).toEqual([
    'first draft',
    'second draft',
  ]);
  await reactAct(async () => button('Try again').click());
  expect(ops()).toContainEqual(expect.objectContaining({ op: 'insert', text: 'first draft' }));
  await reactAct(async () => button('Discard').click());
  expect(unsavedDaily.get()).toEqual([]);
  expect(container.querySelector('[aria-label="Not saved"]')).toBeNull();
});

it('lets links inside an item take focus and clicks without opening it for editing', async () => {
  await render(day([block('a', { text: 'See [the run](https://example.com/run)' })]));
  const link = container.querySelector<HTMLAnchorElement>('.daily-rendered a')!;
  expect(link).not.toBeNull();
  await reactAct(async () => link.focus());
  await reactAct(async () => link.click());
  expect(container.querySelector('textarea.daily-text'), 'the link works as a link').toBeNull();
  await reactAct(async () => container.querySelector<HTMLElement>('.daily-rendered')!.focus());
  expect(
    container.querySelector('textarea.daily-text'),
    'the row itself still edits',
  ).not.toBeNull();
});

it("opens a file an item links to from the writing thread's workspace, and yours from the pane's", async () => {
  await render(
    day([
      block('a', { text: 'Curves: [loss](plots/loss.md)', author: 't1' }),
      block('b', { text: 'Mine: [notes](notes/today.md)', position: 2 }),
    ]),
  );
  const [theirs, mine] = container.querySelectorAll<HTMLAnchorElement>('a.file-reference');
  await reactAct(async () => theirs.click());
  expect(invoke).toHaveBeenLastCalledWith('classify_path', { path: 'plots/loss.md', cwd: '/runs' });
  expect(opened).toHaveBeenLastCalledWith('t1', 'plots/loss.md');
  await reactAct(async () => mine.click());
  expect(invoke).toHaveBeenLastCalledWith('classify_path', {
    path: 'notes/today.md',
    cwd: '/pane',
  });
  expect(opened).toHaveBeenLastCalledWith('pane', 'notes/today.md');
  expect(container.querySelector('textarea.daily-text'), 'a link click does not edit').toBeNull();
});

it.each(['America/Los_Angeles', 'UTC'])(
  "marks a zoned time in a plain item on the item's day, whatever changed it later (%s)",
  async (zone) => {
    vi.stubEnv('TZ', zone);
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-10-20T12:00:00Z'));
    try {
      // Checking an item or adding a result moves `updatedAt`; the text still means its day.
      await render(
        day([
          block('a', {
            text: 'Deploy at 18:53 UTC',
            checked: true,
            updatedAt: '2026-10-19T08:00:00Z',
          }),
        ]),
      );
      const time = container.querySelector('.daily-rendered time');
      expect(time?.textContent).toBe('18:53 UTC');
      expect(time?.getAttribute('datetime')).toBe('2026-10-16T18:53:00.000Z');
    } finally {
      vi.useRealTimers();
      vi.unstubAllEnvs();
    }
  },
);
