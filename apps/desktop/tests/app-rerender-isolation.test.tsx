// @vitest-environment jsdom
/**
 * Regression tests for Tier-2 M2 render isolation:
 * - Background `river-pilot-rows` updates (runningTools, status, open/closed items, inbox)
 *   for other threads must NOT re-render the active `ThreadChat` or `RecordPane`.
 * - 10-second `details` refreshes and live `usage`/`context` events must NOT trigger
 *   duplicate RPCs across `ThreadChat`/`RecordPane`/`StatusBar` or re-render `RecordPane`
 *   when only live stats change.
 */
import { act, memo } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { resetWarmDetailsForTest } from '../src/ThreadHeader';
import { defaultConfig, type Thread, type ThreadDetails } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
  detailsRequests: [] as ((details: ThreadDetails) => void)[],
  chatRenders: [] as Array<{ id: string; status: string; used?: number }>,
  paneRenders: [] as Array<{ id?: string; branch?: string | null; threads?: Thread[] }>,
  statusRenders: [] as Array<{ running: number }>,
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const listening = native.listeners.get(name) ?? new Set();
    native.listeners.set(name, listening.add(callback));
    return () => listening.delete(callback);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async (_thread: string, operation: string) => {
    if (operation === 'details') {
      return new Promise<ThreadDetails>((resolve) => {
        native.detailsRequests.push(resolve);
      });
    }
    if (operation === 'plans') return { plans: [] };
    if (operation === 'prs') return { prs: [] };
    return {};
  }),
  backend: vi.fn(async (method: string) =>
    method === 'daily_moments' ? [] : { docs: [], skills: [], invalidSkills: [] },
  ),
}));

vi.mock('../src/ThreadChat', () => ({
  flushDrafts: async () => {},
  ThreadChat: memo(function SpyThreadChat(props: { thread: Thread; details?: ThreadDetails }) {
    native.chatRenders.push({
      id: props.thread.id,
      status: props.thread.status,
      used: props.details?.stats.usage?.used,
    });
    return <div data-spy-chat={props.thread.id}>{props.thread.status}</div>;
  }),
}));

vi.mock('../src/RecordPane', () => ({
  RecordPane: memo(function SpyRecordPane(props: {
    thread?: Thread;
    threads?: Thread[];
    details?: ThreadDetails;
  }) {
    native.paneRenders.push({
      id: props.thread?.id,
      branch: props.details?.workspaces[0]?.branch,
      threads: props.threads,
    });
    return <div data-spy-pane={props.thread?.id ?? ''} />;
  }),
}));

vi.mock('../src/StatusBar', () => ({
  StatusBar: memo(function SpyStatusBar(props: { threads: Thread[] }) {
    const running = props.threads.filter(
      (t) => t.placement !== 'retired' && t.status === 'running',
    ).length;
    native.statusRenders.push({ running });
    return <div data-spy-status={running} />;
  }),
}));

vi.mock('../src/Toast', async (original) => ({
  ...(await original<typeof import('../src/Toast')>()),
  Toast: () => null,
}));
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

function makeThread(id: string, overrides: Partial<Thread> = {}): Thread {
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
    ...overrides,
  };
}

function emitEvent(name: string, payload: unknown) {
  for (const listener of native.listeners.get(name) ?? []) listener({ payload });
}

const nextFrame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

