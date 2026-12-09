// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, type ThreadPatch } from '../src/api';
import { clearDebugErrors, debugErrors } from '../src/report';
import { defaultConfig, type Action, type Thread } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}));
/** What the window hands the workspace pane, whose menu's Retire and Mark finished call it. */
const pane = vi.hoisted(() => ({
  save: undefined as ((patch: ThreadPatch, from?: Element) => unknown) | undefined,
  finish: undefined as ((thread: Thread, from?: Element) => unknown) | undefined,
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    native.listeners.set(name, callback);
    return () => native.listeners.delete(name);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/api', () => ({
  act: vi.fn(),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async () => ({ prs: [] })),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({
  RecordPane: (props: {
    save(patch: ThreadPatch, from?: Element): unknown;
    finish(thread: Thread, from?: Element): unknown;
  }) => {
    pane.save = props.save;
    pane.finish = props.finish;
    return null;
  },
}));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgptOffered: () => false,
  useChatgpt: () => ({
    status: { signedIn: false, ready: false },
    phase: null,
    error: '',
    act: vi.fn(),
  }),
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;
let seq = 1;

function thread(id: string, patch: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: '/tmp/project',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
    ...patch,
  };
}

/** Persistent, ticking every half hour. */
const standing = thread('Standing', { position: 0, persistent: { tickSecs: 1800 } });
const plain = thread('Plain', { position: 1 });
const lead = thread('Lead', { position: 2 });
/** Delegated children of Lead whose results wait: one persists, one does not. */
const helper = thread('Helper', {
  position: 3,
  parent: 'Lead',
  delegation: 'result_ready',
  persistent: { tickSecs: 3600 },
});
const worker = thread('Worker', { position: 4, parent: 'Lead', delegation: 'result_ready' });
/** A finished child Mark finished retired: it keeps `persistent` but does not tick. */
const done = thread('Done', {
  position: 5,
  parent: 'Lead',
  delegation: 'finished',
  placement: 'retired',
  persistent: { tickSecs: 3600 },
});

function entry(row: Thread) {
  return { tbl: 'threads', key: row.id, thread: row.id, seq, row: { id: row.id, body: row } };
}

async function start(selected: Thread) {
  storage.set('river-pilot-selected', selected.id);
  // Edits wait on the host forever; Mark finished, which the window does not
  // apply itself, is answered.
  vi.mocked(appAction).mockImplementation((action) =>
    action.action === 'finish_delegation' ? Promise.resolve(null) : new Promise(() => {}),
  );
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows')
      return { entries: [standing, plain, lead, helper, worker, done].map(entry), through: seq };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot')
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    if (command === 'transcript_page') return { threadId: args?.threadId, items: [], before: null };
    if (
      [
        'frontend_loaded',
        'attach_sync_progress',
        'attach_resumed',
        'attach_badge',
        'set_tray_state',
        'attach_host',
        'tail_from',
        'set_thread_menu',
        'set_menu_keys',
        'compose_save_draft',
      ].includes(command)
    )
      return;
    throw new Error(`Unexpected IPC command: ${command}`);
  });
  await act(async () => root.render(<App />));
  await vi.waitFor(() => {
    expect(container.querySelector('[data-thread="Standing"]')).not.toBeNull();
    expect(pane.save).toBeDefined();
  });
}

/** The `action`s the window sent its host. */
const sent = (action: Action['action']) =>
  vi
    .mocked(appAction)
    .mock.calls.map(([call]) => call)
    .filter((call) => call.action === action);
const moves = () => sent('set_placement');

const dialog = () => document.querySelector<HTMLElement>('.placement-confirm');

function button(scope: ParentNode, name: string) {
  const found = [...scope.querySelectorAll<HTMLButtonElement>('button')].find(
    (each) => each.textContent === name,
  );
  if (!found) throw new Error(`no ${name} button`);
  return found;
}

