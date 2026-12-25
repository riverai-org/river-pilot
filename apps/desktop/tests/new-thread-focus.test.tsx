// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { App } from '../src/App';
import { cachedComposerDraft } from '../src/composerDrafts';
import { NEW_THREAD_ON, type NewThreadOn } from '../src/HostSegment';
import { LINK_PREFIX } from '../src/linkError';
import { waitCount } from '../src/provisional';
import { debugErrors } from '../src/report';
import { defaultConfig, type Config, type Thread, type ThreadDetails } from '../src/types';

// Only the window's boundary is replaced: every call reaches `invoke` the way
// the app sends it, through `api.ts` and `hostInvoke`, so a call the window
// holds back for an unconfirmed thread never shows up here.
const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const earlier = native.listeners.get(name);
    native.listeners.set(
      name,
      earlier
        ? (event) => {
            earlier(event);
            callback(event);
          }
        : callback,
    );
    return () => native.listeners.delete(name);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: vi.fn(async () => {}) }));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
// The launch is committed, so the composer takes typing and sends.
vi.mock('../src/compose', async (original) => ({
  ...(await original<typeof import('../src/compose')>()),
  launchCommitted: () => Promise.resolve(),
  useLaunchCommitted: () => true,
}));
// Surfaces these tests do not look at.
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgpt: () => native.chatgpt,
  useSignIn: () => native.chatgpt,
  useChatgptOffered: () => false,
  useDesktopVendorSignIns: () => undefined,
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

let container: HTMLDivElement;
let root: Root;
/** Threads the host made after startup; every later rows read holds them. */
const hosted: Thread[] = [];
/** The host's warps. */
const hostedWarps: { id: string; name: string; color: number; sharedHost?: string }[] = [];
/** Initial threads seeded in rows (reset per test). */
let initialThreads: Thread[] = [];
/** Reply to `workflow('', 'projects')` (reset per test). */
let knownProjects: { root: string; name: string }[] = [];
/** Closable thread IDs returned by `views` (reset per test). */
let closableIds: string[] = [];
/** Reply to `backend('hosts')` (reset per test). */
let hostsReply: {
  self: { id: string; name: string };
  hosts: {
    name: string;
    id: string;
    state: string;
    shared?: boolean;
    daemon?: { shared?: boolean; capabilities?: string[] };
  }[];
  config: { defaultHost: string; hosts: { name: string; workspace?: string }[] };
};
let config: Config;
/** What `tail_from` waits for; the bootstrap's warm-up runs after it. */
let tail: Promise<unknown>;
/** The host's answer to a `create`, by default made at once. */
let create: (id: string) => Promise<Thread>;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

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

const details = (id: string): ThreadDetails => ({
  thread: thread(id),
  workspaces: [],
  milestones: [],
  prs: [],
  journal: [],
  stats: {
    edits: 0,
    added: 0,
    removed: 0,
    files: [],
    usage: null,
    context: null,
    commands: 0,
    skillsRead: [],
    head: null,
  },
});

const rowEntry = (t: Thread, seq = 1) => ({
  tbl: 'threads',
  key: t.id,
  thread: t.id,
  seq,
  row: { id: t.id, body: t },
});

function workflowReply(threadId: string, operation: string): unknown {
  switch (operation) {
    case 'create':
      return create(threadId);
    case 'details':
      return details(threadId);
    case 'export':
      return { transcript: `/exports/${threadId}.md`, record: `/exports/${threadId}.json` };
    case 'pr_index':
      return { prs: [], threads: [] };
    case 'projects':
      return knownProjects;
    case 'import_candidates':
      return [];
    case 'project_root':
      return knownProjects[0] ?? { root: '/tmp/project', name: 'project' };
    case 'worktrees':
      throw new Error('not a git repository');
    case 'workspace':
      return null;
    default:
      throw new Error(`Unexpected workflow call: ${operation}`);
  }
}