describe('App re-render isolation for background row updates and details refreshes', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    localStorage.clear();
    localStorage.setItem('river-pilot-chief-hint', 'seen');
    resetWarmDetailsForTest();
    native.listeners.clear();
    native.detailsRequests.length = 0;
    native.chatRenders.length = 0;
    native.paneRenders.length = 0;
    native.statusRenders.length = 0;
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    resetWarmDetailsForTest();
    vi.unstubAllGlobals();
  });

  async function mountWithThreads(threads: Thread[], selectedId: string) {
    localStorage.setItem('river-pilot-selected', selectedId);
    native.invoke.mockImplementation(async (command: string) => {
      switch (command) {
        case 'rows':
          return {
            entries: threads.map((t, index) => ({
              tbl: 'threads',
              key: t.id,
              thread: t.id,
              seq: index + 1,
              row: { id: t.id, body: t },
            })),
            through: threads.length,
          };
        case 'snapshot':
          return {
            warps: [],
            welcome: { threadId: null, dismissed: true },
            config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
            configPath: '/tmp/config.toml',
            home: '/Users/test',
            project: null,
            launchThreads: null,
            error: null,
            needsHuman: [],
            repoUrls: {},
            notices: [],
          };
        case 'views':
          return { closable: [], outstandingRequests: [] };
        case 'attach_host':
          return '';
        case 'usage_state':
          return { epoch: 1, reporting: false, pending: false, host: '' };
        default:
          return undefined;
      }
    });
    await act(async () => root.render(<App />));
    await vi.waitFor(() => {
      expect(container.querySelector(`[data-spy-chat="${selectedId}"]`)).not.toBeNull();
    });
  }

  it('does not re-render active ThreadChat or RecordPane on background thread tools/status/item/inbox ticks', async () => {
    const active = makeThread('active-a', { position: 0, status: 'idle' });
    const bg = makeThread('bg-b', { position: 1, status: 'idle', runningTools: [] });
    const retired = makeThread('retired-c', { position: 2, placement: 'retired' });
    await mountWithThreads([active, bg, retired], 'active-a');

    // Let initial render settle.
    const chatBefore = native.chatRenders.length;
    const paneBefore = native.paneRenders.length;

    let seq = 100;
    // Emit a burst of background activity on bg-b: status, runningTools, open tool item,
    // completed assistant item, and peer_inbox row.
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'bg-b',
            thread: 'bg-b',
            seq: ++seq,
            row: {
              id: 'bg-b',
              body: {
                ...bg,
                status: 'running',
                runningTools: ['bash'],
                waitingOnTools: true,
                unread: true,
                lastUsedAt: '2026-12-22T01:00:00Z',
              },
            },
          },
          {
            tbl: 'items',
            key: JSON.stringify(['bg-b', 'tool-1']),
            thread: 'bg-b',
            seq: ++seq,
            row: {
              thread_id: 'bg-b',
              id: 'tool-1',
              seq,
              body: { id: 'tool-1', threadId: 'bg-b', kind: 'tool', state: 'running', text: '' },
            },
          },
          {
            tbl: 'peer_inbox',
            key: 'inbox-1',
            thread: 'bg-b',
            seq: ++seq,
            row: { seq, recipient: 'bg-b', consumed: 0, body: {} },
          },
        ],
        through: seq,
      });
      await nextFrame();
    });

    // Sidebar and StatusBar reflect the background thread becoming active.
    expect(container.querySelector('[data-thread="bg-b"]')?.getAttribute('data-status')).toBe(
      'running',
    );
    expect(container.querySelector('[data-spy-status="1"]')).not.toBeNull();

    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'bg-b',
            thread: 'bg-b',
            seq: ++seq,
            row: {
              id: 'bg-b',
              body: { ...bg, status: 'idle', runningTools: [], waitingOnTools: false },
            },
          },
          {
            tbl: 'items',
            key: JSON.stringify(['bg-b', 'tool-1']),
            thread: 'bg-b',
            seq: ++seq,
            row: {
              thread_id: 'bg-b',
              id: 'tool-1',
              seq,
              body: { id: 'tool-1', threadId: 'bg-b', kind: 'tool', state: 'complete', text: '' },
            },
          },
          {
            tbl: 'items',
            key: JSON.stringify(['bg-b', 'reply-1']),
            thread: 'bg-b',
            seq: ++seq,
            row: {
              thread_id: 'bg-b',
              id: 'reply-1',
              seq,
              body: {
                id: 'reply-1',
                threadId: 'bg-b',
                kind: 'assistant',
                state: 'complete',
                text: 'done',
              },
            },
          },
        ],
        through: seq,
      });
      await nextFrame();
    });

    expect(container.querySelector('[data-thread="bg-b"]')?.getAttribute('data-status')).toBe(
      'idle',
    );
    // Active ThreadChat and RecordPane skipped every background batch.
    expect(native.chatRenders.length).toBe(chatBefore);
    expect(native.paneRenders.length).toBe(paneBefore);

    // Updating the active thread itself still updates ThreadChat immediately.
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'active-a',
            thread: 'active-a',
            seq: ++seq,
            row: { id: 'active-a', body: { ...active, status: 'running' } },
          },
        ],
        through: seq,
      });
      await nextFrame();
    });
    expect(native.chatRenders.at(-1)?.status).toBe('running');
  });

  it('shares one details RPC across consumers and skips RecordPane re-renders on live usage ticks', async () => {
    const active = makeThread('active-a', { position: 0 });
    await mountWithThreads([active], 'active-a');

    // ThreadChatSlot, RecordPaneSlot, and StatusBarSlot share one details request.
    expect(native.detailsRequests).toHaveLength(1);

    const workspaces = [{ cwd: '/tmp/project', branch: 'main', head: 'abc12345' }];
    await act(async () => {
      native.detailsRequests.shift()!({
        thread: active,
        workspaces,
        prs: [],
        artifacts: [],
        milestones: [],
        journal: [],
        requests: [],
        stats: {
          usage: { used: 1000, window: 200_000, trigger: 160_000, estimated: false },
          context: null,
          compactions: 0,
          edits: 0,
          added: 0,
          removed: 0,
          commands: 0,
          files: [],
          skillsRead: [],
          head: { oid: 'abc123456789', subject: 'init' },
        },
      } as unknown as ThreadDetails);
    });
    expect(native.chatRenders.at(-1)?.used).toBe(1000);
    expect(native.paneRenders.at(-1)?.branch).toBe('main');

    const paneBeforeUsage = native.paneRenders.length;
    const statusBeforeUsage = native.statusRenders.length;

    // Emit live usage/context events: ThreadChat updates, while RecordPane & StatusBar skip re-render.
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'events',
            key: 'ev-1',
            thread: 'active-a',
            seq: 200,
            row: {
              body: {
                threadId: 'active-a',
                kind: 'usage',
                used: 2500,
                window: 200_000,
                trigger: 160_000,
                estimated: false,
              },
            },
          },
        ],
        through: 200,
      });
    });

    expect(native.chatRenders.at(-1)?.used).toBe(2500);
    expect(native.paneRenders.length).toBe(paneBeforeUsage);
    expect(native.statusRenders.length).toBe(statusBeforeUsage);
  });

  it('propagates background thread flag changes (e.g. clearing Private) to RecordPane structural threads', async () => {
    const active = makeThread('active-a', { position: 0 });
    const bgPrivate = makeThread('bg-private', { position: 1, flags: ['private'] });
    await mountWithThreads([active, bgPrivate], 'active-a');

    expect(native.paneRenders.at(-1)?.threads?.find((t) => t.id === 'bg-private')?.flags).toEqual([
      'private',
    ]);

    const paneBefore = native.paneRenders.length;
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'bg-private',
            thread: 'bg-private',
            seq: 300,
            row: { id: 'bg-private', body: { ...bgPrivate, flags: [] } },
          },
        ],
        through: 300,
      });
      await nextFrame();
    });

    expect(native.paneRenders.length).toBeGreaterThan(paneBefore);
    expect(native.paneRenders.at(-1)?.threads?.find((t) => t.id === 'bg-private')?.flags).toEqual(
      [],
    );
  });

  it('propagates background reportsTo and persistent presence changes while ignoring persistent tick counter churn', async () => {
    const active = makeThread('active-a', { position: 0 });
    const captainC = makeThread('captain-c', { position: 1, warp: 'w1' });
    const captainD = makeThread('captain-d', { position: 2, warp: 'w1' });
    const workerB = makeThread('worker-b', { position: 3, warp: 'w1', reportsTo: 'captain-c' });
    await mountWithThreads([active, captainC, captainD, workerB], 'active-a');

    // Reassigning worker-b's reporting thread from captain-c to captain-d updates RecordPane.
    const beforeReport = native.paneRenders.length;
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'worker-b',
            thread: 'worker-b',
            seq: 400,
            row: { id: 'worker-b', body: { ...workerB, reportsTo: 'captain-d' } },
          },
        ],
        through: 400,
      });
      await nextFrame();
    });
    expect(native.paneRenders.length).toBeGreaterThan(beforeReport);
    expect(native.paneRenders.at(-1)?.threads?.find((t) => t.id === 'worker-b')?.reportsTo).toBe(
      'captain-d',
    );

    // Enabling persistent on captain-d updates RecordPane, while quietTicks counter churn does not.
    const beforePersistent = native.paneRenders.length;
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'captain-d',
            thread: 'captain-d',
            seq: 401,
            row: {
              id: 'captain-d',
              body: { ...captainD, persistent: { tickSecs: 3600, quietTicks: 0 } },
            },
          },
        ],
        through: 401,
      });
      await nextFrame();
    });
    expect(native.paneRenders.length).toBeGreaterThan(beforePersistent);
    expect(
      Boolean(native.paneRenders.at(-1)?.threads?.find((t) => t.id === 'captain-d')?.persistent),
    ).toBe(true);

    const beforeQuietTick = native.paneRenders.length;
    await act(async () => {
      emitEvent('river-pilot-rows', {
        entries: [
          {
            tbl: 'threads',
            key: 'captain-d',
            thread: 'captain-d',
            seq: 402,
            row: {
              id: 'captain-d',
              body: { ...captainD, persistent: { tickSecs: 3600, quietTicks: 2 } },
            },
          },
        ],
        through: 402,
      });
      await nextFrame();
    });
    expect(native.paneRenders.length).toBe(beforeQuietTick);
  });
});
