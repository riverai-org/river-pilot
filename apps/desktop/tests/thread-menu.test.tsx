// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { resolve, send } from '../src/keys';
import {
  nativeThreadMenu,
  runThreadAction,
  THREAD_MENU,
  THREAD_MENU_GROUPS,
  threadMenuGroups,
  ThreadMenus,
  type ThreadMenuHost,
  type ThreadMenuTarget,
} from '../src/threadMenu';
import { defaultConfig, type Thread } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn(async (command: string, args?: unknown): Promise<unknown> => {
    void command;
    void args;
    return null;
  }),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    native.listeners.set(name, handler);
    return () => native.listeners.delete(name);
  }),
}));

function thread(id: string, patch: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: `/work/${id}`,
    model: '',
    effort: '',
    placement: 'active',
    hold: '',
    status: 'idle',
    unread: false,
    warp: null,
    ...patch,
  } as Thread;
}

const home = thread('home');

function host(patch: Partial<ThreadMenuHost> = {}): ThreadMenuHost {
  return {
    config: defaultConfig,
    selected: home,
    activity: false,
    threads: [home],
    lostCreates: new Set(),
    closable: new Set(),
    forking: false,
    waits: () => new AbortController().signal,
    closeMenu: vi.fn(),
    commit: vi.fn(),
    fail: vi.fn(),
    discardCreated: vi.fn(),
    toggleUnread: vi.fn(),
    closeSplitPane: vi.fn(),
    openSideBySide: vi.fn(),
    rename: vi.fn(),
    place: vi.fn(async () => {}),
    finish: vi.fn(async () => {}),
    pickForkHost: vi.fn(async () => {}),
    openLinkedThread: vi.fn(),
    openDocument: vi.fn(),
    sleep: vi.fn(),
    subthreadHistory: vi.fn(),
    moveUnder: vi.fn(async () => {}),
    createWarp: vi.fn(),
    copyReference: vi.fn(async () => {}),
    changeWorkspace: vi.fn(),
    kill: vi.fn(),
    closeThread: vi.fn(),
    retire: vi.fn(async () => {}),
    remove: vi.fn(),
    ...patch,
  };
}

const target = (
  subject: Thread,
  patch: Partial<ThreadMenuHost> = {},
  canDelete = false,
): ThreadMenuTarget => ({ ...host(patch), thread: subject, canDelete });

/** What shows for `subject`: the enabled ids and the disabled ids, each sorted. */
function shown(subject: ThreadMenuTarget) {
  const items = threadMenuGroups(subject).flatMap(({ items }) => items);
  const enabled = (id: string) => {
    const item = items.find((item) => item.id === id)!;
    return 'render' in item || (item.enabled?.(subject) ?? true);
  };
  const ids = items.map((item) => item.id).sort();
  return { enabled: ids.filter(enabled), disabled: ids.filter((id) => !enabled(id)) };
}

const sorted = (ids: string[]) => [...ids].sort();

/** The items every thread showed, enabled, in the menu this list replaced. */
const always = [
  'unread',
  'rename',
  'context_window',
  'fork',
  'instructions',
  'scratchpad',
  'copy_reference',
  'copy_context',
  'copy_worktree',
  'copy_transcript',
  'change_workspace',
];