function respond(command: string, args: Record<string, unknown> = {}): unknown {
  switch (command) {
    case 'snapshot':
      return {
        warps: hostedWarps,
        welcome: { threadId: null, dismissed: true },
        config,
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    case 'rows':
      return {
        entries: [
          ...[...initialThreads, ...hosted].map((t) => rowEntry(t)),
          ...hostedWarps.map((warp) => ({
            tbl: 'warps',
            key: warp.id,
            thread: null,
            seq: 1,
            row: { id: warp.id, body: warp },
          })),
        ],
        through: 1,
      };
    case 'tail_from':
      return tail;
    case 'views':
      return { outstandingRequests: [], closable: closableIds };
    case 'transcript_page':
      return { threadId: args.threadId, items: [], before: null };
    case 'compose_send':
    case 'compose_save_draft':
      return true;
    case 'frontend_loaded':
    case 'attach_resumed':
    case 'attach_sync_progress':
    case 'attach_badge':
    case 'set_tray_state':
    case 'set_menu_keys':
    case 'set_thread_menu':
    case 'page_preview_delete_thread':
      return null;
    case 'act':
      return {};
    case 'workflow':
      return workflowReply(String(args.threadId), String(args.operation));
    case 'backend':
      if (args.method === 'hosts') return hostsReply;
      if (args.method === 'context') return { docs: [], skills: [], invalidSkills: [] };
      if (args.method === 'models') return { models: [], errors: [] };
      if (args.method === 'daily_moments') return [];
      throw new Error(`Unexpected backend call: ${String(args.method)}`);
    default:
      throw new Error(`Unexpected IPC command: ${command}`);
  }
}

async function start() {
  native.invoke.mockImplementation(async (command, args) => respond(command, args));
  await act(async () => root.render(<App />));
  await act(async () => {});
}

/** A create the test answers: `answer` with the host's row, `refuse` with an error. */
function heldCreate() {
  const creation = deferred<Thread>();
  const created: string[] = [];
  create = (id) => {
    created.push(id);
    return creation.promise;
  };
  return {
    created,
    async answer() {
      const made = thread(created[0], { title: 'New thread', untitled: true });
      hosted.push(made);
      await act(async () => creation.resolve(made));
      await act(async () => {});
    },
    async refuse(error: unknown) {
      await act(async () => creation.reject(error));
      await act(async () => {});
    },
  };
}

async function pressNewThread() {
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'n',
        code: 'KeyN',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
}

const composer = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const sendButton = () => container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
const selectedRow = () =>
  container.querySelector<HTMLElement>('.thread-row.selected')?.dataset.thread;

async function type(input: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    input.dispatchEvent(new Event('beforeinput', { bubbles: true, cancelable: true }));
    setter.call(input, value);
    input.setSelectionRange(value.length, value.length);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

/** Scrolls the transcript on screen, which remembers its reading position for its thread. */
async function scrollTranscript() {
  const messages = container.querySelector<HTMLElement>('.messages')!;
  await act(async () => {
    messages.scrollTop = 120;
    messages.dispatchEvent(new Event('scroll'));
  });
}

async function selectThread(id: string) {
  await act(async () =>
    container
      .querySelector<HTMLElement>(`.thread-row[data-thread="${id}"] .thread-select`)!
      .click(),
  );
  await act(async () => {});
}

/** Runs the menu bar's Thread menu item `id` on the thread on screen. */
async function threadAction(id: string) {
  await act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: id }));
  await act(async () => {});
}

/**
 * Every call that reached `invoke` naming thread `id`, by what it asked,
 * other than its create and what stays on this machine (its composer
 * draft, the menu bar).
 */
function askedAbout(id: string): string[] {
  const local = new Set([
    'compose_save_draft',
    'set_thread_menu',
    'set_tray_state',
    'set_menu_keys',
    'page_preview_delete_thread',
  ]);
  return native.invoke.mock.calls.flatMap(([command, args = {}]) => {
    if (local.has(command) || !JSON.stringify(args).includes(id)) return [];
    if (command === 'workflow' && args.operation === 'create' && args.threadId === id) return [];
    if (command === 'act') return [(args.action as { action: string }).action];
    if (command === 'workflow') return [String(args.operation)];
    if (command === 'backend') return [String(args.method)];
    return [command];
  });
}

/** Saves of `id`'s reading position that reached its host. */
const positionSaves = (id: string) =>
  native.invoke.mock.calls.filter(
    ([command, args]) =>
      command === 'act' &&
      (args?.action as { action: string; id: string }).action === 'save_draft' &&
      (args?.action as { id: string }).id === id,
  );

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  const storage = new Map([['river-pilot-selected', 'selected']]);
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
  config = { ...defaultConfig, defaultWorkspace: '/tmp/project' };
  initialThreads = [thread('selected'), thread('other')];
  knownProjects = [];
  closableIds = [];
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  };
  tail = Promise.resolve();
  create = async (id) => {
    const made = thread(id, { title: 'New thread', untitled: true });
    hosted.push(made);
    return made;
  };
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  hosted.length = 0;
  hostedWarps.length = 0;
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('opens a new thread with its composer focused at ⌘N, and asks its host nothing until the host confirms it', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  expect(create.created).toHaveLength(1);
  const [id] = create.created;
  // Selected and typeable before the host answered.
  expect(selectedRow()).toBe(id);
  const input = composer();
  expect(document.activeElement).toBe(input);
  expect(input.readOnly).toBe(false);
  expect(container.querySelector('.messages')?.getAttribute('data-history-loaded')).toBe('true');
  await type(input, 'Run the rig');
  expect(askedAbout(id)).toEqual([]);

  await create.answer();
  // The same composer, still focused, holds the text: it is the thread's draft.
  expect(composer()).toBe(input);
  expect(document.activeElement).toBe(input);
  expect(input.value).toBe('Run the rig');
  expect(cachedComposerDraft(id)?.text).toBe('Run the rig');
  // Now the host is told of the selection and asked for the thread's details.
  expect(askedAbout(id)).toEqual(expect.arrayContaining(['select_thread', 'details']));
  // A new thread's transcript was loaded from the start: the window never
  // previews its turns, which a host only lists a batch after creating it.
  expect(askedAbout(id)).not.toContain('pull');
});