async function rightClick(id: string, item: string) {
  await act(async () =>
    container
      .querySelector(`.thread-row[data-thread="${id}"]`)!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 })),
  );
  await act(async () => button(document, item).click());
}

/** The workspace menu's ··· button, which its Retire hands the window as the control that asked. */
let workspaceToggle: HTMLElement | undefined;

/**
 * Each way the window offers to move a thread out of Active, as the user
 * takes it, and what its confirmation points at.
 */
const paths: {
  path: string;
  placement: 'backlog' | 'retired';
  take(subject: Thread): Promise<unknown>;
  points: 'button' | 'row' | 'toggle';
}[] = [
  {
    path: 'the Backlog button on its row',
    placement: 'backlog',
    points: 'button',
    take: (subject) =>
      act(async () =>
        container
          .querySelector<HTMLButtonElement>(`button[aria-label="Backlog ${subject.title}"]`)!
          .click(),
      ),
  },
  {
    path: 'the Retire button on its row',
    placement: 'retired',
    points: 'button',
    take: (subject) =>
      act(async () =>
        container
          .querySelector<HTMLButtonElement>(`button[aria-label="Retire ${subject.title}"]`)!
          .click(),
      ),
  },
  {
    path: 'Move to Backlog in its context menu',
    placement: 'backlog',
    points: 'row',
    take: (subject) => rightClick(subject.id, 'Move to Backlog'),
  },
  {
    path: 'Retire in its context menu',
    placement: 'retired',
    points: 'row',
    take: (subject) => rightClick(subject.id, 'Retire'),
  },
  {
    path: 'Move to Backlog in the menu bar’s Thread menu',
    placement: 'backlog',
    points: 'row',
    take: () =>
      act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'move_backlog' })),
  },
  {
    path: 'Retire in the menu bar’s Thread menu',
    placement: 'retired',
    points: 'row',
    take: () =>
      act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'retire' })),
  },
  {
    path: 'Retire in the workspace menu',
    placement: 'retired',
    points: 'toggle',
    take: (subject) =>
      act(async () => void pane.save!({ id: subject.id, placement: 'retired' }, workspaceToggle)),
  },
];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  storage = new Map();
  pane.save = undefined;
  clearDebugErrors();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'attach' ? { state: 'local' } : { docs: [], skills: [], invalidSkills: [] },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it.each(paths)(
  'a persistent thread asks before $path moves it, and Cancel changes nothing',
  async ({ placement, take }) => {
    await start(standing);
    await take(standing);
    const open = dialog();
    expect(open).not.toBeNull();
    expect(open!.textContent).toContain('Standing');
    expect(open!.getAttribute('role')).toBe('dialog');
    expect(moves()).toEqual([]);

    await act(async () => button(open!, 'Cancel').click());
    expect(dialog()).toBeNull();
    expect(moves()).toEqual([]);
    expect(
      container.querySelector('.thread-list[data-placement="active"] [data-thread="Standing"]'),
    ).not.toBeNull();

    await take(standing);
    const confirm = placement === 'retired' ? 'Retire' : 'Move to Backlog';
    await act(async () => button(dialog()!, confirm).click());
    await vi.waitFor(() =>
      expect(moves()).toEqual([{ action: 'set_placement', id: 'Standing', placement }]),
    );
    expect(dialog()).toBeNull();
  },
);

