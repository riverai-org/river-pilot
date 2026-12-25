// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import {
  SUBTHREADS_FOLD_KEY,
  expandSubthreadAncestors,
  pruneCollapsedSubthreads,
  readCollapsedSubthreads,
  subthreadAncestorIds,
  toggleWarpSubthreads,
  warpSubthreadsState,
  writeCollapsedSubthreads,
} from '../src/sidebarCollapse';
import { threadTree } from '../src/threadTree';
import { defaultConfig, type Config, type NeedsHuman, type Thread } from '../src/types';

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
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async (_id: string, kind: string) =>
    kind === 'import_candidates' ? [] : { prs: [] },
  ),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: vi.fn(() => null) }));
vi.mock('../src/StatusBar', async (original) => {
  const module = await original<typeof import('../src/StatusBar')>();
  return { ...module, StatusBar: vi.fn(() => null) };
});
vi.mock('../src/Settings', () => ({ Settings: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgpt: () => native.chatgpt,
  useSignIn: () => native.chatgpt,
  useChatgptOffered: () => false,
  useDesktopVendorSignIns: () => [],
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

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

let seq = 1;
function rowEntry(tbl: string, key: string, thread: string, row: Record<string, unknown> | null) {
  return { tbl, key, thread, seq: ++seq, row };
}

function makeStorage(initial: [string, string][] = []) {
  const map = new Map<string, string>(initial);
  const proxy = new Proxy(
    {
      get length() {
        return map.size;
      },
      key: (index: number) => [...map.keys()][index] ?? null,
      getItem: (key: string) => map.get(key) ?? null,
      setItem: (key: string, value: string) => {
        map.set(key, String(value));
      },
      removeItem: (key: string) => {
        map.delete(key);
      },
      clear: () => {
        map.clear();
      },
    },
    {
      ownKeys: () => [...map.keys()],
      getOwnPropertyDescriptor: (_target, prop) =>
        typeof prop === 'string' && map.has(prop)
          ? { enumerable: true, configurable: true, value: map.get(prop) }
          : undefined,
    },
  );
  return { map, proxy };
}

describe('sidebarCollapse helpers', () => {
  it('reads, writes, clears, and recovers from corrupt localStorage values', () => {
    const { map, proxy } = makeStorage();
    expect([...readCollapsedSubthreads(proxy)]).toEqual([]);

    writeCollapsedSubthreads(new Set(['a', 'b']), proxy);
    expect(map.get(SUBTHREADS_FOLD_KEY)).toBe('["a","b"]');
    expect([...readCollapsedSubthreads(proxy)]).toEqual(['a', 'b']);

    writeCollapsedSubthreads(new Set(), proxy);
    expect(map.has(SUBTHREADS_FOLD_KEY)).toBe(false);

    map.set(SUBTHREADS_FOLD_KEY, '{not valid json');
    expect([...readCollapsedSubthreads(proxy)]).toEqual([]);

    map.set(SUBTHREADS_FOLD_KEY, JSON.stringify(['keep', '', 42, null]));
    expect([...readCollapsedSubthreads(proxy)]).toEqual(['keep']);
  });

  it('prunes stale IDs while keeping referential identity when everything is still live', () => {
    const current = new Set(['a', 'b']);
    const unchanged = pruneCollapsedSubthreads(current, new Set(['a', 'b', 'c']));
    expect(unchanged).toBe(current);

    const pruned = pruneCollapsedSubthreads(current, new Set(['b', 'c']));
    expect(pruned).not.toBe(current);
    expect([...pruned]).toEqual(['b']);
  });

  it('walks multi-level ancestors including reviewer authors and stops on cycles', () => {
    const threads = [
      thread('grandparent', { warp: 'w' }),
      thread('parent', { parent: 'grandparent', warp: 'w' }),
      thread('child', { parent: 'parent', warp: 'w' }),
      thread('reviewer', {
        warp: 'w',
        role: { kind: 'reviewer', author: 'child' },
      }),
      thread('cycle-a', { parent: 'cycle-b' }),
      thread('cycle-b', { parent: 'cycle-a' }),
    ];
    const byId = new Map(threads.map((t) => [t.id, t]));

    expect(subthreadAncestorIds(byId, 'reviewer')).toEqual(['child', 'parent', 'grandparent']);
    expect(subthreadAncestorIds(byId, 'grandparent')).toEqual([]);
    expect(subthreadAncestorIds(byId, 'cycle-a')).toEqual(['cycle-b']);

    const collapsed = new Set(['grandparent', 'parent', 'unrelated']);
    const expanded = expandSubthreadAncestors(collapsed, byId, 'child');
    expect([...expanded]).toEqual(['unrelated']);
    expect(expandSubthreadAncestors(expanded, byId, 'child')).toBe(expanded);
  });

  it('computes warp subthread collapse state and cooperates with individual toggles', () => {
    const branches = threadTree([
      thread('root-a', { warp: 'w', position: 0 }),
      thread('child-a1', { parent: 'root-a', warp: 'w', position: 1 }),
      thread('grand-a1', { parent: 'child-a1', warp: 'w', position: 2 }),
      thread('root-b', { warp: 'w', position: 3 }),
      thread('child-b1', { parent: 'root-b', warp: 'w', position: 4 }),
      thread('leaf', { warp: 'w', position: 5 }),
    ]);

    // Initially all expanded.
    let collapsed: ReadonlySet<string> = new Set();
    expect(warpSubthreadsState(branches, 'root-a', collapsed)).toMatchObject({
      hasSubthreads: true,
      allCollapsed: false,
      topParents: ['root-a', 'root-b'],
      allParents: ['root-a', 'child-a1', 'root-b'],
    });

    // Partially collapsed (root-a collapsed individually): warp button still collapses remaining.
    collapsed = new Set(['root-a']);
    expect(warpSubthreadsState(branches, 'root-a', collapsed).allCollapsed).toBe(false);
    collapsed = toggleWarpSubthreads(collapsed, branches, 'root-a');
    expect([...collapsed].sort()).toEqual(['root-a', 'root-b']);
    expect(warpSubthreadsState(branches, 'root-a', collapsed).allCollapsed).toBe(true);

    // Expanding from all-collapsed expands every level including nested child-a1.
    collapsed = new Set(['root-a', 'child-a1', 'root-b']);
    collapsed = toggleWarpSubthreads(collapsed, branches, 'root-a');
    expect([...collapsed]).toEqual([]);
    expect(warpSubthreadsState(branches, 'root-a', collapsed).allCollapsed).toBe(false);

    // Warp with only top-level threads reports no subthreads.
    const flat = threadTree([thread('only-a', { warp: 'w' }), thread('only-b', { warp: 'w' })]);
    expect(warpSubthreadsState(flat, 'only-a', new Set()).hasSubthreads).toBe(false);
  });
});

describe('Sidebar subthread & warp collapse UI', () => {
  let container: HTMLDivElement;
  let root: Root;
  let storageMap: Map<string, string>;
  let pendingLink: string | null = null;

  async function mountApp(
    threads: Thread[],
    warps: { id: string; name: string; color: number }[],
    configPatch: Partial<Config> = {},
  ) {
    native.invoke.mockImplementation((command, args) => {
      if (command === 'snapshot') {
        return Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project', ...configPatch },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
        });
      }
      if (command === 'rows') {
        return Promise.resolve({
          entries: [
            ...threads.map((t) => rowEntry('threads', t.id, t.id, { id: t.id, body: t })),
            ...warps.map((warp) => rowEntry('warps', warp.id, '', { id: warp.id, body: warp })),
          ],
          through: seq,
        });
      }
      if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
      if (command === 'tail_from') return Promise.resolve();
      if (command === 'transcript_page')
        return Promise.resolve({ threadId: args?.threadId, items: [], before: null });
      if (command === 'sign_in_status') return Promise.resolve({ ready: true });
      if (command === 'frontend_loaded') return Promise.resolve();
      if (command === 'backend' && args?.method === 'hosts') {
        return Promise.resolve({
          self: { id: 'self', name: 'local-mac' },
          hosts: [],
          config: { defaultHost: '', hosts: [] },
        });
      }
      if (command === 'take_link') {
        const next = pendingLink;
        pendingLink = null;
        return Promise.resolve(next);
      }
      if (
        command === 'attach_sync_progress' ||
        command === 'attach_badge' ||
        command === 'attach_resumed' ||
        command === 'set_menu_keys' ||
        command === 'set_thread_menu' ||
        command === 'set_tray_state' ||
        command === 'page_preview_delete_thread' ||
        command === 'take_notification_target' ||
        command === 'app_notices' ||
        command === 'swipe_between_pages' ||
        command === 'usage_track'
      ) {
        return Promise.resolve(null);
      }
      if (command === 'usage_state')
        return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
      return Promise.resolve(null);
    });

    await act(async () => {
      root.render(<App />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  function emitRow(entry: ReturnType<typeof rowEntry>) {
    const listener = native.listeners.get('river-pilot-rows');
    listener!({ payload: { entries: [entry], through: entry.seq } });
  }

  function subthreadToggle(id: string) {
    return container.querySelector<HTMLButtonElement>(
      `[data-thread="${id}"] .thread-subthreads-toggle`,
    );
  }

  async function openWarpContextMenu(warpId: string) {
    const header = container.querySelector<HTMLElement>(`[data-warp="${warpId}"] .warp-header`)!;
    await act(async () => {
      header.dispatchEvent(
        new MouseEvent('contextmenu', {
          bubbles: true,
          cancelable: true,
          clientX: 20,
          clientY: 20,
        }),
      );
    });
    return [
      ...document.body.querySelectorAll<HTMLButtonElement>('.context-menu [role="menuitem"]'),
    ];
  }

  function isSubtreeHidden(parentId: string) {
    const family = container
      .querySelector<HTMLElement>(`[data-thread="${parentId}"]`)
      ?.closest<HTMLElement>('.thread-family');
    const group = family?.querySelector<HTMLElement>(':scope > .delegated-threads');
    return family?.dataset.subthreadsCollapsed === 'true' && group?.style.display === 'none';
  }

  beforeEach(() => {
    seq = 1;
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    sessionStorage.clear();
    const storage = makeStorage([['river-pilot-selected', 'root-a']]);
    storageMap = storage.map;
    vi.stubGlobal('localStorage', storage.proxy);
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
    Element.prototype.scrollIntoView = vi.fn();
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    native.listeners.clear();
    vi.clearAllMocks();
    vi.unstubAllGlobals();
  });

  it('collapses and expands nested per-agent subtrees without stealing thread selection, and rolls up Needs you badges', async () => {
    await mountApp(
      [
        thread('root-a', { title: 'Captain', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Worker', parent: 'root-a', warp: 'alpha', position: 1 }),
        thread('grand-a', { title: 'Helper', parent: 'child-a', warp: 'alpha', position: 2 }),
        thread('leaf-a', { title: 'Solo', warp: 'alpha', position: 3 }),
      ],
      [{ id: 'alpha', name: 'Alpha', color: 1 }],
    );

    // Parents with children get the toggle; leaf threads do not.
    expect(subthreadToggle('root-a')).not.toBeNull();
    expect(subthreadToggle('child-a')).not.toBeNull();
    expect(subthreadToggle('grand-a')).toBeNull();
    expect(subthreadToggle('leaf-a')).toBeNull();
    expect(subthreadToggle('root-a')?.getAttribute('aria-expanded')).toBe('true');

    // Emit a Needs-you item on the grandchild.
    const need: NeedsHuman = {
      id: 'item:grand-a:q1',
      dismissed: false,
      version: '1',
      kind: 'question',
      itemId: 'q1',
      title: 'Need decision',
      url: 'thread:grand-a',
      threadId: 'grand-a',
      threadTitle: 'Helper',
      since: '2026-12-07T00:00:00Z',
    };
    await act(async () => {
      native.listeners.get('river-pilot-needs-human')!({ payload: [need] });
    });
    expect(container.querySelector('[data-thread="root-a"] .thread-needs-human')).toBeNull();
    expect(
      container.querySelector('[data-thread="grand-a"] .thread-needs-human')?.textContent,
    ).toBe('1');

    // Select leaf-a first, then click root-a's collapse toggle: selection stays on leaf-a.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="leaf-a"] .thread-select')!.click();
    });
    expect(container.querySelector('[data-thread="leaf-a"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Collapse nested child-a first (hides grand-a).
    await act(async () => {
      subthreadToggle('child-a')!.click();
    });
    expect(isSubtreeHidden('child-a')).toBe(true);
    expect(subthreadToggle('child-a')?.getAttribute('aria-expanded')).toBe('false');
    expect(subthreadToggle('child-a')?.querySelector('.thread-subthreads-count')?.textContent).toBe(
      '1',
    );
    expect(
      container.querySelector('[data-thread="child-a"] .thread-needs-human')?.textContent,
    ).toBe('1');

    // Collapse root-a (hides both child-a and grand-a, count = 2, rolls up Needs badge onto root-a).
    await act(async () => {
      subthreadToggle('root-a')!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(subthreadToggle('root-a')?.getAttribute('aria-expanded')).toBe('false');
    expect(subthreadToggle('root-a')?.querySelector('.thread-subthreads-count')?.textContent).toBe(
      '2',
    );
    // Selection was NOT stolen by clicking the collapse button.
    expect(container.querySelector('[data-thread="leaf-a"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Rolled-up Needs-you badge on root-a expands root-a when clicked (since root-a has no own needs).
    const rolledBadge = container.querySelector<HTMLButtonElement>(
      '[data-thread="root-a"] .thread-needs-human',
    );
    expect(rolledBadge?.textContent).toBe('1');
    expect(rolledBadge?.getAttribute('title')).toBe('1 needs you in subthreads · Expand');
    await act(async () => {
      rolledBadge!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(false);
    // Nested child-a kept its own collapsed state until expanded.
    expect(isSubtreeHidden('child-a')).toBe(true);
    expect(container.querySelector('[data-thread="root-a"] .thread-needs-human')).toBeNull();
  });

  it('collapses and expands all non-top-level threads via the warp right-click context menu without adding a header button', async () => {
    await mountApp(
      [
        thread('root-a', { title: 'Lead A', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Sub A', parent: 'root-a', warp: 'alpha', position: 1 }),
        thread('grand-a', { title: 'Grand A', parent: 'child-a', warp: 'alpha', position: 2 }),
        thread('root-b', { title: 'Lead B', warp: 'alpha', position: 3 }),
        thread('child-b', { title: 'Sub B', parent: 'root-b', warp: 'alpha', position: 4 }),
        thread('flat-1', { title: 'Flat 1', warp: 'beta', position: 5 }),
      ],
      [
        { id: 'alpha', name: 'Alpha', color: 1 },
        { id: 'beta', name: 'Beta', color: 2 },
      ],
    );

    // Warp headers stay clean: no extra subthreads button is rendered in either warp header.
    expect(container.querySelector('.warp-subthreads-toggle')).toBeNull();
    expect(container.querySelectorAll('[data-warp="alpha"] .warp-header button')).toHaveLength(2);

    // Flat warp context menu only has Edit warp… and Dissolve.
    const betaItems = await openWarpContextMenu('beta');
    expect(betaItems.map((item) => item.textContent?.trim())).toEqual(['Edit warp…', 'Dissolve']);

    // Warp with subthreads includes Collapse all subthreads.
    let alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems.map((item) => item.textContent?.trim())).toEqual([
      'Collapse all subthreads',
      'Edit warp…',
      'Dissolve',
    ]);

    // Collapse one parent individually: warp context menu still offers Collapse all subthreads.
    await act(async () => {
      subthreadToggle('root-a')!.click();
    });
    alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems[0]?.textContent?.trim()).toBe('Collapse all subthreads');

    // Collapse the remaining parent individually: warp context menu flips to Expand all subthreads.
    await act(async () => {
      subthreadToggle('root-b')!.click();
    });
    alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems[0]?.textContent?.trim()).toBe('Expand all subthreads');

    // Expand one individually: warp context menu flips back to Collapse all subthreads.
    await act(async () => {
      subthreadToggle('root-b')!.click();
    });
    alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems[0]?.textContent?.trim()).toBe('Collapse all subthreads');

    // Click Collapse all subthreads while partially collapsed: collapses remaining top-level parents.
    await act(async () => {
      alphaItems[0]!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(isSubtreeHidden('root-b')).toBe(true);
    // Top-level rows remain visible.
    expect(
      container
        .querySelector<HTMLElement>('[data-thread="root-a"]')
        ?.closest<HTMLElement>('.thread-family')?.style.display,
    ).not.toBe('none');
    expect(
      container
        .querySelector<HTMLElement>('[data-thread="root-b"]')
        ?.closest<HTMLElement>('.thread-family')?.style.display,
    ).not.toBe('none');

    // Right-click again and click Expand all subthreads: expands all subthreads (including nested).
    alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems[0]?.textContent?.trim()).toBe('Expand all subthreads');
    await act(async () => {
      alphaItems[0]!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(false);
    expect(isSubtreeHidden('child-a')).toBe(false);
    expect(isSubtreeHidden('root-b')).toBe(false);

    // Invoking Collapse all subthreads on a whole-collapsed warp unfolds the warp to top-level rows.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-warp="alpha"] .warp-toggle')!.click();
    });
    expect(container.querySelector('[data-warp="alpha"]')?.getAttribute('data-collapsed')).toBe(
      'true',
    );
    alphaItems = await openWarpContextMenu('alpha');
    expect(alphaItems[0]?.textContent?.trim()).toBe('Collapse all subthreads');
    await act(async () => {
      alphaItems[0]!.click();
    });
    expect(container.querySelector('[data-warp="alpha"]')?.getAttribute('data-collapsed')).toBe(
      'false',
    );
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(isSubtreeHidden('root-b')).toBe(true);
  });

  it('persists collapsed subthreads in localStorage across restarts and prunes stale IDs', async () => {
    storageMap.set(SUBTHREADS_FOLD_KEY, JSON.stringify(['root-a', 'deleted-stale-id']));

    await mountApp(
      [
        thread('root-a', { title: 'Lead A', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Sub A', parent: 'root-a', warp: 'alpha', position: 1 }),
        thread('root-b', { title: 'Lead B', warp: 'alpha', position: 2 }),
        thread('child-b', { title: 'Sub B', parent: 'root-b', warp: 'alpha', position: 3 }),
      ],
      [{ id: 'alpha', name: 'Alpha', color: 1 }],
    );

    // Restored root-a as collapsed and pruned deleted-stale-id from localStorage.
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(isSubtreeHidden('root-b')).toBe(false);
    expect(JSON.parse(storageMap.get(SUBTHREADS_FOLD_KEY)!)).toEqual(['root-a']);

    // Collapse root-b too and verify storage updates.
    await act(async () => {
      subthreadToggle('root-b')!.click();
    });
    expect(JSON.parse(storageMap.get(SUBTHREADS_FOLD_KEY)!).sort()).toEqual(['root-a', 'root-b']);

    // Delete root-a from the host snapshot: its ID is pruned cleanly.
    await act(async () => {
      emitRow(rowEntry('threads', 'root-a', 'root-a', null));
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    });
    expect(JSON.parse(storageMap.get(SUBTHREADS_FOLD_KEY)!)).toEqual(['root-b']);

    // Unmount and remount: root-b stays collapsed.
    await act(async () => root.unmount());
    root = createRoot(container);
    await mountApp(
      [
        thread('root-b', { title: 'Lead B', warp: 'alpha', position: 2 }),
        thread('child-b', { title: 'Sub B', parent: 'root-b', warp: 'alpha', position: 3 }),
      ],
      [{ id: 'alpha', name: 'Alpha', color: 1 }],
    );
    expect(isSubtreeHidden('root-b')).toBe(true);
  });

  it('skips hidden rows during keyboard navigation (ArrowDown/ArrowUp/j/k) and supports Left/Right fold keys', async () => {
    await mountApp(
      [
        thread('root-a', { title: 'Lead A', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Sub A', parent: 'root-a', warp: 'alpha', position: 1 }),
        thread('root-b', { title: 'Lead B', warp: 'alpha', position: 2 }),
        thread('beta-1', { title: 'Beta 1', warp: 'beta', position: 3 }),
        thread('gamma-1', { title: 'Gamma 1', warp: 'gamma', position: 4 }),
      ],
      [
        { id: 'alpha', name: 'Alpha', color: 1 },
        { id: 'beta', name: 'Beta', color: 2 },
        { id: 'gamma', name: 'Gamma', color: 3 },
      ],
    );

    // Collapse root-a's subthreads AND collapse the whole beta warp.
    await act(async () => {
      subthreadToggle('root-a')!.click();
      container.querySelector<HTMLButtonElement>('[data-warp="beta"] .warp-toggle')!.click();
    });

    const nav = container.querySelector<HTMLElement>('nav[aria-label="Threads"]')!;
    const selectBtn = (id: string) =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!;
    const press = (key: string, target: HTMLElement = document.activeElement as HTMLElement) =>
      act(async () => {
        target.dispatchEvent(
          new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }),
        );
      });

    selectBtn('root-a').focus();
    expect(document.activeElement).toBe(selectBtn('root-a'));

    // ArrowDown skips collapsed child-a and lands on root-b.
    await press('ArrowDown');
    expect(document.activeElement).toBe(selectBtn('root-b'));

    // 'j' skips collapsed warp beta (beta-1) and lands on gamma-1.
    await press('j');
    expect(document.activeElement).toBe(selectBtn('gamma-1'));

    // 'k' moves back to root-b (skipping beta-1).
    await press('k');
    expect(document.activeElement).toBe(selectBtn('root-b'));

    // ArrowUp moves back to root-a (skipping child-a).
    await press('ArrowUp');
    expect(document.activeElement).toBe(selectBtn('root-a'));

    // ArrowRight expands root-a's subthreads, then ArrowDown visits child-a!
    await press('ArrowRight');
    expect(isSubtreeHidden('root-a')).toBe(false);
    await press('ArrowDown');
    expect(document.activeElement).toBe(selectBtn('child-a'));

    // ArrowLeft from child-a moves focus to parent root-a; ArrowLeft again collapses root-a.
    await press('ArrowLeft');
    expect(document.activeElement).toBe(selectBtn('root-a'));
    await press('ArrowLeft');
    expect(isSubtreeHidden('root-a')).toBe(true);

    // Inline rename input is not hijacked by j/k or arrow keys.
    await act(async () => {
      selectBtn('root-a').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    const renameInput = nav.querySelector<HTMLInputElement>('input.rename')!;
    expect(renameInput).not.toBeNull();
    renameInput.focus();
    await press('j', renameInput);
    expect(document.activeElement).toBe(renameInput);
  });

  it('auto-expands collapsed ancestors on deep-link / Cmd+K selection, while keeping collapse when collapsing an already-selected child', async () => {
    await mountApp(
      [
        thread('root-a', { title: 'Captain', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Worker', parent: 'root-a', warp: 'alpha', position: 1 }),
        thread('grand-a', {
          title: 'Target Helper',
          parent: 'child-a',
          warp: 'alpha',
          position: 2,
        }),
        thread('other', { title: 'Other Thread', warp: 'beta', position: 3 }),
      ],
      [
        { id: 'alpha', name: 'Alpha', color: 1 },
        { id: 'beta', name: 'Beta', color: 2 },
      ],
    );

    // Switch to 'other', collapse child-a, root-a, AND whole warp alpha.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click();
    });
    await act(async () => {
      subthreadToggle('child-a')!.click();
      subthreadToggle('root-a')!.click();
      container.querySelector<HTMLButtonElement>('[data-warp="alpha"] .warp-toggle')!.click();
    });
    expect(container.querySelector('[data-warp="alpha"]')?.getAttribute('data-collapsed')).toBe(
      'true',
    );
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(isSubtreeHidden('child-a')).toBe(true);

    // Deep-link directly to grand-a: expands warp alpha, root-a, AND child-a!
    pendingLink = 'river-pilot://thread/grand-a';
    await act(async () => {
      native.listeners.get('river-pilot-open-link')!({ payload: null });
      await Promise.resolve();
    });
    expect(container.querySelector('[data-warp="alpha"]')?.getAttribute('data-collapsed')).toBe(
      'false',
    );
    expect(isSubtreeHidden('root-a')).toBe(false);
    expect(isSubtreeHidden('child-a')).toBe(false);
    expect(container.querySelector('[data-thread="grand-a"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Collapsing root-a while grand-a is ALREADY selected must keep root-a collapsed!
    await act(async () => {
      subthreadToggle('root-a')!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(container.querySelector('[data-thread="grand-a"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Switch away to 'other', collapse child-a too, then select grand-a via Command Palette (Cmd+K).
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click();
    });
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true, cancelable: true }),
      );
    });
    const paletteInput = document.body.querySelector<HTMLInputElement>('.commands input');
    expect(paletteInput).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(paletteInput, 'Target Helper');
      paletteInput!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      paletteInput!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
    });
    expect(isSubtreeHidden('root-a')).toBe(false);
    expect(container.querySelector('[data-thread="grand-a"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Switch back to 'other', collapse root-a again, and open grand-a via sidebar search.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click();
    });
    await act(async () => {
      subthreadToggle('root-a')!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(true);

    const searchInput = container.querySelector<HTMLInputElement>(
      'input[aria-label="Search threads"]',
    )!;
    expect(searchInput).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(searchInput, 'Target Helper');
      searchInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const matchButton = container.querySelector<HTMLButtonElement>('[data-match-thread="grand-a"]');
    expect(matchButton).not.toBeNull();
    await act(async () => {
      matchButton!.click();
    });
    // Clear search to return to the sidebar tree: root-a is expanded and grand-a is selected.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(searchInput, '');
      searchInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(isSubtreeHidden('root-a')).toBe(false);
    expect(container.querySelector('[data-thread="grand-a"]')?.classList.contains('selected')).toBe(
      true,
    );
  });

  it('preserves saved collapse preferences when startup fails and restores them after recovery', async () => {
    storageMap.set(SUBTHREADS_FOLD_KEY, JSON.stringify(['root-a']));

    native.invoke.mockImplementation((command) => {
      if (command === 'snapshot' || command === 'rows') {
        return Promise.reject(new Error('daemon unavailable'));
      }
      return Promise.resolve(null);
    });

    await act(async () => {
      root.render(<App />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    // Startup failed (`loaded === false`): saved collapse preferences must not be pruned.
    expect(storageMap.get(SUBTHREADS_FOLD_KEY)).toBe('["root-a"]');

    // A later successful startup restores the collapsed state cleanly.
    await act(async () => root.unmount());
    root = createRoot(container);
    await mountApp(
      [
        thread('root-a', { title: 'Captain', warp: 'alpha', position: 0 }),
        thread('child-a', { title: 'Worker', parent: 'root-a', warp: 'alpha', position: 1 }),
      ],
      [{ id: 'alpha', name: 'Alpha', color: 1 }],
    );
    expect(isSubtreeHidden('root-a')).toBe(true);
  });

  it('reveals collapsed descendants and their Needs-you badges when their parent enters split view, and restores collapse on unsplit', async () => {
    // Parent outside any warp so there is no warp header button either.
    await mountApp(
      [
        thread('root-a', { title: 'Solo Captain', warp: null, position: 0 }),
        thread('child-a', { title: 'Worker', parent: 'root-a', warp: null, position: 1 }),
        thread('other', { title: 'Other', warp: null, position: 2 }),
      ],
      [],
    );

    const need: NeedsHuman = {
      id: 'item:child-a:q1',
      dismissed: false,
      version: '1',
      kind: 'question',
      itemId: 'q1',
      title: 'Need decision',
      url: 'thread:child-a',
      threadId: 'child-a',
      threadTitle: 'Worker',
      since: '2026-12-07T00:00:00Z',
    };
    await act(async () => {
      native.listeners.get('river-pilot-needs-human')!({ payload: [need] });
    });

    // Visit other then root-a so toggle_split pairs root-a with other, then collapse root-a.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click();
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="root-a"] .thread-select')!.click();
    });
    await act(async () => {
      subthreadToggle('root-a')!.click();
    });
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(container.querySelector('[data-thread="root-a"] .thread-needs-human')?.textContent).toBe(
      '1',
    );

    // Open split view (Cmd+Alt+V): root-a becomes a split pair row and reveals child-a + its badge.
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'v',
          code: 'KeyV',
          metaKey: true,
          altKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(container.querySelector('.thread-row.split-pair')).not.toBeNull();
    expect(isSubtreeHidden('root-a')).toBe(false);
    expect(
      container.querySelector('[data-thread="child-a"] .thread-needs-human')?.textContent,
    ).toBe('1');

    // Unsplit: root-a regains its disclosure toggle and saved collapsed state.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.split-unsplit')!.click();
    });
    expect(container.querySelector('.thread-row.split-pair')).toBeNull();
    expect(isSubtreeHidden('root-a')).toBe(true);
    expect(subthreadToggle('root-a')?.getAttribute('aria-expanded')).toBe('false');
    expect(container.querySelector('[data-thread="root-a"] .thread-needs-human')?.textContent).toBe(
      '1',
    );
  });
});