it('shows a message sent before the host confirmed its thread at once, and sends it once the host does', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await type(composer(), 'Run the rig');
  await act(async () => sendButton().click());
  await act(async () => {});
  expect(container.querySelector('.messages')?.textContent).toContain('Run the rig');
  expect(askedAbout(id)).toEqual([]);

  await create.answer();
  const sends = native.invoke.mock.calls.filter(([command]) => command === 'compose_send');
  expect(sends).toHaveLength(1);
  expect(sends[0][1]).toMatchObject({ message: { threadId: id, prompt: 'Run the rig' } });
  expect(composer().value).toBe('');
});

it('keeps the typed text and says why in the composer when the host refuses to create the thread', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await type(composer(), 'Keep this');
  await act(async () => sendButton().click());
  await act(async () => {});

  await create.refuse(new Error('opening workspace /tmp/project: no such folder'));
  // Nothing went to the host, and the message is the draft again.
  expect(askedAbout(id)).toEqual([]);
  expect(composer().value).toBe('Keep this');
  expect(composer().readOnly).toBe(false);
  expect(cachedComposerDraft(id)?.text).toBe('Keep this');
  // The thread stays where the user is, with the reason in its composer and Send off.
  expect(selectedRow()).toBe(id);
  const alert = container.querySelector('.composer-error[role="alert"]');
  expect(alert?.textContent).toContain(
    'River Pilot couldn’t create this thread: opening workspace /tmp/project: no such folder',
  );
  expect(sendButton().disabled).toBe(true);
  await act(async () => sendButton().click());
  expect(askedAbout(id)).toEqual([]);
  // The error is reported as every window error is, besides.
  expect(debugErrors().at(-1)).toContain('opening workspace /tmp/project: no such folder');
});

it('sends nothing for a refused thread as its composer goes on Discard, its reading position included', async () => {
  await start();
  // A reading position reaches the host as its view goes: here, the first thread's at ⌘N.
  await scrollTranscript();
  const create = heldCreate();
  await pressNewThread();
  await act(async () => {});
  expect(positionSaves('selected').length).toBeGreaterThan(0);
  const [id] = create.created;
  await type(composer(), 'Keep this');
  await create.refuse(new Error('no such folder'));
  await scrollTranscript();

  const alert = container.querySelector('.composer-error')!;
  const discard = [...alert.querySelectorAll('button')].find((b) => b.textContent === 'Discard')!;
  await act(async () => discard.click());
  await act(async () => {});
  // The row is gone and the window is back where the thread was opened from.
  expect(container.querySelector(`.thread-row[data-thread="${id}"]`)).toBeNull();
  expect(selectedRow()).toBe('selected');
  // Its composer went without a word to the host; its text stays for the Status board.
  expect(positionSaves(id)).toEqual([]);
  expect(askedAbout(id)).toEqual([]);
  expect(cachedComposerDraft(id)?.text).toBe('Keep this');
  // Local native preview storage for the discarded provisional thread IS pruned.
  expect(native.invoke).toHaveBeenCalledWith('page_preview_delete_thread', { threadId: id });
});

it('keeps a later reading position or draft of a refused thread off its host', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await create.refuse(new Error('no such folder'));
  // Typed and scrolled after the refusal, then left.
  await type(composer(), 'Typed late');
  await scrollTranscript();
  await selectThread('selected');
  expect(selectedRow()).toBe('selected');
  expect(positionSaves(id)).toEqual([]);
  expect(askedAbout(id)).toEqual([]);
  // The draft is saved on this machine all the same.
  expect(
    native.invoke.mock.calls.some(
      ([command, args]) =>
        command === 'compose_save_draft' &&
        (args?.draft as { threadId: string; text: string }).threadId === id &&
        (args?.draft as { text: string }).text === 'Typed late',
    ),
  ).toBe(true);
});

it('goes back where a lost create was opened from on Discard, and never selects the row its host sends later', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  // The link dropped before the host answered: it may or may not have the thread.
  await create.refuse(`${LINK_PREFIX}the link to this daemon dropped`);
  expect(selectedRow()).toBe(id);
  await threadAction('discard');
  expect(container.querySelector(`.thread-row[data-thread="${id}"]`)).toBeNull();
  expect(selectedRow()).toBe('selected');

  // The host had it after all: its row is an ordinary row, and stays unselected.
  await act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(thread(id, { title: 'New thread', untitled: true }), 2)],
        through: 2,
      },
    });
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });
  await act(async () => {});
  expect(container.querySelector(`.thread-row[data-thread="${id}"]`)).not.toBeNull();
  expect(selectedRow()).toBe('selected');
});

/**
 * What a host answers a call that failed inside it partway, as one whose
 * handler panicked does (`link::serve::may_have_run`): it may have run.
 */
const failedPartway = (call: string) =>
  `${call} failed inside the daemon and may have run in part; treat it as a call that may have run before the link dropped`;