// Each row is what the inline menu showed for that thread, read from its
// conditions before the items moved into `THREAD_MENU`.
const table: {
  name: string;
  subject: ThreadMenuTarget;
  enabled: string[];
  disabled: string[];
}[] = [
  {
    name: 'an idle active thread that is not on screen',
    subject: target(thread('other')),
    enabled: [
      ...always,
      'side_by_side',
      'delegate',
      'sleep',
      'persist',
      'create_warp',
      'move_backlog',
      'retire',
    ],
    disabled: ['kill'],
  },
  {
    name: 'the thread on screen, running, in a warp, held and published',
    subject: target(
      thread('home', {
        status: 'running',
        warp: 'warp',
        hold: 'waiting on review',
        publication: { name: 'helper' } as Thread['publication'],
      }),
    ),
    enabled: [
      ...always.filter((id) => id !== 'change_workspace'),
      'delegate',
      'persist',
      'kill',
      'move_backlog',
      'clear_hold',
    ],
    disabled: ['change_workspace', 'sleep', 'retire'],
  },
  {
    name: 'a retired thread whose owner can delete it',
    subject: target(thread('old', { placement: 'retired' }), {}, true),
    enabled: [...always, 'create_warp', 'move_active', 'move_backlog', 'delete'],
    disabled: ['kill'],
  },
  {
    name: 'an active running thread whose owner can delete it',
    subject: target(thread('busy', { status: 'running' }), {}, true),
    enabled: [
      ...always.filter((id) => id !== 'change_workspace'),
      'side_by_side',
      'delegate',
      'persist',
      'kill',
      'create_warp',
      'move_backlog',
      'delete',
    ],
    disabled: ['change_workspace', 'sleep', 'retire'],
  },
  {
    name: "an unused thread another host owns, which its replica's daemon calls closable",
    subject: target(thread('remote', { host: 'linked-host', untitled: true }), {
      closable: new Set(['remote']),
    }),
    enabled: [
      ...always,
      'side_by_side',
      'delegate',
      'sleep',
      'persist',
      'create_warp',
      'move_backlog',
      'retire',
    ],
    disabled: ['kill'],
  },
  {
    name: 'a retired thread whose owner cannot delete it',
    subject: target(thread('old', { placement: 'retired' }), {}, false),
    enabled: [...always, 'create_warp', 'move_active', 'move_backlog'],
    disabled: ['kill'],
  },
  {
    name: 'a backlog thread with a reminder and a finished subthread',
    subject: target(
      thread('later', {
        placement: 'backlog',
        reminder: { until: '2026-01-01', text: 'look again' },
      }),
      {
        threads: [home, thread('child', { parent: 'later', delegation: 'finished' })],
      },
    ),
    enabled: [
      ...always,
      'side_by_side',
      'wake',
      'persist',
      'subthread_history',
      'create_warp',
      'move_active',
      'retire',
    ],
    disabled: ['delegate', 'kill'],
  },
  {
    name: 'a subthread whose result is ready',
    subject: target(thread('child', { parent: 'home', delegation: 'result_ready' })),
    enabled: [...always, 'side_by_side', 'sleep', 'persist', 'make_independent', 'mark_finished'],
    disabled: ['delegate', 'kill'],
  },
  {
    name: 'a subthread still delegating',
    subject: target(
      thread('child', { parent: 'home', delegation: 'working', status: 'delegating' }),
    ),
    enabled: [
      ...always.filter((id) => id !== 'change_workspace'),
      'side_by_side',
      'persist',
      'make_independent',
      'kill',
    ],
    disabled: ['delegate', 'change_workspace', 'sleep', 'mark_finished'],
  },
  {
    name: 'a finished subthread',
    subject: target(thread('child', { parent: 'home', delegation: 'finished' })),
    enabled: [...always, 'side_by_side', 'sleep', 'persist', 'make_independent'],
    disabled: ['delegate', 'kill'],
  },
  {
    name: "a teammate's conversation with a published thread, waiting",
    subject: target(
      thread('talk', {
        parent: 'home',
        status: 'waiting',
        published: { agent: 'helper', conversation: 'c', caller: { login: 'ann' } },
      }),
    ),
    enabled: [
      ...always.filter((id) => id !== 'change_workspace'),
      'side_by_side',
      'persist',
      'kill',
    ],
    disabled: ['change_workspace', 'sleep'],
  },
  {
    name: 'a sleeping thread shown in the split, forked from another',
    subject: target(
      thread('other', {
        sleep: { until: '2026-01-01', reminder: '', pending: false },
        forkedFrom: { threadId: 'home', eventSeq: 4 },
      }),
      { split: { left: 'other', right: 'home' } },
    ),
    enabled: [
      ...always,
      'close_in_split',
      'fork_source',
      'delegate',
      'wake',
      'persist',
      'create_warp',
      'move_backlog',
      'retire',
    ],
    disabled: ['kill'],
  },
  {
    name: 'a thread its host never confirmed, still setting up, while All Work is open and another copy runs',
    subject: target(thread('lost', { setup: { state: 'preparing', detail: '' } }), {
      activity: true,
      lostCreates: new Set(['lost']),
      closable: new Set(['lost']),
      copyingReference: home,
    }),
    enabled: [
      ...always.filter((id) => !['fork', 'copy_context', 'change_workspace'].includes(id)),
      'discard',
      'delegate',
      'sleep',
      'persist',
      'create_warp',
      'move_backlog',
      'close_unused',
      'retire',
    ],
    disabled: ['fork', 'copy_context', 'change_workspace', 'kill'],
  },
  {
    name: 'any thread while a fork is in flight and no thread is on screen',
    subject: target(thread('other'), { selected: undefined, forking: true }),
    enabled: [
      ...always.filter((id) => id !== 'fork'),
      'delegate',
      'sleep',
      'persist',
      'create_warp',
      'move_backlog',
      'retire',
    ],
    disabled: ['fork', 'kill'],
  },
  {
    name: 'a thread that acts for the user, pinned in its warp',
    subject: target(thread('chief', { delegate: true, warp: 'staff' })),
    enabled: [
      ...always.filter((id) => id !== 'fork'),
      'side_by_side',
      'delegate',
      'sleep',
      'persist',
    ],
    disabled: ['fork', 'retire', 'kill'],
  },
  {
    name: 'a thread retired while it acted for the user, before it was pinned',
    subject: target(thread('chief', { delegate: true, placement: 'retired' }), {}, true),
    enabled: [
      ...always.filter((id) => id !== 'fork'),
      'delegate',
      'create_warp',
      'move_active',
      'delete',
    ],
    disabled: ['fork', 'kill'],
  },
  {
    name: 'a thread that acted for the user from the Backlog before it was pinned',
    subject: target(thread('chief', { delegate: true, placement: 'backlog' })),
    enabled: [
      ...always.filter((id) => id !== 'fork'),
      'side_by_side',
      'delegate',
      'sleep',
      'persist',
      'create_warp',
      'move_active',
    ],
    disabled: ['fork', 'retire', 'kill'],
  },
];

