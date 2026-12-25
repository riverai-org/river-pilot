// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { applyBatch, emptyRows, snapshotOf } from '../src/rows';
import {
  createChiefInfoSelector,
  createDirectorySelector,
  createHadChiefSelector,
  createThreadIdsSelector,
  createThreadTreeCache,
  createTitlesSelector,
  createWarpActivityCache,
} from '../src/sidebarSelectors';
import { defaultConfig, type Config, type Snapshot, type Thread, type Warp } from '../src/types';
import { OPEN_WORKSPACE_DOCUMENT } from '../src/workspace';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
  labelRenders: new Map<string, number>(),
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
vi.mock('../src/ThreadLabel', async (original) => {
  const actual = await original<typeof import('../src/ThreadLabel')>();
  return {
    ...actual,
    ThreadLabel: (props: Parameters<typeof actual.ThreadLabel>[0]) => {
      native.labelRenders.set(props.thread.id, (native.labelRenders.get(props.thread.id) ?? 0) + 1);
      return actual.ThreadLabel(props);
    },
  };
});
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

function makeThread(id: string, patch: Partial<Thread> = {}): Thread {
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

function makeSnapshot(threads: Thread[]): Snapshot {
  return {
    threads,
    items: [],
    queued: [],
    alerts: {},
    activity: {},
    inboxPending: {},
    needsHuman: [],
    repoUrls: {},
  };
}

describe('incremental sidebar selectors & caches at 1,901-thread scale', () => {
  it('preserves referential identity for titles, ids, directory, tree branches, and warp activity on non-structural ticks', () => {
    const threads: Thread[] = [];
    for (let i = 0; i < 205; i++) {
      threads.push(
        makeThread(`active-${i}`, {
          title: `Active ${i}`,
          placement: 'active',
          warp: `warp-${i % 22}`,
          position: i,
          status: i % 10 === 0 ? 'running' : 'idle',
          delegate: i === 0,
        }),
      );
    }
    for (let i = 0; i < 15; i++) {
      threads.push(
        makeThread(`backlog-${i}`, {
          title: `Backlog ${i}`,
          placement: 'backlog',
          warp: null,
          position: 300 + i,
        }),
      );
    }
    for (let i = 0; i < 1681; i++) {
      threads.push(
        makeThread(`retired-${i}`, {
          title: `Retired ${i}`,
          placement: 'retired',
          warp: `warp-${i % 22}`,
          position: 500 + i,
        }),
      );
    }
    expect(threads).toHaveLength(1901);

    const selectTitles = createTitlesSelector();
    const selectIds = createThreadIdsSelector();
    const selectDirectory = createDirectorySelector();
    const selectChief = createChiefInfoSelector();
    const selectHadChief = createHadChiefSelector();
    const treeCache = createThreadTreeCache();
    const activityCache = createWarpActivityCache();

    const snap0 = makeSnapshot(threads);
    const titles0 = selectTitles(snap0);
    const ids0 = selectIds(snap0);
    const dir0 = selectDirectory(snap0);
    const chief0 = selectChief(snap0);
    const hadChief0 = selectHadChief(snap0);
    const tree0 = treeCache.get(snap0.threads, undefined, false);
    const act0 = activityCache.get(snap0.threads);

    expect(tree0.activeRoots).toHaveLength(205);
    expect(tree0.backlogRoots).toHaveLength(15);
    expect(tree0.retiredRootCount).toBe(1681);

    // Tick active-10 (already running): only runningTools & lastUsedAt change.
    const nextThreads = threads.slice();
    nextThreads[10] = {
      ...threads[10],
      runningTools: ['bash'],
      lastUsedAt: '2026-12-25T01:00:00Z',
    };
    const snap1 = makeSnapshot(nextThreads);

    expect(selectTitles(snap1)).toBe(titles0);
    expect(selectIds(snap1)).toBe(ids0);
    expect(selectDirectory(snap1)).toBe(dir0);
    expect(selectChief(snap1)).toBe(chief0);
    expect(selectHadChief(snap1)).toBe(hadChief0);

    const tree1 = treeCache.get(snap1.threads, undefined, false);
    expect(tree1.activeRoots[10]).not.toBe(tree0.activeRoots[10]);
    expect(tree1.activeRoots[10].thread.runningTools).toEqual(['bash']);
    for (let i = 0; i < 205; i++) {
      if (i !== 10) expect(tree1.activeRoots[i]).toBe(tree0.activeRoots[i]);
    }
    expect(tree1.backlogRoots).toBe(tree0.backlogRoots);
    expect(tree1.retiredRoots).toBe(tree0.retiredRoots);

    // Warp activity map keeps exact reference because active-10 stayed running.
    const act1 = activityCache.get(snap1.threads);
    expect(act1).toBe(act0);

    // Flip active-1 from idle -> running: only warp-1's activity object changes.
    const flipThreads = nextThreads.slice();
    flipThreads[1] = { ...nextThreads[1], status: 'running' };
    const act2 = activityCache.get(flipThreads);
    expect(act2).not.toBe(act1);
    expect(act2.get('warp-1')).not.toBe(act1.get('warp-1'));
    expect(act2.get('warp-1')?.running).toBe((act1.get('warp-1')?.running ?? 0) + 1);
    for (let w = 0; w < 22; w++) {
      if (w !== 1) expect(act2.get(`warp-${w}`)).toBe(act1.get(`warp-${w}`));
    }

    // Non-structural tick on a retired thread while retired is collapsed:
    // activeRoots, backlogRoots, and retiredRoots stay identical until retired opens.
    const retiredTickThreads = flipThreads.slice();
    const retiredIdx = 220;
    retiredTickThreads[retiredIdx] = {
      ...flipThreads[retiredIdx],
      title: 'Retired Renamed',
    };
    const tree2Before = treeCache.get(flipThreads, undefined, false);
    const tree2After = treeCache.get(retiredTickThreads, undefined, false);
    expect(tree2After.activeRoots).toBe(tree2Before.activeRoots);
    expect(tree2After.backlogRoots).toBe(tree2Before.backlogRoots);
    expect(tree2After.retiredRoots).toBe(tree2Before.retiredRoots);

    // Opening Retired flushes the deferred retired update cleanly.
    const tree2Opened = treeCache.get(retiredTickThreads, undefined, true);
    expect(tree2Opened.retiredRoots[0].thread.title).toBe('Retired Renamed');

    // Structural change (adding 1 thread) reuses untouched branches bottom-up.
    const addedThreads = [
      ...retiredTickThreads,
      makeThread('active-new', {
        title: 'New',
        placement: 'active',
        warp: 'warp-0',
        position: 999,
      }),
    ];
    const tree3 = treeCache.get(addedThreads, undefined, true);
    expect(tree3.activeRoots).toHaveLength(206);
    for (let i = 0; i < 205; i++) {
      expect(tree3.activeRoots[i]).toBe(tree2Opened.activeRoots[i]);
    }
  });
});

describe('SidebarThreads memoization, applyRows coalescing, and smooth thread switch', () => {
  let container: HTMLDivElement;
  let root: Root;
  let seq = 1;
  let storageMap: Map<string, string>;

  const rowEntry = (
    tbl: string,
    key: string,
    threadId: string,
    row: Record<string, unknown> | null,
  ) => ({
    tbl,
    key,
    thread: threadId,
    seq: ++seq,
    row,
  });

  async function mountApp(threads: Thread[], warps: Warp[], selectedId: string) {
    storageMap.set('river-pilot-selected', selectedId);
    const config: Config = {
      ...defaultConfig,
      defaultWorkspace: '/tmp/project',
      sidebar: { foldIdle: false },
    };
    const snapshot = {
      threads,
      warps,
      items: [],
      queued: [],
      alerts: {},
      activity: {},
      inboxPending: {},
      needsHuman: [],
      repoUrls: {},
      config,
      configPath: '/tmp/config.toml',
      home: '/tmp',
      welcome: { dismissed: true, threadId: '' },
      notices: [],
    };
    native.invoke.mockImplementation(async (command: string) => {
      if (command === 'snapshot') return snapshot;
      if (command === 'rows') {
        return {
          entries: [
            ...threads.map((t) => rowEntry('threads', t.id, t.id, { id: t.id, body: t })),
            ...warps.map((w) => rowEntry('warps', w.id, '', { id: w.id, body: w })),
          ],
          through: seq,
          generation: 'gen-1',
        };
      }
      if (command === 'views') return { outstandingRequests: [], closable: [] };
      if (command === 'tail_from') return null;
      if (command === 'hosts') return { self: 'local', hosts: [] };
      if (command === 'attach_state') return { state: 'connected', capabilities: [] };
      if (command === 'transcript_turns')
        return { entries: [], before: null, through: 0, total: 0 };
      if (command === 'transcript_page') return { items: [], before: null, total: 0 };
      return null;
    });

    await act(async () => {
      root.render(<App />);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
  }

  beforeEach(() => {
    seq = 1;
    native.invoke.mockReset();
    native.listeners.clear();
    native.labelRenders.clear();
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    storageMap = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      get length() {
        return storageMap.size;
      },
      key: (i: number) => [...storageMap.keys()][i] ?? null,
      getItem: (k: string) => storageMap.get(k) ?? null,
      setItem: (k: string, v: string) => storageMap.set(k, String(v)),
      removeItem: (k: string) => storageMap.delete(k),
      clear: () => storageMap.clear(),
    });
    sessionStorage.clear();
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    vi.stubGlobal('matchMedia', () => ({
      matches: true,
      addEventListener() {},
      removeEventListener() {},
    }));
    vi.stubGlobal('CSS', { escape: (v: string) => v });
    Element.prototype.scrollIntoView = () => {};
    vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('re-renders only the 2 affected rows (old + new selected) when clicking between threads, and 1 row on background ticks', async () => {
    const warps: Warp[] = [
      { id: 'w1', name: 'Warp 1', color: 1 },
      { id: 'w2', name: 'Warp 2', color: 2 },
      { id: 'w3', name: 'Warp 3', color: 3 },
    ];
    const threads: Thread[] = [
      makeThread('lead-1', { title: 'Lead 1', warp: 'w1', position: 0 }),
      makeThread('sub-1', { title: 'Sub 1', parent: 'lead-1', warp: 'w1', position: 1 }),
      makeThread('row-a', { title: 'Row A', warp: 'w1', position: 2 }),
      makeThread('row-b', { title: 'Row B', warp: 'w2', position: 3 }),
      makeThread('row-c', { title: 'Row C', warp: 'w2', position: 4 }),
      makeThread('hidden-row', { title: 'Hidden Row', warp: 'w3', position: 5 }),
    ];
    for (let i = 0; i < 20; i++) {
      threads.push(
        makeThread(`extra-${i}`, {
          title: `Extra ${i}`,
          warp: i % 2 === 0 ? 'w1' : 'w2',
          position: 10 + i,
        }),
      );
    }

    await mountApp(threads, warps, 'row-a');

    // Collapse sub-1 under lead-1 and collapse whole warp w3 so <Activity mode="hidden"> subtrees exist.
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="lead-1"] .thread-subthreads-toggle')!
        .click();
      container.querySelector<HTMLButtonElement>('[data-warp="w3"] .warp-toggle')!.click();
    });
    expect(
      container
        .querySelector('[data-thread="lead-1"]')
        ?.closest('.thread-family')
        ?.getAttribute('data-subthreads-collapsed'),
    ).toBe('true');
    expect(container.querySelector('[data-warp="w3"]')?.getAttribute('data-collapsed')).toBe(
      'true',
    );

    // Clear render counters and click Row B (switching from Row A -> Row B).
    native.labelRenders.clear();
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="row-b"] .thread-select')!.click();
    });

    expect(container.querySelector('[data-thread="row-a"]')?.classList.contains('selected')).toBe(
      false,
    );
    expect(container.querySelector('[data-thread="row-b"]')?.classList.contains('selected')).toBe(
      true,
    );
    expect(
      container.querySelector('[data-thread="row-b"] .thread-select')?.getAttribute('aria-current'),
    ).toBe('page');
    // Composer focus lands on the newly selected thread's composer.
    expect(document.activeElement?.tagName).toBe('TEXTAREA');

    // ONLY old selected (row-a) and new selected (row-b) re-rendered!
    expect(native.labelRenders.get('row-a')).toBe(1);
    expect(native.labelRenders.get('row-b')).toBe(1);
    expect(native.labelRenders.size).toBe(2);

    // Now emit a background status tick on row-c: ONLY row-c re-renders!
    native.labelRenders.clear();
    const rowC = threads.find((t) => t.id === 'row-c')!;
    await act(async () => {
      native.listeners.get('river-pilot-rows')!({
        payload: {
          entries: [
            rowEntry('threads', 'row-c', 'row-c', {
              id: 'row-c',
              body: { ...rowC, status: 'running', runningTools: ['read_file'] },
            }),
          ],
          through: seq,
        },
      });
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    });

    expect(container.querySelector('[data-thread="row-c"]')?.getAttribute('data-status')).toBe(
      'running',
    );
    expect(native.labelRenders.get('row-c')).toBe(1);
    expect(native.labelRenders.size).toBe(1);
  });

  it('coalesces a burst of local river-pilot-rows batches to at most 1 render per animation frame without dropping order or blocking click feedback', async () => {
    const warps: Warp[] = [{ id: 'w1', name: 'Warp 1', color: 1 }];
    const rowA = makeThread('row-a', { title: 'Row A', warp: 'w1', position: 0 });
    const rowB = makeThread('row-b', { title: 'Row B', warp: 'w1', position: 1 });
    await mountApp([rowA, rowB], warps, 'row-a');

    // Stub requestAnimationFrame so we control frame boundaries deterministically.
    const pendingFrames = new Map<number, FrameRequestCallback>();
    let frameId = 0;
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      pendingFrames.set(++frameId, cb);
      return frameId;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => {
      pendingFrames.delete(id);
    });
    const flushFrame = () => {
      const due = [...pendingFrames.values()];
      pendingFrames.clear();
      for (const cb of due) cb(performance.now());
    };

    native.labelRenders.clear();

    // Emit 25 rapid local row batches for row-b in the same frame!
    await act(async () => {
      const listener = native.listeners.get('river-pilot-rows')!;
      for (let i = 1; i <= 25; i++) {
        listener({
          payload: {
            entries: [
              rowEntry('threads', 'row-b', 'row-b', {
                id: 'row-b',
                body: {
                  ...rowB,
                  title: `Row B v${i}`,
                  status: i === 25 ? 'running' : 'idle',
                },
              }),
            ],
            through: seq,
          },
        });
      }
    });

    // Before the animation frame fires, zero redundant renders occurred for row-b's burst.
    expect(native.labelRenders.get('row-b') ?? 0).toBe(0);

    // Clicking Row B still gives synchronous selection feedback even while a row burst is pending!
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="row-b"] .thread-select')!.click();
    });
    expect(container.querySelector('[data-thread="row-b"]')?.classList.contains('selected')).toBe(
      true,
    );

    // Flush the single animation frame: all 25 batches coalesce into 1 render with final state v25!
    native.labelRenders.clear();
    await act(async () => {
      flushFrame();
    });
    expect(native.labelRenders.get('row-b')).toBe(1);
    expect(native.labelRenders.get('row-a') ?? 0).toBe(0);
    expect(container.querySelector('[data-thread="row-b"] .thread-label')?.textContent).toContain(
      'Row B v25',
    );
    expect(container.querySelector('[data-thread="row-b"]')?.getAttribute('data-status')).toBe(
      'running',
    );
  });

  it('preserves manually marked unread state across same-thread document navigation', async () => {
    const warps: Warp[] = [{ id: 'w1', name: 'Warp 1', color: 1 }];
    const rowA = makeThread('row-a', { title: 'Row A', warp: 'w1', position: 0 });
    const rowB = makeThread('row-b', { title: 'Row B', warp: 'w1', position: 1 });
    await mountApp([rowA, rowB], warps, 'row-a');

    // Mark the currently selected thread unread via its context menu.
    await act(async () => {
      container
        .querySelector('[data-thread="row-a"]')!
        .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
    });
    const markUnread = container.querySelector<HTMLButtonElement>(
      '.context-menu [role="menuitem"]',
    )!;
    expect(markUnread.textContent).toBe('Mark as unread');
    await act(async () => markUnread.click());
    expect(container.querySelector('[data-thread="row-a"]')?.getAttribute('data-unread')).toBe(
      'true',
    );

    // Same-thread navigation (opening a workspace document/tab on row-a) must preserve the unread badge.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            tab: { id: 'changes', kind: 'changes' },
            threadId: 'row-a',
          },
        }),
      );
    });
    expect(container.querySelector('[data-thread="row-a"]')?.getAttribute('data-unread')).toBe(
      'true',
    );

    // Switching away to row-b keeps row-a unread and does not carry the override to row-b.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="row-b"] .thread-select')!.click();
    });
    expect(container.querySelector('[data-thread="row-a"]')?.getAttribute('data-unread')).toBe(
      'true',
    );
    expect(
      container.querySelector('[data-thread="row-b"]')?.getAttribute('data-unread'),
    ).toBeNull();
  });

  it('updates only the edited row when a composer draft is created or cleared', async () => {
    const warps: Warp[] = [{ id: 'w1', name: 'Warp 1', color: 1 }];
    const rowA = makeThread('row-a', { title: 'Row A', warp: 'w1', position: 0 });
    const rowB = makeThread('row-b', { title: 'Row B', warp: 'w1', position: 1 });
    await mountApp([rowA, rowB], warps, 'row-a');

    const composer = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect(composer).not.toBeNull();
    const setComposerValue = (value: string) => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        composer,
        value,
      );
      composer.dispatchEvent(new Event('input', { bubbles: true }));
    };

    const hasDraftDot = (id: string) =>
      container.querySelector(`[data-thread="${id}"] .thread-indicator.draft`) !== null;

    expect(hasDraftDot('row-a')).toBe(false);
    expect(hasDraftDot('row-b')).toBe(false);

    // Typing the first character adds the Unsent draft indicator and re-renders only row-a.
    native.labelRenders.clear();
    await act(async () => setComposerValue('Hello'));
    expect(hasDraftDot('row-a')).toBe(true);
    expect(hasDraftDot('row-b')).toBe(false);
    expect(native.labelRenders.get('row-a')).toBe(1);
    expect(native.labelRenders.get('row-b') ?? 0).toBe(0);

    // Further keystrokes while non-empty re-render zero sidebar rows.
    native.labelRenders.clear();
    await act(async () => setComposerValue('Hello world'));
    expect(hasDraftDot('row-a')).toBe(true);
    expect(native.labelRenders.size).toBe(0);

    // Clearing the composer removes the Unsent draft indicator and re-renders only row-a.
    native.labelRenders.clear();
    await act(async () => setComposerValue(''));
    expect(hasDraftDot('row-a')).toBe(false);
    expect(native.labelRenders.get('row-a')).toBe(1);
    expect(native.labelRenders.get('row-b') ?? 0).toBe(0);
  });

  it('preserves alerts identity and skips sidebar re-renders on tool-only item bursts', async () => {
    const warps: Warp[] = [{ id: 'w1', name: 'Warp 1', color: 1 }];
    const rowA = makeThread('row-a', { title: 'Row A', warp: 'w1', position: 0 });
    const rowB = makeThread('row-b', { title: 'Row B', warp: 'w1', position: 1 });

    // Unit-level check: snapshotOf preserves `alerts` object identity across tool-only item churn.
    const { rows: r0 } = applyBatch(emptyRows, {
      entries: [rowEntry('threads', 'row-b', 'row-b', { id: 'row-b', body: rowB })],
      through: seq,
    });
    const alertsBefore = snapshotOf(r0).alerts;
    const { rows: r1 } = applyBatch(r0, {
      entries: [
        rowEntry('items', JSON.stringify(['row-b', 'tool-1']), 'row-b', {
          thread_id: 'row-b',
          id: 'tool-1',
          seq: seq + 1,
          body: { id: 'tool-1', threadId: 'row-b', kind: 'tool', state: 'running', text: '' },
        }),
      ],
      through: seq + 1,
    });
    expect(snapshotOf(r1).alerts).toBe(alertsBefore);

    // Mounted sidebar check: tool-only running/complete bursts cause zero sidebar row re-renders.
    await mountApp([rowA, rowB], warps, 'row-a');
    native.labelRenders.clear();
    await act(async () => {
      native.listeners.get('river-pilot-rows')!({
        payload: {
          entries: [
            rowEntry('items', JSON.stringify(['row-b', 'tool-burst-1']), 'row-b', {
              thread_id: 'row-b',
              id: 'tool-burst-1',
              seq: seq + 1,
              body: {
                id: 'tool-burst-1',
                threadId: 'row-b',
                kind: 'tool',
                state: 'running',
                text: '',
              },
            }),
          ],
          through: seq + 1,
        },
      });
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    });
    await act(async () => {
      native.listeners.get('river-pilot-rows')!({
        payload: {
          entries: [
            rowEntry('items', JSON.stringify(['row-b', 'tool-burst-1']), 'row-b', {
              thread_id: 'row-b',
              id: 'tool-burst-1',
              seq: seq + 1,
              body: {
                id: 'tool-burst-1',
                threadId: 'row-b',
                kind: 'tool',
                state: 'complete',
                text: '',
              },
            }),
          ],
          through: seq + 1,
        },
      });
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    });
    expect(native.labelRenders.size).toBe(0);
  });

  it('keeps the surviving chat mounted continuously when closing the focused split pane', async () => {
    const warps: Warp[] = [{ id: 'w1', name: 'Warp 1', color: 1 }];
    const rowA = makeThread('row-a', { title: 'Row A', warp: 'w1', position: 0 });
    const rowB = makeThread('row-b', { title: 'Row B', warp: 'w1', position: 1 });
    // Seed a split view with row-a focused on the left and row-b on the right.
    storageMap.set(
      'river-pilot-split',
      JSON.stringify({ left: 'row-a', right: 'row-b', ratio: 0.5, focus: 'left' }),
    );
    await mountApp([rowA, rowB], warps, 'row-a');

    const paneA = container.querySelector<HTMLElement>('.thread-pane[data-pane-thread="row-a"]');
    const paneB = container.querySelector<HTMLElement>('.thread-pane[data-pane-thread="row-b"]');
    const composerB = paneB?.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]');
    expect(paneA).not.toBeNull();
    expect(paneB).not.toBeNull();
    expect(composerB).not.toBeNull();

    // Track any unmount/removal of paneB or composerB during the split close.
    let survivingRemoved = false;
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        for (const removed of record.removedNodes) {
          if (
            removed === paneB ||
            removed === composerB ||
            (removed instanceof Node && (removed.contains(paneB!) || removed.contains(composerB!)))
          ) {
            survivingRemoved = true;
          }
        }
      }
    });
    observer.observe(container, { childList: true, subtree: true });

    // Close the focused left pane (row-a): row-b must survive without unmounting or remounting.
    const closeLeft = paneA!.querySelector<HTMLButtonElement>('button[aria-label="Close pane"]')!;
    expect(closeLeft).not.toBeNull();
    await act(async () => {
      closeLeft.click();
    });
    observer.disconnect();

    expect(survivingRemoved).toBe(false);
    expect(container.querySelector('.thread-pane[data-pane-thread="row-a"]')).toBeNull();
    expect(container.querySelector('.thread-pane[data-pane-thread="row-b"]')).toBe(paneB);
    expect(
      container.querySelector(
        '.thread-pane[data-pane-thread="row-b"] textarea[aria-label="Message"]',
      ),
    ).toBe(composerB);
    expect(container.querySelector('[data-thread="row-b"]')?.classList.contains('selected')).toBe(
      true,
    );
  });
});