it('keeps a thread whose host failed partway through creating it, unconfirmed, rather than deleting it', async () => {
  // No thread open: the window's new-thread bar starts one, opening it once its host confirms it.
  localStorage.removeItem('river-pilot-selected');
  await start();
  const create = heldCreate();
  await type(composer(), 'Fix the rounding bug');
  await act(async () => sendButton().click());
  await act(async () => {});
  expect(create.created).toHaveLength(1);
  const [id] = create.created;
  // The host may have committed the thread before its handler failed.
  await create.refuse(failedPartway('workflow'));
  const row = container.querySelector<HTMLElement>(`.thread-row[data-thread="${id}"]`);
  expect(row, 'the thread was deleted as one its host refused').not.toBeNull();
  expect(row?.dataset.unconfirmed).toBe('true');
  // Its host's row, when it comes, is the thread.
  await act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(thread(id, { title: 'New thread', untitled: true }), 2)],
        through: 2,
      },
    });
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  });
  await act(async () => {});
  expect(container.querySelector(`.thread-row[data-thread="${id}"]`)).not.toBeNull();
});

it('warms no thread its host has not confirmed when startup finishes after ⌘N', async () => {
  const tailFrom = deferred<void>();
  tail = tailFrom.promise;
  // A thread no earlier read warmed, which the warm-up reads.
  hosted.push(thread('cold'));
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  expect(selectedRow()).toBe(id);
  expect(askedAbout('cold')).not.toContain('transcript_page');
  await act(async () => tailFrom.resolve());
  await act(async () => {});
  await vi.waitFor(() => expect(askedAbout('cold')).toContain('transcript_page'));
  expect(askedAbout('cold')).not.toContain('details');
  expect(askedAbout(id)).toEqual([]);
  await create.answer();
  expect(askedAbout(id)).toContain('details');
});

it("reads a new thread's Daily moments once its host confirms it", async () => {
  config = { ...config, daily: true };
  await start();
  expect(askedAbout('selected')).toContain('daily_moments');
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  expect(container.querySelector('.messages')).not.toBeNull();
  expect(askedAbout(id)).toEqual([]);
  await create.answer();
  await vi.waitFor(() => expect(askedAbout(id)).toContain('daily_moments'));
});

it('copies a new thread’s context once its host confirms it', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await threadAction('copy_context');
  expect(askedAbout(id)).toEqual([]);
  expect(writeText).not.toHaveBeenCalled();
  await create.answer();
  await vi.waitFor(() => expect(writeText).toHaveBeenCalledOnce());
  expect(askedAbout(id)).toEqual(expect.arrayContaining(['export', 'details']));
  expect(vi.mocked(writeText).mock.calls[0][0]).toContain(`ID: ${id}`);
});

it('exports nothing for a thread its host refused, and reports only the refusal', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await threadAction('copy_context');
  await threadAction('copy_transcript');
  await create.refuse(new Error('no such folder'));
  await threadAction('copy_context');
  await threadAction('copy_transcript');
  expect(askedAbout(id)).toEqual([]);
  expect(writeText).not.toHaveBeenCalled();
  expect(debugErrors().at(-1)).toBe('no such folder');
});

it('opens each ⌘N thread at its own press, and confirms each when its host answers', async () => {
  await start();
  const first = deferred<Thread>();
  const second = deferred<Thread>();
  const created: string[] = [];
  create = (id) => {
    created.push(id);
    return (created.length === 1 ? first : second).promise;
  };
  await pressNewThread();
  await pressNewThread();
  expect(created).toHaveLength(2);
  expect(selectedRow()).toBe(created[1]);
  // The first create's answer, arriving last, leaves the selection on the second thread.
  const [one, two] = created.map((id) => thread(id, { title: 'New thread', untitled: true }));
  hosted.push(two, one);
  await act(async () => second.resolve(two));
  await act(async () => first.resolve(one));
  await act(async () => {});
  expect(selectedRow()).toBe(created[1]);
  expect(document.activeElement).toBe(composer());
});

/** Opens Create warp… on the thread on screen, names the warp, and creates it. */
async function createWarp(name: string) {
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  await threadAction('create_warp');
  const input = container.querySelector<HTMLInputElement>(
    '.warp-dialog input:not([type="radio"])',
  )!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(input, name);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () =>
    container
      .querySelector<HTMLFormElement>('.warp-dialog form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
  );
  await act(async () => {});
}

const warpCreates = () =>
  native.invoke.mock.calls.filter(
    ([command, args]) =>
      command === 'act' && (args?.action as { action: string }).action === 'create_warp',
  );

it('creates a warp around a thread still being created once its host confirms it', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await createWarp('Pending warp');
  // Nothing reached the host; the dialog says what it waits for, and can still be dismissed.
  expect(askedAbout(id)).toEqual([]);
  expect(container.querySelector('.warp-dialog button[type="submit"]')?.textContent).toBe(
    'Waiting for the new thread…',
  );
  expect(
    container.querySelector<HTMLButtonElement>('.warp-dialog button[type="button"]')?.disabled,
  ).toBe(false);
  await create.answer();
  await vi.waitFor(() => expect(warpCreates()).toHaveLength(1));
  expect(warpCreates()[0][1]).toMatchObject({
    action: { action: 'create_warp', name: 'Pending warp', threads: [id] },
  });
  await vi.waitFor(() => expect(container.querySelector('.warp-dialog')).toBeNull());
});