it.each(table)('shows what the inline menu showed for $name', ({ subject, enabled, disabled }) => {
  expect(shown(subject)).toEqual({ enabled: sorted(enabled), disabled: sorted(disabled) });
});

it('keeps every item in exactly one of the five groups, under a unique id', () => {
  const ids = THREAD_MENU.map((item) => item.id);
  expect(new Set(ids).size).toBe(ids.length);
  expect(THREAD_MENU.every((item) => THREAD_MENU_GROUPS.includes(item.group))).toBe(true);
  const groups = threadMenuGroups(target(thread('other')));
  expect(groups.map(({ group }) => group)).toEqual([...THREAD_MENU_GROUPS]);
});

it('labels a toggle by the state it would leave', () => {
  const label = (id: string, subject: ThreadMenuTarget) =>
    nativeThreadMenu(subject).find((item) => item.id === id)?.label;
  const unreadElsewhere = target(thread('other', { unread: true }));
  expect(label('unread', unreadElsewhere)).toBe('Mark as read');
  // The thread on screen shows read whatever its host says.
  expect(label('unread', target(thread('home', { unread: true }), { viewedId: 'home' }))).toBe(
    'Mark as unread',
  );
  expect(label('persist', target(thread('other', { persistent: { tickSecs: 60 } })))).toBe(
    'Stop persisting',
  );
  expect(
    label('wake', target(thread('other', { sleep: { until: '', reminder: '', pending: true } }))),
  ).toBe('Cancel sleep');
  expect(label('copy_context', target(home, { copyingReference: home }))).toBe(
    'Copying context reference…',
  );
});

it('sends the menu bar the same actions, without the submenu', () => {
  const subject = target(thread('other'));
  const items = nativeThreadMenu(subject);
  const expected = shown(subject);
  expect(items.map((item) => item.id).sort()).toEqual(
    [...expected.enabled, ...expected.disabled].filter((id) => id !== 'context_window').sort(),
  );
  expect(items.find((item) => item.id === 'kill')).toMatchObject({
    enabled: false,
    group: 'danger',
  });
});

it('says why a pinned thread cannot be retired or forked, and refuses both', () => {
  const pinned = target(thread('chief', { delegate: true }));
  const title = (id: string) => {
    const item = THREAD_MENU.find((item) => item.id === id);
    const title = item && 'title' in item ? item.title : undefined;
    return typeof title === 'function' ? title(pinned) : title;
  };
  expect(title('retire')).toMatch(/acts for you/);
  expect(title('fork')).toMatch(/acts for you/);
  runThreadAction('retire', pinned);
  runThreadAction('fork', pinned);
  expect(pinned.retire).not.toHaveBeenCalled();
  expect(pinned.pickForkHost).not.toHaveBeenCalled();
});