it.each(paths)(
  'the confirmation from $path points at the $points, to its right or below it',
  async ({ take, points }) => {
    await start(standing);
    workspaceToggle = document.createElement('button');
    document.body.append(workspaceToggle);
    // A 1440 × 768 window: the thread list on the left, the workspace menu at the top right.
    const at = (element: Element) => {
      if (element === workspaceToggle) return new DOMRect(1400, 10, 24, 24);
      if (element.matches('.placement-confirm')) return new DOMRect(0, 0, 240, 90);
      if (element.matches('nav')) return new DOMRect(0, 0, 300, 768);
      if (element.matches('.thread-row[data-thread="Standing"]'))
        return new DOMRect(0, 100, 300, 30);
      if (element.matches('.thread-row[data-thread="Standing"] .thread-actions button'))
        return new DOMRect(260, 105, 20, 20);
      return new DOMRect(0, 0, 0, 0);
    };
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element,
    ) {
      return at(this);
    });
    try {
      await take(standing);
      const box = dialog()!;
      const expected = {
        // Right of the row's button, level with it.
        button: { side: 'right', left: '288px', top: '70px' },
        // Right of the row the menu was opened on, or the thread's row in the list.
        row: { side: 'right', left: '308px', top: '70px' },
        // The ··· button is at the window's right edge: below it, kept inside the window.
        toggle: { side: 'below', left: '1192px', top: '42px' },
      }[points];
      expect({ side: box.dataset.side, left: box.style.left, top: box.style.top }).toEqual(
        expected,
      );
    } finally {
      workspaceToggle.remove();
    }
  },
);

it('while it waits, the thread’s row keeps its buttons showing for the pointer to point at', async () => {
  await start(standing);
  await paths[1].take(standing);
  expect(
    container.querySelector('.thread-row[data-thread="Standing"]')!.hasAttribute('data-confirming'),
  ).toBe(true);
  expect(
    container.querySelector('.thread-row[data-thread="Plain"]')!.hasAttribute('data-confirming'),
  ).toBe(false);
  await act(async () => button(dialog()!, 'Cancel').click());
  expect(
    container.querySelector('.thread-row[data-thread="Standing"]')!.hasAttribute('data-confirming'),
  ).toBe(false);
});

it.each(paths)(
  'a thread that does not persist moves at once from $path',
  async ({ placement, take }) => {
    await start(plain);
    await take(plain);
    expect(dialog()).toBeNull();
    await vi.waitFor(() =>
      expect(moves()).toEqual([{ action: 'set_placement', id: 'Plain', placement }]),
    );
    expect(dialog()).toBeNull();
  },
);

it('moving a persistent thread back to Active does not ask', async () => {
  await start(standing);
  await act(async () => void pane.save!({ id: 'Standing', placement: 'active' }));
  expect(dialog()).toBeNull();
});

it('a move the host reports, as an agent makes it, shows no dialog', async () => {
  await start(standing);
  seq += 1;
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [entry({ ...standing, placement: 'backlog' })],
        through: seq,
      },
    }),
  );
  await vi.waitFor(() =>
    expect(
      container.querySelector('.thread-list[data-placement="active"] [data-thread="Standing"]'),
    ).toBeNull(),
  );
  expect(dialog()).toBeNull();
  expect(moves()).toEqual([]);
});

/** Each way the window offers Mark finished, which retires a delegated thread. */
const finishes: { path: string; take(subject: Thread): Promise<unknown> }[] = [
  {
    path: 'the menu bar’s Thread menu',
    take: () =>
      act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'mark_finished' })),
  },
  {
    path: 'the workspace menu',
    take: (subject) => act(async () => void pane.finish!(subject)),
  },
];

it.each(finishes)(
  'Mark finished in $path asks first for a persistent thread, and Cancel changes nothing',
  async ({ take }) => {
    await start(helper);
    await take(helper);
    expect(dialog()!.textContent).toContain('Helper');
    expect(sent('finish_delegation')).toEqual([]);
    await act(async () => button(dialog()!, 'Cancel').click());
    expect(dialog()).toBeNull();
    expect(sent('finish_delegation')).toEqual([]);

    await take(helper);
    await act(async () => button(dialog()!, 'Mark finished').click());
    expect(sent('finish_delegation')).toEqual([{ action: 'finish_delegation', id: 'Helper' }]);
    await vi.waitFor(() => expect(dialog()).toBeNull());
  },
);

it.each(finishes)(
  'Mark finished in $path finishes a thread that does not persist at once',
  async ({ take }) => {
    await start(worker);
    await take(worker);
    expect(dialog()).toBeNull();
    expect(sent('finish_delegation')).toEqual([{ action: 'finish_delegation', id: 'Worker' }]);
  },
);