it('creates no warp around a thread its host refused, and says why in the dialog', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await create.refuse(new Error('no such folder'));
  await createWarp('Never');
  expect(warpCreates()).toEqual([]);
  expect(askedAbout(id)).toEqual([]);
  expect(container.querySelector('.warp-dialog [role="alert"]')?.textContent).toBe(
    'River Pilot couldn’t create this thread, so this can’t be done for it.',
  );
});

it('keeps a refused thread in its composer, focused, when its project was inferred', async () => {
  config = { ...config, defaultWorkspace: '' };
  await start();
  const create = heldCreate();
  await pressNewThread();
  await type(composer(), 'Keep me');
  await create.refuse(new Error('no such folder'));
  expect(container.querySelector('.new-thread-form')).toBeNull();
  expect(composer().value).toBe('Keep me');
  expect(document.activeElement).toBe(composer());
});

it('copies a new thread’s transcript path once its host confirms it', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await threadAction('copy_transcript');
  expect(askedAbout(id)).toEqual([]);
  await create.answer();
  await vi.waitFor(() => expect(writeText).toHaveBeenCalledOnce());
  expect(writeText).toHaveBeenCalledWith(`/exports/${id}.md`);
});

it('sends a message whose text holds the id of a thread its host refused', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await create.refuse(new Error('no such folder'));
  await selectThread('other');
  expect(selectedRow()).toBe('other');
  const sends = () => native.invoke.mock.calls.filter(([command]) => command === 'compose_send');
  await type(composer(), 'A normal message');
  await act(async () => sendButton().click());
  await act(async () => {});
  expect(sends()).toHaveLength(1);
  await type(composer(), id);
  await act(async () => sendButton().click());
  await act(async () => {});
  expect(sends()).toHaveLength(2);
  expect(sends()[1][1]).toMatchObject({ message: { threadId: 'other', prompt: id } });
});

it('says in the composer, naming the thread, when a send is refused because its thread was never created', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await type(composer(), 'Run the rig');
  await act(async () => sendButton().click());
  await act(async () => {});
  await create.refuse(new Error('no such folder'));
  expect(askedAbout(id)).toEqual([]);
  expect(composer().value).toBe('Run the rig');
  const notes = [...container.querySelectorAll('.composer-error[role="alert"]')].map(
    (note) => note.textContent,
  );
  expect(notes).toContain('Not sent: the thread “New thread” isn’t created yet.');
});

it('lets the user dismiss a warp dialog waiting on a lost create, and never creates the warp after', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await createWarp('Waiting for a lost create');
  await create.refuse(`${LINK_PREFIX}connection dropped before the request arrived`);
  expect(warpCreates()).toEqual([]);
  const dialog = container.querySelector<HTMLDialogElement>('.warp-dialog')!;
  expect(dialog).not.toBeNull();
  const cancel = dialog.querySelector<HTMLButtonElement>('button[type="button"]')!;
  expect(cancel.disabled).toBe(false);
  await act(async () => cancel.click());
  expect(container.querySelector('.warp-dialog')).toBeNull();
  // The host had the thread after all: the warp the user gave up on is not created.
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(thread(id, { title: 'New thread', untitled: true }), 2)],
        through: 2,
      },
    }),
  );
  await act(async () => {});
  expect(warpCreates()).toEqual([]);
});

it('sends no warp move held for a new thread once the drag has timed out', async () => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  hostedWarps.push({ id: 'moving-warp', name: 'Moving', color: 0 });
  hosted.push(thread('member', { warp: 'moving-warp' }));
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  // The new thread's row sits below the warp, so the warp is dropped before it.
  const rect = vi
    .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
    .mockImplementation(function (this: HTMLElement) {
      const pending =
        this.matches('.thread-family') && !!this.querySelector(`[data-thread="${id}"]`);
      const top = pending ? 100 : 0;
      const height = this.tagName === 'NAV' ? 500 : 50;
      return {
        x: 0,
        y: top,
        top,
        bottom: top + height,
        left: 0,
        right: 200,
        width: 200,
        height,
        toJSON() {},
      } as DOMRect;
    });
  const pointer = (type: string, y: number) => {
    const event = new MouseEvent(type, { bubbles: true, button: 0, clientY: y, clientX: 10 });
    Object.defineProperty(event, 'pointerId', { value: 1 });
    return event;
  };
  const moves = () =>
    native.invoke.mock.calls.filter(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === 'move_warp',
    );
  vi.useFakeTimers();
  try {
    await act(async () =>
      container
        .querySelector<HTMLElement>('[data-warp="moving-warp"] .warp-header')!
        .dispatchEvent(pointer('pointerdown', 10)),
    );
    await act(async () => window.dispatchEvent(pointer('pointermove', 60)));
    expect(document.body.classList.contains('sorting')).toBe(true);
    const waitsBefore = waitCount();
    await act(async () => window.dispatchEvent(pointer('pointerup', 60)));
    expect(moves()).toEqual([]);
    // The drop waits for the new thread's host…
    expect(waitCount()).toBe(waitsBefore + 1);
    await act(async () => vi.advanceTimersByTimeAsync(10_001));
    expect(document.body.classList.contains('sorting')).toBe(false);
    expect(document.querySelector('.sidebar-preview')).toBeNull();
    expect(moves()).toEqual([]);
    // …and the drag that timed out took its wait with it.
    expect(waitCount()).toBe(waitsBefore);
    await create.answer();
    expect(moves()).toEqual([]);
  } finally {
    rect.mockRestore();
    vi.useRealTimers();
  }
});