it('runs an action only where it shows and is enabled', () => {
  const idle = target(thread('other'));
  runThreadAction('kill', idle);
  expect(idle.kill).not.toHaveBeenCalled();
  runThreadAction('delete', idle);
  expect(idle.remove).not.toHaveBeenCalled();
  const running = target(thread('other', { status: 'running' }));
  runThreadAction('kill', running);
  expect(running.kill).toHaveBeenCalledWith('other');
  runThreadAction('side_by_side', running);
  expect(running.openSideBySide).toHaveBeenCalledWith('home', 'other');
  runThreadAction('persist', running);
  expect(running.commit).toHaveBeenCalledWith({
    action: 'set_persistent',
    id: 'other',
    persistent: { tickSecs: 3600 },
  });
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  native.invoke.mockClear();
  native.listeners.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('draws the groups apart and shows a bound shortcut on its item', async () => {
  const other = thread('other', { status: 'running' });
  const menuHost = host({
    config: {
      ...defaultConfig,
      keybindings: { bindings: { stop: ['mod+\\'], open_scratchpad: [] }, errors: [] },
    },
  });
  await act(async () =>
    root.render(<ThreadMenus open={{ x: 10, y: 10, thread: other }} host={menuHost} />),
  );
  const menu = container.querySelector('.context-menu')!;
  const groups = threadMenuGroups({ ...menuHost, thread: other, canDelete: false });
  expect(menu.querySelectorAll('hr')).toHaveLength(groups.length - 1);
  const item = (name: string) =>
    [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (button) => button.textContent === name,
    )!;
  expect(item('Kill…').dataset.shortcut).toMatch(/\\$/);
  expect(item('Scratchpad…').dataset.shortcut).toBeUndefined();
  await act(async () => item('Kill…').click());
  expect(menuHost.kill).toHaveBeenCalledWith('other');
});

it('keeps the menu bar on the thread on screen and runs what it sends back', async () => {
  const running = thread('home', { status: 'running' });
  const menuHost = host({ selected: running });
  await act(async () => root.render(<ThreadMenus host={menuHost} />));
  const sentItems = () =>
    native.invoke.mock.calls.filter(([command]) => command === 'set_thread_menu').at(-1)![1];
  expect(sentItems()).toEqual({
    items: nativeThreadMenu({ ...menuHost, thread: running, canDelete: false }),
  });
  await act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'kill' }));
  expect(menuHost.kill).toHaveBeenCalledWith('home');
  await act(async () => root.render(<ThreadMenus host={host({ selected: undefined })} />));
  expect(sentItems()).toEqual({ items: [] });
});

it('runs a menu bar action through the handlers its shortcut reaches', async () => {
  await act(async () => root.render(<ThreadMenus host={host()} />));
  const heard: (string | undefined)[] = [];
  const hear = (event: KeyboardEvent) => heard.push(resolve(defaultConfig, event)?.action);
  window.addEventListener('keydown', hear);
  native.listeners.get('river-pilot-menu-action')!({ payload: 'toggle_sidebar' });
  native.listeners.get('river-pilot-menu-action')!({ payload: 'not_an_action' });
  send('swap_panes');
  window.removeEventListener('keydown', hear);
  // `swap_panes` has no chord by default: the menu reaches it all the same.
  expect(heard).toEqual(['toggle_sidebar', 'swap_panes']);
});

it('offers Move under only to a thread with a thread in its warp and section to go under', () => {
  const warped = (id: string, patch: Partial<Thread> = {}) =>
    thread(id, { warp: 'warp', ...patch });
  const worker = warped('worker');
  const ids = (subject: ThreadMenuTarget) =>
    threadMenuGroups(subject).flatMap(({ items }) => items.map((item) => item.id));
  expect(ids(target(worker, { threads: [worker, warped('captain')] }))).toContain('move_under');
  // The menu bar has no room for its choices.
  expect(
    nativeThreadMenu(target(worker, { threads: [worker, warped('captain')] })).map(
      (item) => item.id,
    ),
  ).not.toContain('move_under');
  for (const threads of [
    [worker],
    [worker, thread('elsewhere')],
    [worker, warped('later', { placement: 'backlog' })],
    [worker, warped('child', { parent: 'worker' })],
  ])
    expect(ids(target(worker, { threads }))).not.toContain('move_under');
  expect(
    ids(target(warped('child', { parent: 'captain' }), { threads: [warped('captain')] })),
  ).not.toContain('move_under');
});