it('a retired persistent subthread, which does not tick, moves back without asking', async () => {
  await start(done);
  // The host answers, so the move follows the detach it waits behind.
  vi.mocked(appAction).mockImplementation(async () => null);
  await act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'move_backlog' }));
  expect(dialog()).toBeNull();
  await vi.waitFor(() =>
    expect(moves()).toEqual([{ action: 'set_placement', id: 'Done', placement: 'backlog' }]),
  );
  expect(sent('make_independent')).toEqual([{ action: 'make_independent', id: 'Done' }]);
});

it.each([
  { move: 'Retire', placement: 'retired', says: 'retires with it' },
  { move: 'Backlog', placement: 'backlog', says: 'moves with it and keeps waking itself' },
] as const)(
  '$move on a thread that does not persist asks when a persistent subthread moves with it',
  async ({ move, placement, says }) => {
    await start(lead);
    const take = () =>
      act(async () =>
        container.querySelector<HTMLButtonElement>(`button[aria-label="${move} Lead"]`)!.click(),
      );
    await take();
    expect(dialog()!.textContent).toContain(`Its persistent subthread ${says}: Helper`);
    // The finished child is retired already and does not tick.
    expect(dialog()!.textContent).not.toContain('Done');
    await act(async () => button(dialog()!, 'Cancel').click());
    expect(moves()).toEqual([]);

    await take();
    const confirm = placement === 'retired' ? 'Retire' : 'Move to Backlog';
    await act(async () => button(dialog()!, confirm).click());
    await vi.waitFor(() =>
      expect(moves()).toEqual([{ action: 'set_placement', id: 'Lead', placement }]),
    );
  },
);

it.each([
  { answer: 'accepts', refusal: undefined, reported: undefined },
  {
    answer: 'refuses',
    refusal: 'Delegated thread still has running or unresolved work',
    reported: 'Helper: Delegated thread still has running or unresolved work',
  },
])(
  'a move asked for while another waits on its host gets its own confirmation, which the first one’s host $answer without touching',
  async ({ refusal, reported }) => {
    await start(helper);
    // A control in the window has focus before any confirmation opens.
    const background = container.querySelector<HTMLElement>(
      '[data-thread="Plain"] .thread-select',
    )!;
    background.focus();
    let resolve!: () => void;
    let reject!: (error: Error) => void;
    vi.mocked(appAction).mockImplementation((action) =>
      action.action === 'finish_delegation'
        ? new Promise((done, fail) => {
            resolve = () => done(null);
            reject = fail;
          })
        : new Promise(() => {}),
    );
    await finishes[0].take(helper);
    await act(async () => button(dialog()!, 'Mark finished').click());
    expect(button(dialog()!, 'Finishing…').disabled).toBe(true);

    await paths[1].take(standing);
    expect(dialog()!.textContent).toContain('Standing');
    expect(button(dialog()!, 'Retire').disabled).toBe(false);
    expect(button(dialog()!, 'Cancel').disabled).toBe(false);
    expect(document.activeElement).toBe(button(dialog()!, 'Cancel'));

    await act(async () => (refusal ? reject(new Error(refusal)) : resolve()));
    expect(dialog()!.textContent).toContain('Standing');
    expect(dialog()!.querySelector('[role="alert"]')).toBeNull();
    expect(document.activeElement).toBe(button(dialog()!, 'Cancel'));
    expect(moves()).toEqual([]);
    // The replaced confirmation's refusal is not lost: it names its thread in the debug log.
    if (reported) expect(debugErrors().at(-1)).toBe(reported);
    else expect(debugErrors().at(-1) ?? '').not.toContain('Helper');
    // Closing the confirmation that replaced the first returns focus where the first found it.
    await act(async () => button(dialog()!, 'Cancel').click());
    expect(document.activeElement).toBe(background);
  },
);