/** Opens the model palette on the thread on screen, types a model's name, and applies it. */
async function applyPendingModel() {
  HTMLElement.prototype.scrollIntoView = () => {};
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[aria-label="Model"]')!.click(),
  );
  await act(async () => paletteButton('All')!.click());
  const input = container.querySelector<HTMLInputElement>(
    '.palette input[aria-label="Model search"]',
  )!;
  expect(input).not.toBeNull();
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      input,
      'review-pending-model',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () =>
    input.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    ),
  );
}

const paletteButton = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('.palette button')].find(
    (button) => button.textContent === label,
  );
const modelChanges = (id: string) =>
  native.invoke.mock.calls.filter(
    ([command, args]) =>
      command === 'act' &&
      (args?.action as { action: string }).action === 'set_model' &&
      (args?.action as { id: string }).id === id,
  );

it('keeps the model palette cancellable while its choice waits for an uncertain create', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await applyPendingModel();
  await create.refuse(`${LINK_PREFIX}connection dropped before the request arrived`);
  const palette = container.querySelector<HTMLElement>('.palette')!;
  expect(palette.getAttribute('aria-busy')).toBe('true');
  expect(paletteButton('Cancel')!.disabled).toBe(false);
  expect(paletteButton('Waiting for the new thread…')?.disabled).toBe(true);
  expect(modelChanges(id)).toEqual([]);
  // Cancel ends the wait: nothing is applied when the host has the thread after all.
  const waits = waitCount();
  await act(async () => paletteButton('Cancel')!.click());
  expect(container.querySelector('.palette')).toBeNull();
  expect(waitCount()).toBe(waits - 1);
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(thread(id, { title: 'New thread', untitled: true }), 2)],
        through: 2,
      },
    }),
  );
  await act(async () => {});
  expect(modelChanges(id)).toEqual([]);
});

it('applies a model chosen while the thread is created once its host has it, saying so', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await applyPendingModel();
  expect(paletteButton('Cancel')!.disabled).toBe(false);
  expect(modelChanges(id)).toEqual([]);
  await create.answer();
  expect(modelChanges(id)).toHaveLength(1);
  expect(modelChanges(id)[0][1]).toMatchObject({
    action: { action: 'set_model', id, model: 'review-pending-model' },
  });
  expect(container.querySelector('.palette')).toBeNull();
});

it('ends a model choice when its palette closes before the thread is confirmed', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  const baseline = waitCount();
  await applyPendingModel();
  expect(waitCount()).toBe(baseline + 1);
  await act(async () =>
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    ),
  );
  expect(container.querySelector('.palette')).toBeNull();
  const afterClose = waitCount();
  await create.answer();
  expect({ pending: afterClose - baseline, changes: modelChanges(id) }).toEqual({
    pending: 0,
    changes: [],
  });
});

it('never lets an old model choice close a palette opened later for another thread', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  await applyPendingModel();
  await act(async () =>
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    ),
  );
  expect(container.querySelector('.palette')).toBeNull();
  await selectThread('other');
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[aria-label="Model"]')!.click(),
  );
  expect(container.querySelector('.palette')).not.toBeNull();
  await create.answer();
  expect(selectedRow()).toBe('other');
  expect(container.querySelector('.palette')).not.toBeNull();
});

it('clears “Copying context reference…” when another copy replaces the context copy', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  await threadAction('copy_context');
  await threadAction('copy_transcript');
  await create.answer();
  expect(writeText).toHaveBeenCalledWith(`/exports/${id}.md`);
  const last = native.invoke.mock.calls
    .filter(([command]) => command === 'set_thread_menu')
    .at(-1)!;
  expect(JSON.stringify(last[1])).not.toContain('Copying context reference');
});

