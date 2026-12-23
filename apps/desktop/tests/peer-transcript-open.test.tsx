// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { ThreadChat } from '../src/ThreadChat';
import { DaemonCapabilities } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { rowsStore } from '../src/rows';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Item, type Thread } from '../src/types';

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
vi.mock('../src/transcripts', async (original) => {
  const module = await original<typeof import('../src/transcripts')>();
  return { ...module, createTranscriptCache: vi.fn(module.createTranscriptCache) };
});
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async (_id: string, kind: string) =>
    kind === 'import_candidates' ? [] : { prs: [] },
  ),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
  isLinkError: () => false,
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/StatusBar', async (original) => {
  const module = await original<typeof import('../src/StatusBar')>();
  return { ...module, StatusBar: () => null };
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
vi.mock('../src/SessionRestore', async (original) => ({
  ...(await original<typeof import('../src/SessionRestore')>()),
  ResumeThread: () => null,
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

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

/**
 * Synthetic tall linked-host transcript matching a busy coordinator thread:
 * 100 items on the latest page (30 visible user/assistant rows interleaved with
 * 70 reasoning/tool items, including 3 running tool items that match
 * `isActiveOffPage`).
 */
function syntheticBusyPeerPage(threadId: string, startSeq = 141, extra = 0): TranscriptPage {
  const items: Item[] = [];
  let seq = startSeq;
  for (let turn = 0; turn < 15; turn++) {
    items.push({
      id: `user-${seq}`,
      threadId,
      seq,
      kind: 'user',
      state: 'complete',
      text: `Prompt turn ${turn}`,
    });
    seq++;
    for (let step = 0; step < 4; step++) {
      items.push({
        id: `tool-${seq}`,
        threadId,
        seq,
        kind: 'tool',
        state: turn === 14 && step < 3 ? 'running' : 'complete',
        text: `call ${step}`,
        tool: { name: 'code_execution', arguments: { step }, output: 'ok' },
      });
      seq++;
    }
    items.push({
      id: `assistant-${seq}`,
      threadId,
      seq,
      kind: 'assistant',
      state: 'complete',
      text: `Reply turn ${turn}`,
    });
    seq++;
  }
  // Pad to 100+ items with reasoning rows between the last turns
  while (items.length < 100 + extra) {
    items.push({
      id: `assistant-extra-${seq}`,
      threadId,
      seq,
      kind: 'assistant',
      state: 'complete',
      text: `Follow-up ${seq}`,
    });
    seq++;
  }
  return { threadId, items, before: startSeq };
}

function rowEntry(tbl: string, key: string, thread: string, row: Record<string, unknown>) {
  return { seq: 1, tbl, key, thread, row };
}

let container: HTMLDivElement;
let root: Root;
let rafCallbacks: FrameRequestCallback[];
let rafId: number;
const originalRaf = globalThis.requestAnimationFrame;
const originalCancelRaf = globalThis.cancelAnimationFrame;

function installLayoutMock(viewportHeight = 400, rowHeight = 100) {
  const rows = () => [...container.querySelectorAll('.messages-content > [data-item-id]')];
  const contentHeight = () => 40 + rows().length * rowHeight;
  const scrollState = new WeakMap<HTMLElement, number>();
  const scrollWrites: number[] = [];

  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.matches('.messages') ? viewportHeight : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.matches('.messages, .messages-content') ? 700 : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (!this.matches('.messages')) return 0;
    const floor = this.querySelector<HTMLElement>('.messages-floor');
    const min = floor ? Number.parseFloat(floor.style.minHeight) || 0 : 0;
    return Math.max(viewportHeight, Math.max(contentHeight(), min));
  });
  Object.defineProperty(HTMLElement.prototype, 'scrollTop', {
    configurable: true,
    get(this: HTMLElement) {
      if (!this.matches('.messages')) return 0;
      const max = Math.max(0, this.scrollHeight - this.clientHeight);
      const current = Math.max(0, Math.min(scrollState.get(this) ?? 0, max));
      scrollState.set(this, current);
      return current;
    },
    set(this: HTMLElement, value: number) {
      if (!this.matches('.messages')) return;
      const max = Math.max(0, this.scrollHeight - this.clientHeight);
      const clamped = Math.max(0, Math.min(value, max));
      scrollState.set(this, clamped);
      scrollWrites.push(clamped);
    },
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    const viewport = container.querySelector<HTMLElement>('.messages');
    const top = viewport?.scrollTop ?? 0;
    if (this.matches('.messages')) return new DOMRect(0, 0, 700, viewportHeight);
    if (this.matches('.messages-content')) return new DOMRect(0, -top, 700, contentHeight());
    if (this.hasAttribute('data-transcript-history')) return new DOMRect(0, -top, 700, 40);
    if (this.hasAttribute('data-item-id')) {
      const idx = rows().indexOf(this);
      return new DOMRect(0, 40 + idx * rowHeight - top, 700, rowHeight);
    }
    return new DOMRect();
  });

  return {
    rows,
    scrollWrites,
    clearScrollWrites() {
      scrollWrites.length = 0;
    },
  };
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  rowsStore.reset({ entries: [], through: 0 });
  native.invoke.mockReset();
  native.listeners.clear();
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
    key: (index: number) => [...storage.keys()][index] ?? null,
    get length() {
      return storage.size;
    },
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  // Real non-reduced motion: transcriptMotion animates scroll jumps when animate=true.
  vi.stubGlobal('matchMedia', () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
  rafCallbacks = [];
  rafId = 0;
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    rafCallbacks.push(cb);
    return ++rafId;
  });
  vi.stubGlobal('cancelAnimationFrame', () => {});
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  rowsStore.reset({ entries: [], through: 0 });
  setHostsForTest({
    self: { id: 'self', name: 'local-mac' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  vi.stubGlobal('requestAnimationFrame', originalRaf);
  vi.stubGlobal('cancelAnimationFrame', originalCancelRaf);
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('linked-host transcript open without flicker or fast scroll', () => {
  it('reopening a tall peer thread under background and selection transcript-stale does not blank, drop in-flight pages, or fast-scroll', async () => {
    const layout = installLayoutMock(400, 100);
    const peerThread = makeThread('peer-captain', {
      title: 'Captain: Remote',
      host: 'peer-host',
      status: 'delegating',
      activeTurn: true,
    });
    const otherThread = makeThread('local-other', {
      title: 'Local thread',
      host: 'self',
    });
    const initialPage = syntheticBusyPeerPage(peerThread.id, 141);
    const refreshedPage = syntheticBusyPeerPage(peerThread.id, 141, 1);

    let revisitFetch: ReturnType<typeof deferred<TranscriptPage>> | undefined;
    let peerFetchCount = 0;
    native.invoke.mockImplementation((command, args) => {
      if (command === 'rows') {
        return Promise.resolve({
          entries: [
            rowEntry('threads', peerThread.id, peerThread.id, {
              id: peerThread.id,
              body: peerThread,
            }),
            rowEntry('threads', otherThread.id, otherThread.id, {
              id: otherThread.id,
              body: otherThread,
            }),
          ],
          through: 1,
        });
      }
      if (command === 'snapshot') {
        return Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
          closableTables: [],
        });
      }
      if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
      if (command === 'tail_from') return Promise.resolve();
      if (command === 'transcript_page') {
        if (args?.threadId === peerThread.id) {
          peerFetchCount++;
          if (peerFetchCount === 1) return Promise.resolve(initialPage);
          if (peerFetchCount === 2) {
            revisitFetch = deferred<TranscriptPage>();
            return revisitFetch.promise;
          }
          return Promise.resolve(refreshedPage);
        }
        return Promise.resolve({
          threadId: args?.threadId,
          items: [
            {
              id: 'local-1',
              threadId: String(args?.threadId),
              seq: 1,
              kind: 'assistant',
              state: 'complete',
              text: 'Local message',
            },
          ],
          before: null,
        });
      }
      if (command === 'backend' && args?.method === 'hosts') {
        return Promise.resolve({
          self: { id: 'self', name: 'local-mac' },
          hosts: [{ id: 'peer-host', name: 'vm-remote', state: 'connected' }],
          config: { defaultHost: '', hosts: [] },
        });
      }
      if (command === 'usage_state') {
        return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
      }
      return Promise.resolve();
    });

    setHostsForTest({
      self: { id: 'self', name: 'local-mac' },
      hosts: [{ id: 'peer-host', name: 'vm-remote', state: 'connected' }],
      config: { defaultHost: '', hosts: [] },
    });

    await act(async () => root.render(<App />));
    await vi.waitFor(() =>
      expect(container.querySelector('[data-thread="peer-captain"] .thread-select')).not.toBeNull(),
    );

    // 1. Open the peer thread the first time: renders all visible rows at the bottom.
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="peer-captain"] .thread-select')!
        .click();
    });
    await vi.waitFor(() =>
      expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(30),
    );

    // 2. Switch away to a local thread.
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="local-other"] .thread-select')!
        .click();
    });
    await vi.waitFor(() => expect(container.textContent).toContain('Local message'));
    // Flush the unsubscribe microtask (`needsRefresh = true`).
    await act(async () => {
      await Promise.resolve();
    });

    // 3. While unsubscribed, the hub's `settle_read_through` emits `river-pilot-transcript-stale` (current daemon with `inherited: []`).
    await act(async () => {
      native.listeners.get('river-pilot-transcript-stale')?.({
        payload: { host: 'peer-host', threads: [peerThread.id], inherited: [] },
      });
    });

    // 4. Reopen the peer thread.
    rafCallbacks.length = 0;
    layout.clearScrollWrites();
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="peer-captain"] .thread-select')!
        .click();
    });

    // Immediately on open, the cached messages must still be shown at the bottom (no blank/few-items screen).
    expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(30);
    const viewport = container.querySelector<HTMLElement>('.messages')!;
    const expectedBottomBefore = viewport.scrollHeight - viewport.clientHeight;
    expect(expectedBottomBefore).toBeGreaterThan(2000);
    expect(viewport.scrollTop).toBe(expectedBottomBefore);

    // 5. ~1 RTT later, `confirm_selection` emits `river-pilot-transcript-stale` while the revisit fetch is in flight.
    await act(async () => {
      native.listeners.get('river-pilot-transcript-stale')?.({
        payload: { host: 'peer-host', threads: [peerThread.id] },
      });
    });

    // Must NOT wipe visible messages to 0 or only active running tools, and must NOT collapse scrollTop to 0!
    expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(30);
    expect(viewport.scrollTop).toBe(expectedBottomBefore);

    // 6. Now the in-flight revisit fetch resolves with the fresh page.
    rafCallbacks.length = 0;
    layout.clearScrollWrites();
    await act(async () => {
      revisitFetch!.resolve(refreshedPage);
      await Promise.resolve();
      await Promise.resolve();
    });

    // Must commit the fresh page cleanly at bottom WITHOUT discarding it and WITHOUT scheduling a fast-scroll rAF!
    const expectedBottomAfter = viewport.scrollHeight - viewport.clientHeight;
    expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(31);
    expect(viewport.scrollTop).toBe(expectedBottomAfter);
    expect(rafCallbacks).toHaveLength(0);
    expect(layout.scrollWrites.every((top) => top >= expectedBottomBefore)).toBe(true);
  });

  it('snaps to bottom without fast-scrolling when a warm thread commits a much taller background refresh, while keeping live message animation', async () => {
    const layout = installLayoutMock(400, 100);
    const peerThread = makeThread('warm-grew', { host: 'peer-host' });
    const smallPage: TranscriptPage = {
      threadId: peerThread.id,
      items: [
        { id: 'm1', threadId: peerThread.id, seq: 1, kind: 'user', state: 'complete', text: 'Hi' },
        {
          id: 'm2',
          threadId: peerThread.id,
          seq: 2,
          kind: 'assistant',
          state: 'complete',
          text: 'Hello',
        },
      ],
      before: null,
    };
    const bigPage = syntheticBusyPeerPage(peerThread.id, 141);
    const refresh = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(smallPage)
      .mockReturnValueOnce(refresh.promise);
    const transcripts = createTranscriptCache(fetch, undefined, () => true);

    const renderChat = (shown: Thread) =>
      act(async () =>
        root.render(
          <DaemonCapabilities value={[]}>
            <ThreadChat
              key={shown.id}
              thread={shown}
              transcripts={transcripts}
              controlItems={[]}
              queued={[]}
              detailsError=""
              save={vi.fn(async () => shown)}
              fail={vi.fn()}
              config={defaultConfig}
              openPalette={vi.fn()}
            />
          </DaemonCapabilities>,
        ),
      );

    // Visit when small, leave, and return so `needsRefresh` triggers a background rebuild.
    await renderChat(peerThread);
    await act(async () => root.render(<div />));
    await act(async () => {
      await Promise.resolve();
    });

    await renderChat(peerThread);
    const viewport = container.querySelector<HTMLElement>('.messages')!;
    expect(viewport.scrollTop).toBe(0);

    // Background refresh commits 30+ visible rows while following bottom: must snap, NOT animate.
    rafCallbacks.length = 0;
    layout.clearScrollWrites();
    await act(async () => {
      refresh.resolve(bigPage);
      await Promise.resolve();
      await Promise.resolve();
    });
    const bottomAfterRefresh = viewport.scrollHeight - viewport.clientHeight;
    expect(bottomAfterRefresh).toBeGreaterThan(2000);
    expect(viewport.scrollTop).toBe(bottomAfterRefresh);
    expect(rafCallbacks).toHaveLength(0);

    // Live message arriving while open STILL animates smoothly via requestAnimationFrame.
    rafCallbacks.length = 0;
    await act(async () => {
      transcripts.apply({
        kind: 'item',
        threadId: peerThread.id,
        item: {
          id: 'live-new',
          threadId: peerThread.id,
          seq: 999,
          kind: 'assistant',
          state: 'complete',
          text: 'Live streaming reply',
        },
      });
    });
    expect(rafCallbacks.length).toBeGreaterThan(0);
  });

  it('preserves a scrolled-up reading position in App when river-pilot-transcript-stale arrives for a linked-host thread', async () => {
    installLayoutMock(400, 100);
    const peerThread = makeThread('scrolled-up', {
      title: 'Captain: Scrolled',
      host: 'peer-host',
      status: 'running',
      activeTurn: true,
    });
    const initialPage = syntheticBusyPeerPage(peerThread.id, 141);
    const refreshedPage = syntheticBusyPeerPage(peerThread.id, 141, 2);
    let fetches = 0;
    native.invoke.mockImplementation((command, args) => {
      if (command === 'rows') {
        return Promise.resolve({
          entries: [
            rowEntry('threads', peerThread.id, peerThread.id, {
              id: peerThread.id,
              body: peerThread,
            }),
          ],
          through: 1,
        });
      }
      if (command === 'snapshot') {
        return Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
          closableTables: [],
        });
      }
      if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
      if (command === 'tail_from') return Promise.resolve();
      if (command === 'transcript_page' && args?.threadId === peerThread.id) {
        fetches++;
        return Promise.resolve(fetches === 1 ? initialPage : refreshedPage);
      }
      if (command === 'backend' && args?.method === 'hosts') {
        return Promise.resolve({
          self: { id: 'self', name: 'local-mac' },
          hosts: [{ id: 'peer-host', name: 'vm-remote', state: 'connected' }],
          config: { defaultHost: '', hosts: [] },
        });
      }
      if (command === 'usage_state') {
        return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
      }
      return Promise.resolve();
    });
    setHostsForTest({
      self: { id: 'self', name: 'local-mac' },
      hosts: [{ id: 'peer-host', name: 'vm-remote', state: 'connected' }],
      config: { defaultHost: '', hosts: [] },
    });

    await act(async () => root.render(<App />));
    await vi.waitFor(() =>
      expect(container.querySelector('[data-thread="scrolled-up"] .thread-select')).not.toBeNull(),
    );
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="scrolled-up"] .thread-select')!
        .click();
    });
    await vi.waitFor(() =>
      expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(30),
    );

    const viewport = container.querySelector<HTMLElement>('.messages')!;
    // Scroll up to read mid-transcript.
    await act(async () => {
      viewport.scrollTop = 900;
      viewport.dispatchEvent(new Event('scroll', { bubbles: true }));
    });
    const anchor = container.querySelector<HTMLElement>('[data-item-id="user-171"]')!;
    const topBefore = anchor.getBoundingClientRect().top;

    // Hub emits `river-pilot-transcript-stale`: must NOT wipe items or jump back to 0/bottom.
    await act(async () => {
      native.listeners.get('river-pilot-transcript-stale')?.({
        payload: { host: 'peer-host', threads: [peerThread.id] },
      });
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(container.querySelectorAll('.message').length).toBeGreaterThanOrEqual(30);
    expect(viewport.scrollTop).toBe(900);
    expect(anchor.getBoundingClientRect().top).toBe(topBefore);
  });

  it('keeps a reply back in App from a dropped link until the page after it, then shows the next at once', async () => {
    const peerThread = makeThread('dropped', {
      title: 'On a linked computer',
      host: 'peer-host',
      status: 'running',
      activeTurn: true,
    });
    const said = (seq: number): Item => ({
      id: `said-${seq}`,
      threadId: peerThread.id,
      seq,
      kind: 'assistant',
      state: 'complete',
      text: `Said ${seq}`,
    });
    const link = (synced: boolean) => ({
      id: 'peer-host',
      name: 'vm-remote',
      state: 'connected' as const,
      synced,
    });
    const hosts = {
      self: { id: 'self', name: 'local-mac' },
      hosts: [link(true)],
      config: { defaultHost: '', hosts: [] },
    };
    const reread = deferred<TranscriptPage>();
    let dropped = false;
    native.invoke.mockImplementation((command, args) => {
      if (command === 'rows')
        return Promise.resolve({
          entries: [
            rowEntry('threads', peerThread.id, peerThread.id, {
              id: peerThread.id,
              body: peerThread,
            }),
          ],
          through: 1,
        });
      if (command === 'snapshot')
        return Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
          closableTables: [],
        });
      if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
      if (command === 'transcript_page')
        return dropped
          ? reread.promise
          : Promise.resolve({ threadId: peerThread.id, items: [said(1)], before: null });
      if (command === 'backend' && args?.method === 'hosts') return Promise.resolve(hosts);
      if (command === 'usage_state')
        return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
      return Promise.resolve();
    });
    setHostsForTest(hosts);
    await act(async () => root.render(<App />));
    await vi.waitFor(() =>
      expect(container.querySelector('[data-thread="dropped"] .thread-select')).not.toBeNull(),
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-thread="dropped"] .thread-select')!.click();
    });
    const transcript = () => container.querySelector('.messages')?.textContent ?? '';
    await vi.waitFor(() => expect(transcript()).toContain('Said 1'));
    const hear = (name: string, payload: unknown) =>
      act(async () => native.listeners.get(name)?.({ payload }));
    const live = (seq: number) =>
      hear('river-pilot-event', { kind: 'item', threadId: peerThread.id, item: said(seq) });

    dropped = true;
    await act(async () => setHostsForTest({ ...hosts, hosts: [link(false)] }));
    await live(3);
    expect(transcript()).not.toContain('Said 3');
    // The hub says it caught up; its list of links has not come yet.
    await hear('river-pilot-peer-synced', { host: 'peer-host' });
    await act(async () =>
      reread.resolve({
        threadId: peerThread.id,
        items: [said(1), said(2), said(3)],
        before: null,
      }),
    );
    expect(transcript()).toMatch(/Said 1.*Said 2.*Said 3/s);
    await live(4);
    expect(transcript()).toContain('Said 4');
  });

  it('fork replaceAll drops inherited items at once while keeping own items across commit/unsubscribe/offline failure, and sets resetPending when no own items remain', async () => {
    const owned = Array.from({ length: 100 }, (_, i): Item => ({
      id: `owned-${i + 101}`,
      threadId: 'fork',
      seq: i + 101,
      kind: 'assistant',
      state: 'complete',
      text: `Owned ${i + 101}`,
    }));
    const inherited: Item = {
      id: 'parent-1',
      threadId: 'fork',
      originThreadId: 'parent',
      seq: 1,
      kind: 'assistant',
      state: 'complete',
      text: 'secret-parent',
    };

    const rebuild = deferred<TranscriptPage>();
    const failedRebuild = deferred<TranscriptPage>();
    const olderAfterReopen: Item = {
      id: 'older-after-reopen',
      threadId: 'fork',
      seq: 50,
      kind: 'assistant',
      state: 'complete',
      text: 'Authorized earlier',
    };
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce({ threadId: 'fork', items: owned, before: 101 })
      .mockResolvedValueOnce({ threadId: 'fork', items: [inherited], before: null })
      .mockReturnValueOnce(rebuild.promise)
      .mockResolvedValueOnce({ threadId: 'fork', items: owned, before: 101 })
      .mockResolvedValueOnce({ threadId: 'fork', items: [olderAfterReopen], before: null })
      .mockResolvedValueOnce({ threadId: 'fork', items: owned, before: 101 })
      .mockResolvedValueOnce({ threadId: 'fork-offline', items: owned, before: 101 })
      .mockResolvedValueOnce({
        threadId: 'fork-offline',
        items: [{ ...inherited, threadId: 'fork-offline' }],
        before: null,
      })
      .mockReturnValueOnce(failedRebuild.promise)
      .mockResolvedValueOnce({ threadId: 'fork-offline', items: owned, before: 101 })
      .mockResolvedValueOnce({
        threadId: 'fork-offline',
        items: [{ ...owned[0], id: 'older-50', seq: 50, text: 'Authorized older' }],
        before: null,
      })
      .mockResolvedValueOnce({
        threadId: 'fork-inherited-only',
        items: [{ ...inherited, threadId: 'fork-inherited-only' }],
        before: null,
      });

    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('fork', vi.fn());
    await cache.ensure('fork');
    await cache.earlier('fork');
    expect(cache.get('fork').items).toHaveLength(101);

    // While subscribed: replaceAll drops inherited items at once without blanking the thread's own items mid-fetch.
    cache.reread(['fork'], true, true);
    expect(cache.get('fork').items.some((i) => i.originThreadId)).toBe(false);
    expect(cache.get('fork').items).toHaveLength(100);
    expect(cache.get('fork').loaded).toBe(true);

    // On commit: refreshed page replaces older pages cleanly.
    rebuild.resolve({ threadId: 'fork', items: owned, before: null });
    await vi.waitFor(() => expect(cache.get('fork').before).toBeNull());
    expect(cache.get('fork').items.map((i) => i.id)).toEqual(owned.map((i) => i.id));

    // When unsubscribed: replaceAll drops inherited items immediately while keeping own items warm with needsRefresh.
    stop();
    await Promise.resolve();
    cache.reread(['fork'], true, true);
    expect(cache.get('fork')).toMatchObject({
      loaded: true,
    });
    expect(cache.get('fork').items.some((i) => i.originThreadId)).toBe(false);
    expect(cache.get('fork').items).toHaveLength(100);

    // Reopening after unsubscribed replaceAll rebuilds cleanly and earlier() requests the real cursor (not undefined).
    const stopReopen = cache.subscribe('fork', vi.fn());
    await vi.waitFor(() => expect(cache.get('fork').before).toBe(101));
    await cache.earlier('fork');
    expect(fetch.mock.calls.at(-1)).toEqual(['fork', 101]);
    expect(cache.get('fork').items[0]?.id).toBe('older-after-reopen');
    // A later non-reset reread overlapping readThrough preserves loaded older pages (resetReadThrough not stuck).
    cache.reread(['fork'], true, false);
    await vi.waitFor(() => expect(fetch.mock.calls.at(-1)).toEqual(['fork', undefined]));
    await Promise.resolve();
    expect(cache.get('fork').items[0]?.id).toBe('older-after-reopen');
    stopReopen();

    // If a subscribed replaceAll rebuild fails offline, revoked inherited items are already gone while own items stay on screen with error.
    const stopOffline = cache.subscribe('fork-offline', vi.fn());
    await cache.ensure('fork-offline');
    await cache.earlier('fork-offline');
    expect(cache.get('fork-offline').items.some((i) => i.text === 'secret-parent')).toBe(true);
    cache.reread(['fork-offline'], true, true);
    expect(cache.get('fork-offline').items.some((i) => i.text === 'secret-parent')).toBe(false);
    // Its saved turns may still hold the dropped history until a page lands, failed or not.
    expect(cache.get('fork-offline').resetPending).toBe(true);
    failedRebuild.reject(new Error('offline'));
    await vi.waitFor(() => expect(cache.get('fork-offline').error).toContain('offline'));
    expect(cache.get('fork-offline').items.some((i) => i.text === 'secret-parent')).toBe(false);
    expect(cache.get('fork-offline').items).toHaveLength(100);
    expect(cache.get('fork-offline').loaded).toBe(true);
    expect(cache.get('fork-offline').resetPending).toBe(true);
    // Retrying (via earlier() on a stale loaded entry) loads the latest page cleanly and allows paging earlier.
    await cache.earlier('fork-offline');
    expect(cache.get('fork-offline').before).toBe(101);
    expect(cache.get('fork-offline').error).toBeUndefined();
    expect(cache.get('fork-offline').resetPending).toBeUndefined();
    await cache.earlier('fork-offline');
    expect(cache.get('fork-offline').items[0]?.id).toBe('older-50');
    expect(cache.get('fork-offline').before).toBeNull();
    stopOffline();

    // Unsubscribed fork with ONLY inherited items drops them and resets to loaded: false with resetPending: true.
    await cache.ensure('fork-inherited-only');
    cache.reread(['fork-inherited-only'], true, true);
    expect(cache.get('fork-inherited-only')).toMatchObject({
      items: [],
      loaded: false,
      before: null,
      resetPending: true,
    });
  });

  it('blocks useTurns preview after replaceAll on an inherited-only fork across rebuild, unsubscribe, and offline failure', async () => {
    const thread = makeThread('fork-reset-turns', {
      host: 'peer-host',
      forkedFrom: { threadId: 'parent', eventSeq: 50 },
    });
    const inheritedRunningTool: Item = {
      id: 'parent-tool',
      threadId: thread.id,
      originThreadId: 'parent',
      seq: 1,
      kind: 'tool',
      state: 'running',
      text: 'secret-parent-tool',
    };
    const owned: Item = {
      id: 'owned-100',
      threadId: thread.id,
      seq: 100,
      kind: 'assistant',
      state: 'complete',
      text: 'Owned reply',
    };
    const inFlightRebuild = deferred<TranscriptPage>();
    const afterRevisit = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce({
        threadId: thread.id,
        items: [inheritedRunningTool],
        before: null,
      })
      .mockReturnValueOnce(inFlightRebuild.promise)
      .mockReturnValueOnce(afterRevisit.promise);
    const transcripts = createTranscriptCache(fetch, undefined, () => true);

    native.invoke.mockImplementation((command) => {
      if (command === 'pull') {
        return Promise.resolve({
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 1]),
              thread: thread.id,
              row: {
                body: {
                  entries: [
                    {
                      id: 'stale-revoked-turn',
                      kind: 'assistant',
                      seq: 1,
                      state: 'complete',
                      text: 'Revoked ancestor turn from offline cache',
                    },
                  ],
                },
              },
            },
          ],
          before: null,
          asOf: 1,
          generation: 'g1',
        });
      }
      return Promise.resolve();
    });

    const renderFork = () =>
      act(async () =>
        root.render(
          <DaemonCapabilities value={['pull']}>
            <ThreadChat
              key={thread.id}
              thread={thread}
              transcripts={transcripts}
              controlItems={[]}
              queued={[]}
              detailsError=""
              save={vi.fn(async () => thread)}
              fail={vi.fn()}
              config={defaultConfig}
              openPalette={vi.fn()}
            />
          </DaemonCapabilities>,
        ),
      );

    await renderFork();
    expect(container.querySelector('.message, .work-block, .run-block')).not.toBeNull();

    // Inherited-only fork: replaceAll drops inherited items at once, marks resetPending: true, and blocks useTurns while rebuilding.
    native.invoke.mockClear();
    await act(async () => {
      transcripts.reread([thread.id], true, true);
    });
    expect(transcripts.get(thread.id)).toMatchObject({
      items: [],
      loaded: false,
      resetPending: true,
    });
    expect(native.invoke.mock.calls.filter(([cmd]) => cmd === 'pull')).toHaveLength(0);
    expect(container.textContent).not.toContain('Revoked ancestor turn from offline cache');

    // User switches away before the rebuild settles; inherited items stay gone and resetPending stays true.
    await act(async () => root.render(<div />));
    await act(async () => {
      await Promise.resolve();
    });
    expect(transcripts.get(thread.id)).toMatchObject({
      items: [],
      loaded: false,
      resetPending: true,
    });

    // Reopening while resetPending is true must NOT pull stale offline turns!
    native.invoke.mockClear();
    await renderFork();
    await act(async () => {
      await Promise.resolve();
    });
    const pullCalls = native.invoke.mock.calls.filter(([cmd]) => cmd === 'pull');
    expect(pullCalls).toHaveLength(0);
    expect(container.textContent).not.toContain('Revoked ancestor turn from offline cache');

    // If the rebuild rejects offline, turns stay blocked and no revoked content renders.
    await act(async () => {
      inFlightRebuild.reject(new Error('offline'));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(native.invoke.mock.calls.filter(([cmd]) => cmd === 'pull')).toHaveLength(0);
    expect(container.textContent).not.toContain('Revoked ancestor turn from offline cache');
    await act(async () => {
      afterRevisit.resolve({ threadId: thread.id, items: [owned], before: null });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(container.textContent).toContain('Owned reply');
    expect(transcripts.get(thread.id).resetPending).toBeUndefined();
  });

  it('preserves scrolled-up reading anchor without fast-scrolling when renew strips inherited parent items from the top of an open fork', async () => {
    installLayoutMock(400, 100);
    const forkThread = makeThread('fork-scroll-anchor', {
      host: 'peer-host',
      forkedFrom: { threadId: 'parent', eventSeq: 20 },
    });
    const parentItems: Item[] = Array.from({ length: 15 }, (_, i) => ({
      id: `parent-${i + 1}`,
      threadId: forkThread.id,
      originThreadId: 'parent',
      seq: i + 1,
      kind: 'assistant',
      state: 'complete',
      text: `Parent message ${i + 1}`,
    }));
    const ownItems: Item[] = Array.from({ length: 20 }, (_, i) => ({
      id: `own-${i + 101}`,
      threadId: forkThread.id,
      seq: i + 101,
      kind: 'assistant',
      state: 'complete',
      text: `Own message ${i + 101}`,
    }));
    const rebuild = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce({
        threadId: forkThread.id,
        items: [...parentItems, ...ownItems],
        before: null,
      })
      .mockReturnValueOnce(rebuild.promise);
    const transcripts = createTranscriptCache(fetch, undefined, () => true);

    await act(async () =>
      root.render(
        <DaemonCapabilities value={[]}>
          <ThreadChat
            key={forkThread.id}
            thread={forkThread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => forkThread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />
        </DaemonCapabilities>,
      ),
    );
    await vi.waitFor(() => expect(container.querySelectorAll('.message').length).toBe(35));

    const viewport = container.querySelector<HTMLElement>('.messages')!;
    // Scroll up onto an own item below the 15 inherited parent rows.
    await act(async () => {
      viewport.scrollTop = 2000;
      viewport.dispatchEvent(new Event('scroll', { bubbles: true }));
    });
    const anchor = container.querySelector<HTMLElement>('[data-item-id="own-106"]')!;
    const topBefore = anchor.getBoundingClientRect().top;

    // Inherited-history revocation strips the 15 parent items immediately: own-106 must stay at the same viewport offset!
    rafCallbacks.length = 0;
    await act(async () => {
      transcripts.reread([forkThread.id], true, true);
      await Promise.resolve();
    });
    expect(container.querySelectorAll('.message').length).toBe(20);
    expect(container.textContent).not.toContain('Parent message 1');
    expect(anchor.getBoundingClientRect().top).toBe(topBefore);
    expect(rafCallbacks).toHaveLength(0);

    // Committing the rebuilt page keeps the anchor intact as well.
    await act(async () => {
      rebuild.resolve({ threadId: forkThread.id, items: ownItems, before: null });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(anchor.getBoundingClientRect().top).toBe(topBefore);
    expect(rafCallbacks).toHaveLength(0);
  });

  it('stands a short turns preview with earlier history on the dock without latching data-tail when full history fits in the first page', async () => {
    const thread = makeThread('cold-turns', { host: 'peer-host' });
    const firstPage = deferred<TranscriptPage>();
    const transcripts = createTranscriptCache(vi.fn(() => firstPage.promise));
    native.invoke.mockImplementation((command) => {
      if (command === 'pull') {
        return Promise.resolve({
          entries: [
            {
              seq: 1,
              tbl: 'turns',
              key: JSON.stringify([thread.id, 90]),
              thread: thread.id,
              row: {
                body: {
                  entries: [
                    {
                      id: 'u-90',
                      kind: 'user',
                      seq: 90,
                      state: 'complete',
                      text: 'Latest prompt',
                    },
                    {
                      id: 'a-91',
                      kind: 'assistant',
                      seq: 91,
                      state: 'complete',
                      text: 'Latest reply',
                    },
                  ],
                },
              },
            },
          ],
          before: 90,
          asOf: 1,
          generation: 'g1',
        });
      }
      return Promise.resolve();
    });

    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull']}>
          <ThreadChat
            key={thread.id}
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />
        </DaemonCapabilities>,
      ),
    );

    await vi.waitFor(() => expect(container.textContent).toContain('Latest reply'));
    expect(container.querySelector('.messages')!.hasAttribute('data-tail')).toBe(true);

    // When the first transcript_page resolves with `before: null` (all history fit in 100 items),
    // data-tail must not stay latched from the 20-row turns preview.
    await act(async () => {
      firstPage.resolve({
        threadId: thread.id,
        items: [
          {
            id: 'a-91',
            threadId: thread.id,
            seq: 91,
            kind: 'assistant',
            state: 'complete',
            text: 'Latest reply',
          },
        ],
        before: null,
      });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(container.querySelector('.messages')!.hasAttribute('data-tail')).toBe(false);
  });

  it('keeps showing the saved turns of a linked-host thread whose messages fail to load', async () => {
    const thread = makeThread('offline-turns', { host: 'peer-host' });
    const transcripts = createTranscriptCache(
      vi
        .fn<(threadId: string) => Promise<TranscriptPage>>()
        .mockRejectedValueOnce(new Error('[link] peer-host is offline'))
        .mockResolvedValueOnce({
          threadId: thread.id,
          items: [
            {
              id: 'a-92',
              threadId: thread.id,
              seq: 92,
              kind: 'assistant',
              state: 'complete',
              text: 'Newer reply',
            },
          ],
          before: null,
        }),
    );
    native.invoke.mockImplementation((command) =>
      Promise.resolve(
        command === 'pull'
          ? {
              entries: [
                {
                  seq: 1,
                  tbl: 'turns',
                  key: JSON.stringify([thread.id, 91]),
                  thread: thread.id,
                  row: {
                    body: {
                      entries: [
                        {
                          id: 'a-91',
                          kind: 'assistant',
                          seq: 91,
                          state: 'complete',
                          text: 'Saved reply',
                        },
                      ],
                    },
                  },
                },
              ],
              before: null,
              asOf: 1,
              generation: 'g1',
            }
          : undefined,
      ),
    );

    await act(async () =>
      root.render(
        <DaemonCapabilities value={['pull']}>
          <ThreadChat
            key={thread.id}
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />
        </DaemonCapabilities>,
      ),
    );

    await vi.waitFor(() => expect(transcripts.get(thread.id).error).toBeDefined());
    await vi.waitFor(() => expect(container.textContent).toContain('Saved reply'));
    expect(container.querySelector('[role="status"]')?.textContent).toContain(
      'Showing saved messages.',
    );
    expect(container.textContent).not.toContain('[link]');
    expect(container.querySelector('[role="alert"]')).toBeNull();
    const pulls = () => native.invoke.mock.calls.filter(([command]) => command === 'pull');
    expect(pulls()).toHaveLength(1);

    // Retry reads the messages again: once they land, they replace the saved turns and the notice.
    const retry = [...container.querySelectorAll('button')].find(
      (button) => button.textContent === 'Retry loading messages',
    );
    await act(async () => retry!.click());
    await vi.waitFor(() => expect(container.textContent).toContain('Newer reply'));
    expect(container.textContent).not.toContain('Showing saved messages.');
    expect(pulls()).toHaveLength(1);
  });

  it('still hard-resets a thread previously seen with forkedFrom after same-ID replacement clears forkedFrom', async () => {
    installLayoutMock(400, 100);
    const forkedThread = makeThread('replaced-fork', {
      title: 'Replaced fork',
      host: 'self',
      forkedFrom: { threadId: 'parent', eventSeq: 10 },
    });
    const owned = Array.from({ length: 100 }, (_, i): Item => ({
      id: `owned-${i + 101}`,
      threadId: forkedThread.id,
      seq: i + 101,
      kind: 'assistant',
      state: 'complete',
      text: `Owned ${i + 101}`,
    }));
    const earlierPending = deferred<TranscriptPage>();
    let fetchCalls = 0;
    native.invoke.mockImplementation((command, args) => {
      if (command === 'rows') {
        return Promise.resolve({
          entries: [
            rowEntry('threads', forkedThread.id, forkedThread.id, {
              id: forkedThread.id,
              body: forkedThread,
            }),
          ],
          through: 1,
        });
      }
      if (command === 'snapshot') {
        return Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
          closableTables: [],
        });
      }
      if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
      if (command === 'tail_from') return Promise.resolve();
      if (command === 'transcript_page' && args?.threadId === forkedThread.id) {
        fetchCalls++;
        if (args?.before != null) return earlierPending.promise;
        return Promise.resolve({
          threadId: forkedThread.id,
          items: owned,
          before: fetchCalls <= 2 ? 101 : null,
        });
      }
      if (command === 'backend' && args?.method === 'hosts') {
        return Promise.resolve({
          self: { id: 'self', name: 'local-mac' },
          hosts: [],
          config: { defaultHost: '', hosts: [] },
        });
      }
      if (command === 'usage_state') {
        return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
      }
      return Promise.resolve();
    });

    await act(async () => root.render(<App />));
    await vi.waitFor(() =>
      expect(
        container.querySelector('[data-thread="replaced-fork"] .thread-select'),
      ).not.toBeNull(),
    );
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-thread="replaced-fork"] .thread-select')!
        .click();
    });
    await vi.waitFor(() => expect(container.querySelectorAll('.message').length).toBe(100));

    const cache = vi.mocked(createTranscriptCache).mock.results[0].value as ReturnType<
      typeof createTranscriptCache
    >;
    // Start an earlier() read carrying inherited parent content, then replace the thread row with forkedFrom: null.
    const inFlight = cache.earlier(forkedThread.id);
    await act(async () => {
      native.listeners.get('river-pilot-rows')?.({
        payload: {
          entries: [
            {
              seq: 2,
              tbl: 'threads',
              key: forkedThread.id,
              thread: forkedThread.id,
              row: { id: forkedThread.id, body: { ...forkedThread, forkedFrom: null } },
            },
          ],
          through: 2,
        },
      });
    });
    // `river-pilot-transcript-stale` must still treat it as a fork (`everForked`) and discard the in-flight earlier read.
    await act(async () => {
      native.listeners.get('river-pilot-transcript-stale')?.({
        payload: { host: 'self', threads: [forkedThread.id] },
      });
      earlierPending.resolve({
        threadId: forkedThread.id,
        items: [
          {
            id: 'revoked-in-flight',
            threadId: forkedThread.id,
            seq: 1,
            kind: 'assistant',
            state: 'complete',
            text: 'revoked-parent-content',
          },
        ],
        before: null,
      });
      await inFlight;
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(cache.get(forkedThread.id).items.some((i) => i.id === 'revoked-in-flight')).toBe(false);
    expect(cache.get(forkedThread.id).before).toBeNull();
  });
});