it('keeps a newer context copy’s state when an older one is replaced', async () => {
  await start();
  const create = heldCreate();
  await pressNewThread();
  const [id] = create.created;
  // The new thread's context copy waits; another for a confirmed thread replaces it.
  await threadAction('copy_context');
  await selectThread('other');
  await threadAction('copy_context');
  await act(async () => {});
  await create.answer();
  const copied = vi.mocked(writeText).mock.calls.map(([text]) => text);
  expect(copied.some((text) => text.includes('ID: other'))).toBe(true);
  expect(copied.some((text) => text.includes(`ID: ${id}`))).toBe(false);
  const last = native.invoke.mock.calls
    .filter(([command]) => command === 'set_thread_menu')
    .at(-1)!;
  expect(JSON.stringify(last[1])).not.toContain('Copying context reference');
});

const createInputs = () =>
  native.invoke.mock.calls
    .filter(([command, args]) => command === 'workflow' && args?.operation === 'create')
    .map(([, args]) => args?.input as Record<string, unknown>);

it('creates inside the active thread’s warp on ⌘N, including on a remote linked host with a local default workspace', async () => {
  hostedWarps.push({ id: 'w1', name: 'Alpha', color: 0 });
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'remote-vm', id: 'remote-id', state: 'connected' }],
    config: { defaultHost: 'remote-vm', hosts: [{ name: 'remote-vm' }] },
  };
  initialThreads = [
    thread('selected', { host: 'remote-id', cwd: '/srv/repo', warp: 'w1' }),
    thread('other', { host: 'remote-id', cwd: '/srv/other', warp: null }),
  ];
  // Local defaultWorkspace is set on this desktop, while remote-vm has no host workspace configured.
  config = { ...defaultConfig, defaultWorkspace: '/Users/dev/local-only' };
  await start();
  const held = heldCreate();
  await pressNewThread();
  expect(held.created).toHaveLength(1);
  const [id] = held.created;
  // Provisional row appears inside warp w1 immediately.
  expect(container.querySelector(`[data-warp="w1"] [data-thread="${id}"]`)).not.toBeNull();
  expect(createInputs()).toEqual([
    expect.objectContaining({
      host: 'remote-vm',
      warp: 'w1',
      fromThread: 'selected',
      projectOf: undefined,
      cwd: undefined,
    }),
  ]);
});

it('ignores the local defaultWorkspace on ⌘N for a remote linked host and inherits the remote thread’s project', async () => {
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'remote-vm', id: 'remote-id', state: 'connected' }],
    config: { defaultHost: 'remote-vm', hosts: [{ name: 'remote-vm' }] },
  };
  initialThreads = [
    thread('selected', { host: 'remote-id', cwd: '/srv/repo', warp: null }),
    thread('other', { host: 'self', cwd: '/Users/dev/local-only', warp: null }),
  ];
  config = { ...defaultConfig, defaultWorkspace: '/Users/dev/local-only' };
  await start();
  heldCreate();
  await pressNewThread();
  expect(createInputs()).toEqual([
    expect.objectContaining({
      host: 'remote-vm',
      warp: undefined,
      projectOf: 'selected',
      fromThread: undefined,
      cwd: undefined,
    }),
  ]);
});

it('does not inherit an incompatible shared-host warp or a warp while on a destination page on ⌘N', async () => {
  hostedWarps.push(
    { id: 'w-shared', name: 'Shared Warp', color: 0, sharedHost: 'shared-id' },
    { id: 'w-personal', name: 'Personal Warp', color: 1 },
  );
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'team-box', id: 'shared-id', state: 'connected', shared: true }],
    config: { defaultHost: '', hosts: [{ name: 'team-box' }] },
  };
  initialThreads = [
    thread('selected', { host: 'shared-id', cwd: '/srv/shared', warp: 'w-shared' }),
    thread('other', { host: 'self', cwd: '/tmp/project', warp: 'w-personal' }),
  ];
  await start();
  // Viewing a shared-daemon warp thread while defaultHost is local: must not inherit shared warp.
  heldCreate();
  await pressNewThread();
  expect(createInputs().at(-1)).toEqual(expect.objectContaining({ warp: undefined, host: '' }));
  // Select the personal warp thread, then navigate to Inbox (a destination page): must not inherit warp.
  await selectThread('other');
  const inbox = container.querySelector<HTMLButtonElement>('button.destination[data-destination]');
  expect(inbox).not.toBeNull();
  await act(async () => inbox!.click());
  heldCreate();
  await pressNewThread();
  expect(createInputs().at(-1)).toEqual(expect.objectContaining({ warp: undefined }));
});

it('offers Choose folder… beside Discard on a refused in-warp create and preserves host and warp through dialog submission', async () => {
  hostedWarps.push({ id: 'w1', name: 'Alpha', color: 0 });
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'remote-vm', id: 'remote-id', state: 'connected' }],
    config: { defaultHost: 'remote-vm', hosts: [{ name: 'remote-vm' }] },
  };
  knownProjects = [{ root: '/srv/new-repo', name: 'new-repo' }];
  initialThreads = [thread('selected', { host: 'remote-id', cwd: '/srv/gone', warp: 'w1' })];
  await start();
  const held = heldCreate();
  await pressNewThread();
  const [id] = held.created;
  await held.refuse(new Error('opening workspace /srv/gone: no such folder'));
  const alert = container.querySelector('.composer-error[role="alert"]')!;
  const choose = [...alert.querySelectorAll('button')].find(
    (b) => b.textContent === 'Choose folder…',
  );
  expect(choose).toBeDefined();
  await act(async () => choose!.click());
  await act(async () => {});
  // Failed provisional row is discarded and New Thread opens on remote-vm with Alpha pre-checked.
  expect(container.querySelector(`.thread-row[data-thread="${id}"]`)).toBeNull();
  const dialog = document.querySelector<HTMLElement>('[aria-label="Cancel new thread"]');
  expect(dialog).not.toBeNull();
  const checkedHost = document.querySelector<HTMLButtonElement>(
    '[role="radiogroup"][aria-label="Host"] [role="radio"][aria-checked="true"]',
  );
  expect(checkedHost?.textContent).toContain('remote-vm');
  const joinWarp = document.querySelector<HTMLInputElement>('input[aria-label="Join warp"]');
  expect(joinWarp?.checked).toBe(true);
  // Submit the dialog and confirm the create request keeps both host and warp.
  create = async (newId) => {
    const made = thread(newId, {
      title: 'Recovered',
      host: 'remote-id',
      cwd: '/srv/new-repo',
      warp: 'w1',
    });
    hosted.push(made);
    return made;
  };
  const titleInput = document.querySelector<HTMLInputElement>('input[aria-label="Thread name"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      titleInput,
      'Recovered',
    );
    titleInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const form = document.querySelector<HTMLFormElement>('form.new-thread-form')!;
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  await act(async () => {});
  expect(createInputs().at(-1)).toEqual(
    expect.objectContaining({
      title: 'Recovered',
      host: 'remote-vm',
      cwd: '/srv/new-repo',
      warp: 'w1',
    }),
  );
});

it('keeps New Thread visible from Choose folder… when discarding the only remote thread leaves no local workspace', async () => {
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'remote-vm', id: 'remote-id', state: 'connected' }],
    config: { defaultHost: 'remote-vm', hosts: [{ name: 'remote-vm' }] },
  };
  initialThreads = [];
  config = { ...defaultConfig, defaultWorkspace: '' };
  await start();
  const held = heldCreate();
  await pressNewThread();
  await held.refuse(new Error('opening workspace /srv/gone: no such folder'));
  const alert = container.querySelector('.composer-error[role="alert"]')!;
  const choose = [...alert.querySelectorAll('button')].find(
    (b) => b.textContent === 'Choose folder…',
  )!;
  await act(async () => choose.click());
  await act(async () => {});
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
});

it('opens New Thread with the warp preselected instead of substituting defaultWorkspace while a warp’s setup is pending', async () => {
  hostedWarps.push({ id: 'w-pending', name: 'Pending', color: 0 });
  knownProjects = [{ root: '/tmp/project-a', name: 'project-a' }];
  initialThreads = [
    thread('selected', {
      host: 'self',
      cwd: '/tmp/project-a',
      warp: 'w-pending',
      setup: { state: 'preparing', detail: 'Creating worktree' },
    }),
    thread('other', { host: 'self', cwd: '/tmp/project-b', warp: null }),
  ];
  config = { ...defaultConfig, defaultWorkspace: '/tmp/project-b' };
  await start();
  heldCreate();
  await pressNewThread();
  await act(async () => {});
  // Must NOT silently create in defaultWorkspace (/tmp/project-b) or unrelated thread 'other'.
  expect(createInputs()).toEqual([]);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  const joinWarp = document.querySelector<HTMLInputElement>('input[aria-label="Join warp"]');
  expect(joinWarp?.checked).toBe(true);
});

it('preserves explicit local host and warp in the folder fallback when switching an unused remote thread to this computer', async () => {
  hostedWarps.push({ id: 'w1', name: 'Alpha', color: 0 });
  hostsReply = {
    self: { id: 'self', name: 'ada-mbp' },
    hosts: [{ name: 'remote-vm', id: 'remote-id', state: 'connected' }],
    config: { defaultHost: 'remote-vm', hosts: [{ name: 'remote-vm' }] },
  };
  knownProjects = [{ root: '/tmp/local-repo', name: 'local-repo' }];
  initialThreads = [
    thread('selected', { host: 'remote-id', cwd: '/srv/repo', warp: 'w1', untitled: true }),
  ];
  closableIds = ['selected'];
  config = { ...defaultConfig, defaultWorkspace: '' };
  await start();
  await act(async () => {
    window.dispatchEvent(
      new CustomEvent<NewThreadOn>(NEW_THREAD_ON, { detail: { host: '', thread: 'selected' } }),
    );
  });
  await act(async () => {});
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  const checkedHost = document.querySelector<HTMLButtonElement>(
    '[role="radiogroup"][aria-label="Host"] [role="radio"][aria-checked="true"]',
  );
  expect(checkedHost?.textContent).toContain('ada-mbp');
  const joinWarp = document.querySelector<HTMLInputElement>('input[aria-label="Join warp"]');
  expect(joinWarp?.checked).toBe(true);
});
