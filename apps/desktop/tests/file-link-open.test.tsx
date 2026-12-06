// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { act, useMemo, useState, useSyncExternalStore } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Markdown, ThreadFiles } from '../src/Markdown';
import { Files, type FileAccess } from '../src/hooks';
import { RecordPane } from '../src/RecordPane';
import { setHostsForTest } from '../src/hosts';
import {
  createNavigation,
  NAVIGATION_KEY,
  NavigationContext,
  type Navigation,
} from '../src/navigation';
import type { FilePreview } from '../src/fileBuffer';
import { defaultConfig, type Thread } from '../src/types';
import {
  FILE_ALTERNATE_HOST,
  OPEN_MACHINE_FILE,
  OPEN_WORKSPACE_DOCUMENT,
  type FileAlternateHostUpdate,
  type MachineFileRequest,
  type WorkspaceDocumentRequest,
  type WorkspaceState,
  type WorkspaceTab,
} from '../src/workspace';
import { clearDocumentCache } from '../src/documentCache';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/PlanEditor', () => ({ default: () => null }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));
const mockFileErrorCallbacks = new Map<string, (failed: boolean) => void>();

vi.mock('../src/FileEditor', () => ({
  default: ({
    path,
    host,
    location,
    errorChanged,
  }: {
    path: string;
    host: string | null;
    location?: { line: number; column: number; request: number };
    errorChanged?(failed: boolean): void;
  }) => {
    if (errorChanged) mockFileErrorCallbacks.set(path, errorChanged);
    return (
      <div
        data-testid="mock-file-editor"
        data-path={path}
        data-host={host ?? 'local'}
        data-line={location?.line ?? ''}
        data-request={location?.request ?? ''}
      >
        {path}
      </div>
    );
  },
}));
vi.mock('../src/ThreadInstructions', () => ({
  ThreadInstructions: () => <div data-testid="mock-instructions">Instructions body</div>,
  Scratchpad: () => <div data-testid="mock-scratchpad">Scratchpad body</div>,
}));

const VM_HOST = '891ac492-8727-4474-9462-e1953cd888c4';
const DASHBOARD_PATH = '/home/dev/notes/dashboard.html';
const instructionsTab: WorkspaceTab = { id: 'instructions', kind: 'instructions' };

const remoteThread: Thread = {
  id: '616847ff-4e57-4b4c-9e07-78585526fcc4',
  title: 'Remote workspace thread',
  cwd: '/home/dev/code/app',
  host: VM_HOST,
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
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

function Harness({
  history,
  thread = remoteThread,
  markdown,
  reveal = () => {},
  fail = () => {},
  takeover = false,
  initialVisible = true,
  onShowChat,
  readImage,
}: {
  history: Navigation;
  thread?: Thread;
  markdown?: string;
  reveal?(): void;
  fail?(error: unknown): void;
  takeover?: boolean;
  initialVisible?: boolean;
  onShowChat?(): void;
  readImage?: FileAccess['readImage'];
}) {
  const { current: entry } = useSyncExternalStore(history.subscribe, history.getState);
  const navigation = useMemo(() => ({ history, entry }), [history, entry]);
  const files = useMemo<FileAccess | undefined>(
    () => (readImage ? { local: true, readImage } : undefined),
    [readImage],
  );
  const [visible, setVisible] = useState(initialVisible);
  const openDocument = (document: string) => {
    window.dispatchEvent(
      new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
        detail: { document, threadId: thread.id } satisfies WorkspaceDocumentRequest,
      }),
    );
  };
  const body = (
    <NavigationContext value={navigation}>
      <ThreadFiles thread={thread}>
        {markdown && (
          <div className="markdown">
            <Markdown text={markdown} cwd={thread.cwd} openDocument={openDocument} />
          </div>
        )}
        <RecordPane
          key={thread.id}
          actionsTarget={null}
          visible={visible}
          takeover={takeover}
          showChat={() => {
            setVisible(false);
            onShowChat?.();
          }}
          config={defaultConfig}
          warps={[]}
          threads={[thread]}
          reveal={() => {
            setVisible(true);
            reveal();
          }}
          thread={thread}
          openPalette={() => {}}
          fail={fail}
          save={vi.fn()}
          finish={vi.fn()}
          select={(id) => history.navigate({ thread: id })}
          dates={{ from: '', to: '' }}
          setDates={() => {}}
        />
      </ThreadFiles>
    </NavigationContext>
  );
  return files ? <Files.Provider value={files}>{body}</Files.Provider> : body;
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  localStorage.clear();
  sessionStorage.clear();
  clearDocumentCache();
  mockFileErrorCallbacks.clear();
  setHostsForTest({
    self: { id: 'mac-self', name: 'laptop', os: 'macos', home: '/Users/dev' },
    hosts: [
      {
        id: VM_HOST,
        name: 'devbox',
        state: 'connected',
        daemon: { host: VM_HOST, os: 'linux', home: '/home/dev' },
      },
    ],
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  vi.useRealTimers();
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function activeTabId() {
  return container.querySelector('[role="tab"][aria-selected="true"]')?.id;
}

describe('remote-host file link opening, error reporting, and zero-jump loading', () => {
  it('opens a remote-host absolute file link cleanly via Markdown + RecordPane', async () => {
    const reveal = vi.fn();
    const fail = vi.fn();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'classify_path') {
        expect(args).toEqual({
          path: DASHBOARD_PATH,
          cwd: remoteThread.cwd,
          host: VM_HOST,
        });
        return { path: DASHBOARD_PATH, kind: 'file' };
      }
      if (command === 'preview_document') {
        expect(args).toEqual({
          path: DASHBOARD_PATH,
          cwd: remoteThread.cwd,
          host: VM_HOST,
        });
        return {
          kind: 'text',
          document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h1' },
        } satisfies FilePreview;
      }
      throw new Error(`Unexpected command: ${command}`);
    });

    const history = createNavigation({ thread: remoteThread.id }, sessionStorage);
    await act(async () =>
      root.render(
        <Harness
          history={history}
          markdown={`Details are on the [dashboard](${DASHBOARD_PATH}).`}
          reveal={reveal}
          fail={fail}
        />,
      ),
    );

    const link = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => {
      link.click();
    });

    await vi.waitFor(() =>
      expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`),
    );
    expect(reveal).toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-host'),
    ).toBe(VM_HOST);
  });

  it('focuses an already-open file tab immediately before preview_document resolves, with zero loading indicator', async () => {
    vi.useFakeTimers();
    const reveal = vi.fn();
    const fail = vi.fn();
    const dashboardTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`,
      kind: 'file',
      path: DASHBOARD_PATH,
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    const saved: WorkspaceState = {
      tabs: [instructionsTab, dashboardTab],
      active: instructionsTab.id,
      document: '',
    };
    localStorage.setItem(`river-pilot-workspace-${remoteThread.id}`, JSON.stringify(saved));

    const pendingPreview = deferred<FilePreview>();
    let previewCalls = 0;
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'classify_path') return { path: DASHBOARD_PATH, kind: 'file' };
      if (command === 'preview_document') {
        previewCalls++;
        return pendingPreview.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () =>
      root.render(
        <Harness
          history={history}
          markdown={`On the [dashboard](${DASHBOARD_PATH}).`}
          reveal={reveal}
          fail={fail}
        />,
      ),
    );
    expect(activeTabId()).toBe('tab-instructions');

    const link = container.querySelector<HTMLAnchorElement>('a.file-reference')!;
    await act(async () => {
      link.click();
    });

    // Already-open tab is focused immediately while preview_document is still pending,
    // and never displays a loading pill even past the 250ms delay.
    expect(activeTabId()).toBe(`tab-${dashboardTab.id}`);
    expect(reveal).toHaveBeenCalled();
    expect(previewCalls).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(container.querySelector('.file-opening')).toBeNull();

    // Background revalidation with the same canonical path settles cleanly with no duplicate tab.
    await act(async () => {
      pendingPreview.resolve({
        kind: 'text',
        document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h-reval' },
      });
      await pendingPreview.promise;
    });
    expect(activeTabId()).toBe(`tab-${dashboardTab.id}`);
    expect(container.querySelectorAll('[role="tab"]')).toHaveLength(2);
    expect(fail).not.toHaveBeenCalled();
  });

  it('defers paths containing .. segments to backend canonicalization instead of matching an open tab lexically', async () => {
    const openTargetTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, '/repo/target.md'])}`,
      kind: 'file',
      path: '/repo/target.md',
      cwd: '/repo',
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [openTargetTab], active: openTargetTab.id, document: '' }),
    );

    const previewPaths: string[] = [];
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        previewPaths.push((args as { path: string }).path);
        return {
          kind: 'text',
          document: { path: '/other/target.md', content: '# Symlink target', hash: 'h-sym' },
        } satisfies FilePreview;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: openTargetTab },
      sessionStorage,
    );
    await act(async () =>
      root.render(<Harness history={history} thread={{ ...remoteThread, cwd: '/repo' }} />),
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: '/repo/linked/../target.md',
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    await vi.waitFor(() =>
      expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, '/other/target.md'])}`),
    );
    expect(previewPaths).toEqual(['/repo/linked/../target.md']);
  });

  it('reveals a closed right panel and updates line location immediately while revalidating when the file tab is already active', async () => {
    const reveal = vi.fn();
    const dashboardTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`,
      kind: 'file',
      path: DASHBOARD_PATH,
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [dashboardTab], active: dashboardTab.id, document: '' }),
    );

    const pendingPreview = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') return pendingPreview.promise;
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: dashboardTab },
      sessionStorage,
    );
    await act(async () =>
      root.render(<Harness history={history} initialVisible={false} reveal={reveal} />),
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: `${DASHBOARD_PATH}#L42`,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    // Revealed and scrolled to line 42 immediately before preview_document resolves.
    expect(reveal).toHaveBeenCalledOnce();
    expect(activeTabId()).toBe(`tab-${dashboardTab.id}`);
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-line'),
    ).toBe('42');
    expect(container.querySelector('.file-opening')).toBeNull();

    // Resolving with the same canonical file keeps line 42 without re-triggering location request.
    const requestBefore = container
      .querySelector('[data-testid="mock-file-editor"]')
      ?.getAttribute('data-request');
    await act(async () => {
      pendingPreview.resolve({
        kind: 'text',
        document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h-42' },
      });
      await pendingPreview.promise;
    });
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-request'),
    ).toBe(requestBefore);
  });

  it('reports OPEN_WORKSPACE_DOCUMENT preview failures to the originating thread agent without a pane banner and preserves the active tab', async () => {
    const fail = vi.fn();
    const reported: unknown[] = [];
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        throw new Error('opening document /home/dev/notes/dashboard.html: permission denied');
      }
      if (command === 'act') {
        reported.push(args);
        return { sent: true };
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} fail={fail} />));

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: DASHBOARD_PATH,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    expect(reported).toContainEqual({
      action: {
        action: 'report_error',
        id: remoteThread.id,
        error: expect.stringContaining('permission denied'),
      },
    });
    expect(fail).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')).toBeNull();
    expect(activeTabId()).toBe('tab-instructions');
    expect(container.querySelector('[data-testid="mock-instructions"]')).not.toBeNull();
  });

  it('delays the loading indicator by >=250ms so fast loads show zero flicker, and overlays it without layout shift', async () => {
    vi.useFakeTimers();
    const pending = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') return pending.promise;
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} />));

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: DASHBOARD_PATH,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    // At 0ms and 200ms: no spinner flash yet.
    expect(container.querySelector('.file-opening')).toBeNull();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(container.querySelector('.file-opening')).toBeNull();

    // Past 250ms delay: subtle non-shifting overlay indicator appears.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    const openingEl = container.querySelector('.file-opening');
    expect(openingEl).not.toBeNull();
    expect(openingEl?.textContent).toContain('Opening file…');
    // Existing panel content remains visible while loading.
    expect(container.querySelector('[data-testid="mock-instructions"]')).not.toBeNull();

    // Verify CSS positions .file-opening out of normal document flow inside a positioned
    // .document-pane so panel content below the header never shifts vertically.
    const css = readFileSync(resolve(import.meta.dirname, '../src/style.css'), 'utf8');
    expect(css).toMatch(/\.document-pane\s*\{[^}]*position:\s*relative;/);
    expect(css).toMatch(/\.file-opening\s*\{[^}]*position:\s*absolute;/);

    // Resolve and verify indicator disappears and tab opens.
    await act(async () => {
      pending.resolve({
        kind: 'text',
        document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h1' },
      });
      await pending.promise;
    });
    expect(container.querySelector('.file-opening')).toBeNull();
    expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`);
  });

  it('does not flash any loading indicator when preview_document finishes in <250ms', async () => {
    vi.useFakeTimers();
    const pending = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') return pending.promise;
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} />));

    let sawOpeningFlash = false;
    const observer = new MutationObserver(() => {
      if (container.querySelector('.file-opening')) sawOpeningFlash = true;
    });
    observer.observe(container, { childList: true, subtree: true });

    try {
      await act(async () => {
        window.dispatchEvent(
          new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
            detail: {
              document: DASHBOARD_PATH,
              threadId: remoteThread.id,
            } satisfies WorkspaceDocumentRequest,
          }),
        );
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(100);
        if (container.querySelector('.file-opening')) sawOpeningFlash = true;
      });
      await act(async () => {
        pending.resolve({
          kind: 'text',
          document: { path: DASHBOARD_PATH, content: '<h1>Fast</h1>', hash: 'h-fast' },
        });
        await pending.promise;
        await vi.advanceTimersByTimeAsync(300);
      });
    } finally {
      observer.disconnect();
    }

    expect(sawOpeningFlash).toBe(false);
    expect(container.querySelector('.file-opening')).toBeNull();
    expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`);
  });

  it('survives history.amend() (e.g. FILE_ALTERNATE_HOST) and history.save() while preview_document is in flight, but cancels on real navigation', async () => {
    const existingTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, '/home/dev/notes/existing.md'])}`,
      kind: 'file',
      path: '/home/dev/notes/existing.md',
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [existingTab], active: existingTab.id, document: '' }),
    );

    const first = deferred<FilePreview>();
    const second = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        const path = (args as { path: string }).path;
        return path.includes('dashboard') ? first.promise : second.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: existingTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} />));

    // Start opening dashboard.html, then fire FILE_ALTERNATE_HOST (triggers history.amend) and history.save().
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: DASHBOARD_PATH,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(FILE_ALTERNATE_HOST, {
          detail: {
            host: VM_HOST,
            path: '/home/dev/notes/existing.md',
            alternateHost: { host: null, path: '/Users/dev/notes/existing.md' },
          } satisfies FileAlternateHostUpdate,
        }),
      );
      history.save();
    });
    await act(async () => {
      first.resolve({
        kind: 'text',
        document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h-amend' },
      });
      await first.promise;
    });
    expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`);

    // Now start opening another file, genuinely navigate back before it resolves -> must cancel.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: '/home/dev/notes/cancelled.md',
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    await act(async () => {
      history.go('back');
    });
    await act(async () => {
      second.resolve({
        kind: 'text',
        document: {
          path: '/home/dev/notes/cancelled.md',
          content: '# Cancelled',
          hash: 'h-cancel',
        },
      });
      await second.promise;
    });
    expect(activeTabId()).toBe(`tab-${existingTab.id}`);
  });

  it('allocates distinct anchor location request IDs across reload and Back history restoration', async () => {
    const anchoredTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`,
      kind: 'file',
      path: DASHBOARD_PATH,
      cwd: remoteThread.cwd,
      host: VM_HOST,
      location: { line: 10, column: 1, request: 1 },
    };
    // Simulate a reloaded session whose Back history holds an anchored file tab with request=1.
    const persisted = {
      back: [{ location: { thread: remoteThread.id, document: anchoredTab } }],
      current: { location: { thread: remoteThread.id, document: instructionsTab } },
      forward: [],
    };
    sessionStorage.setItem(NAVIGATION_KEY, JSON.stringify(persisted));
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({
        tabs: [anchoredTab, instructionsTab],
        active: instructionsTab.id,
        document: '',
      }),
    );

    const history = createNavigation({ thread: remoteThread.id }, sessionStorage);
    await act(async () => root.render(<Harness history={history} />));

    // Go Back to the restored anchored file (request = 1).
    await act(async () => {
      history.go('back');
    });
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-request'),
    ).toBe('1');

    // Click another anchor on the same file -> must allocate a strictly distinct request ID (> 1).
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') {
        return {
          kind: 'text',
          document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h-anchor' },
        } satisfies FilePreview;
      }
      return {};
    });
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: `${DASHBOARD_PATH}#L25`,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    const newRequest = Number(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-request'),
    );
    expect(newRequest).toBeGreaterThan(1);
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-line'),
    ).toBe('25');
  });

  it('does not bounce back to chat or abort openFileTab in takeover mode when no tab is active yet', async () => {
    const pending = deferred<FilePreview>();
    const onShowChat = vi.fn();
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') return pending.promise;
      return {};
    });

    const history = createNavigation({ thread: remoteThread.id }, sessionStorage);
    await act(async () =>
      root.render(
        <Harness
          history={history}
          takeover={true}
          initialVisible={false}
          onShowChat={onShowChat}
        />,
      ),
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: DASHBOARD_PATH,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    expect(onShowChat).not.toHaveBeenCalled();

    await act(async () => {
      pending.resolve({
        kind: 'text',
        document: { path: DASHBOARD_PATH, content: '<h1>Takeover</h1>', hash: 'h-t' },
      });
      await pending.promise;
    });

    expect(onShowChat).not.toHaveBeenCalled();
    expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`);
  });

  it('ignores stale concurrent openFileTab responses so an older click never opens ahead of or clobbers a newer click', async () => {
    const first = deferred<FilePreview>();
    const second = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        const path = (args as { path: string }).path;
        return path.includes('first') ? first.promise : second.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} />));

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_MACHINE_FILE, {
          detail: {
            path: '/home/dev/notes/first.html',
            host: VM_HOST,
            threadId: remoteThread.id,
          } satisfies MachineFileRequest,
        }),
      );
      window.dispatchEvent(
        new CustomEvent(OPEN_MACHINE_FILE, {
          detail: {
            path: '/home/dev/notes/second.html',
            host: VM_HOST,
            threadId: remoteThread.id,
          } satisfies MachineFileRequest,
        }),
      );
    });

    // Superseded first request settles before second: must NOT open first.html or cancel second's open.
    await act(async () => {
      first.resolve({
        kind: 'text',
        document: { path: '/home/dev/notes/first.html', content: '<h1>1</h1>', hash: '1' },
      });
      await first.promise;
    });
    expect(activeTabId()).toBe('tab-instructions');

    // Second request settles: opens second.html.
    await act(async () => {
      second.resolve({
        kind: 'text',
        document: { path: '/home/dev/notes/second.html', content: '<h1>2</h1>', hash: '2' },
      });
      await second.promise;
    });
    expect(activeTabId()).toBe(
      `tab-file:${JSON.stringify([VM_HOST, '/home/dev/notes/second.html'])}`,
    );
  });

  it('opens an absolute path even when the thread has an empty cwd', async () => {
    const noCwdThread: Thread = { ...remoteThread, cwd: '' };
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        expect(args).toEqual({
          path: DASHBOARD_PATH,
          cwd: '/home/dev/notes',
          host: VM_HOST,
        });
        return {
          kind: 'text',
          document: { path: DASHBOARD_PATH, content: '<h1>Dashboard</h1>', hash: 'h-empty-cwd' },
        } satisfies FilePreview;
      }
      return {};
    });

    const history = createNavigation({ thread: noCwdThread.id }, sessionStorage);
    await act(async () => root.render(<Harness history={history} thread={noCwdThread} />));

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: DASHBOARD_PATH,
            threadId: noCwdThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    await vi.waitFor(() =>
      expect(activeTabId()).toBe(`tab-file:${JSON.stringify([VM_HOST, DASHBOARD_PATH])}`),
    );
  });

  it('focuses already-open Windows tabs immediately for cwd-relative, drive-letter, file-URL, and UNC paths while revalidating, and defers .. paths', async () => {
    const winHost = 'win-host-1';
    const winCwd = 'C:\\repo';
    const winFile = 'C:\\repo\\src\\main.ts';
    const uncCwd = '\\\\fileserver\\team\\repo';
    const uncFile = '\\\\fileserver\\team\\repo\\src\\app.ts';
    const winTab: WorkspaceTab = {
      id: `file:${JSON.stringify([winHost, winFile])}`,
      kind: 'file',
      path: winFile,
      cwd: winCwd,
      host: winHost,
    };
    const uncTab: WorkspaceTab = {
      id: `file:${JSON.stringify([winHost, uncFile])}`,
      kind: 'file',
      path: uncFile,
      cwd: uncCwd,
      host: winHost,
    };
    const winThread: Thread = { ...remoteThread, id: 'win-thread', cwd: winCwd, host: winHost };
    localStorage.setItem(
      `river-pilot-workspace-${winThread.id}`,
      JSON.stringify({
        tabs: [instructionsTab, winTab, uncTab],
        active: instructionsTab.id,
        document: '',
      }),
    );

    const pendingPreviews: Array<{ path: string; gate: ReturnType<typeof deferred<FilePreview>> }> =
      [];
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        const path = (args as { path: string }).path;
        const gate = deferred<FilePreview>();
        pendingPreviews.push({ path, gate });
        return gate.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: winThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} thread={winThread} />));

    // 1. Windows cwd-relative backslash path focuses open canonical tab IMMEDIATELY before preview_document resolves.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: 'src\\main.ts',
            threadId: winThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${winTab.id}`);
    expect(container.querySelector('.file-opening')).toBeNull();

    // 2. file:///c:/repo/src/main.ts (lowercase drive + forward slashes -> /c:/...) focuses the same open tab immediately.
    await act(async () => {
      history.navigate({ thread: winThread.id, document: instructionsTab });
    });
    expect(activeTabId()).toBe('tab-instructions');
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: 'file:///c:/repo/src/main.ts#L12',
            threadId: winThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${winTab.id}`);
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-line'),
    ).toBe('12');

    // 3. Windows cwd-relative forward-slash path also focuses immediately.
    await act(async () => {
      history.navigate({ thread: winThread.id, document: instructionsTab });
    });
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: './src/main.ts',
            threadId: winThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${winTab.id}`);

    // 4. UNC path focuses open UNC tab immediately before preview_document resolves.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_MACHINE_FILE, {
          detail: {
            path: '\\\\fileserver\\team\\repo\\src\\app.ts',
            host: winHost,
            threadId: winThread.id,
          } satisfies MachineFileRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${uncTab.id}`);

    // 5. Windows .. segments (both cwd-relative and drive-absolute) do NOT focus winTab; they wait for backend canonicalization.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: 'junction\\..\\main.ts',
            threadId: winThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    // Still on uncTab until backend canonicalizes the .. path.
    expect(activeTabId()).toBe(`tab-${uncTab.id}`);
    const junctionCall = pendingPreviews.at(-1)!;
    expect(junctionCall.path).toBe('junction\\..\\main.ts');
    await act(async () => {
      junctionCall.gate.resolve({
        kind: 'text',
        document: { path: 'D:\\other\\target.ts', content: 'export {};', hash: 'h-win-sym' },
      });
      await junctionCall.gate.promise;
    });
    expect(activeTabId()).toBe(`tab-file:${JSON.stringify([winHost, 'D:\\other\\target.ts'])}`);

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_MACHINE_FILE, {
          detail: {
            path: 'C:\\repo\\junction\\..\\main.ts',
            host: winHost,
            threadId: winThread.id,
          } satisfies MachineFileRequest,
        }),
      );
    });
    expect(pendingPreviews.at(-1)?.path).toBe('C:\\repo\\junction\\..\\main.ts');
  });

  it('revalidates an existing external (too_large) tab via preview_document and transitions it to an editable file tab once repaired', async () => {
    const reportPath = '/home/dev/notes/report.txt';
    const externalTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, reportPath])}`,
      kind: 'external',
      path: reportPath,
      cwd: remoteThread.cwd,
      host: VM_HOST,
      reason: 'too_large',
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [externalTab], active: externalTab.id, document: '' }),
    );

    let previewCalls = 0;
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        previewCalls++;
        expect(args).toEqual({ path: reportPath, cwd: remoteThread.cwd, host: VM_HOST });
        return {
          kind: 'text',
          document: { path: reportPath, content: 'shrunk report', hash: 'h-small' },
        } satisfies FilePreview;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: externalTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} />));
    expect(container.querySelector('[data-testid="mock-file-editor"]')).toBeNull();

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: reportPath,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    await vi.waitFor(() =>
      expect(container.querySelector('[data-testid="mock-file-editor"]')).not.toBeNull(),
    );
    expect(previewCalls).toBe(1);
    expect(container.querySelectorAll('[role="tab"]')).toHaveLength(1);
    expect(activeTabId()).toBe(`tab-${externalTab.id}`);
    expect(
      container.querySelector('[data-testid="mock-file-editor"]')?.getAttribute('data-path'),
    ).toBe(reportPath);
  });

  it('preserves immediate focus and revalidates failed text tabs and real loaded image tabs when files change type (empty text -> PNG -> text)', async () => {
    const chartPath = '/home/dev/notes/chart.png';
    const chartTabId = `file:${JSON.stringify([VM_HOST, chartPath])}`;
    const initialTextTab: WorkspaceTab = {
      id: chartTabId,
      kind: 'file',
      path: chartPath,
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({
        tabs: [instructionsTab, initialTextTab],
        active: instructionsTab.id,
        document: '',
      }),
    );

    const pendingImage = deferred<FilePreview>();
    const pendingText = deferred<FilePreview>();
    let previewCalls = 0;
    const pngDataUrl =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      url: pngDataUrl,
      path,
    }));
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document') {
        previewCalls++;
        return previewCalls === 1 ? pendingImage.promise : pendingText.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} readImage={readImage} />));
    expect(activeTabId()).toBe('tab-instructions');

    // Simulate FileEditor's watcher failing with "not editable text" after PNG bytes were written.
    const reportEditorError = mockFileErrorCallbacks.get(chartPath);
    expect(reportEditorError).toBeDefined();
    act(() => reportEditorError!(true));

    // Clicking chart.png focuses the tab IMMEDIATELY before preview_document resolves, AND revalidates.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: chartPath,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${chartTabId}`);
    expect(previewCalls).toBe(1);
    expect(container.querySelector('.file-opening')).toBeNull();

    // Resolving preview_document as an image transitions the tab in place to the real ImagePreview.
    await act(async () => {
      pendingImage.resolve({ kind: 'image', path: chartPath });
      await pendingImage.promise;
    });
    await vi.waitFor(() => expect(container.querySelector('.image-preview img')).not.toBeNull());
    expect(container.querySelector('[data-testid="mock-file-editor"]')).toBeNull();
    expect(container.querySelectorAll('[role="tab"]')).toHaveLength(2);
    // Real ImagePreview loaded cleanly with no error button.
    expect(container.querySelector('.image-error')).toBeNull();

    // Switch back to Instructions, then suppose the PNG on disk is replaced with plain text
    // (real ImagePreview has no FS watcher, so it still displays its loaded image without an error).
    await act(async () => {
      history.navigate({ thread: remoteThread.id, document: instructionsTab });
    });
    expect(activeTabId()).toBe('tab-instructions');

    // Clicking chart.png focuses the image tab IMMEDIATELY while silently revalidating via preview_document.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: chartPath,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${chartTabId}`);
    expect(previewCalls).toBe(2);
    expect(container.querySelector('.file-opening')).toBeNull();

    // When preview_document returns text, the tab transitions in place to FileEditor.
    await act(async () => {
      pendingText.resolve({
        kind: 'text',
        document: { path: chartPath, content: 'plain text again', hash: 'h-txt' },
      });
      await pendingText.promise;
    });
    expect(container.querySelector('[data-testid="mock-file-editor"]')).not.toBeNull();
    expect(container.querySelector('.image-preview img')).toBeNull();
    expect(container.querySelectorAll('[role="tab"]')).toHaveLength(2);
  });

  it('real FileEditor reports errorChanged(true) on watcher error and errorChanged(false) on recovery and unmount', async () => {
    const { listen } = await import('@tauri-apps/api/event');
    let fileChangedHandler:
      | ((event: { payload: { token: string; error?: string; document?: unknown } }) => void)
      | undefined;
    vi.mocked(listen).mockImplementation(async (eventName, handler) => {
      if (eventName === 'file-changed') {
        fileChangedHandler = handler as typeof fileChangedHandler;
      }
      return () => {};
    });
    let watchToken = '';
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'watch_document') {
        watchToken = (args as { token: string }).token;
        return { path: '/home/dev/notes/chart.png', content: '', hash: 'h0' };
      }
      return {};
    });

    const { default: RealFileEditor } =
      await vi.importActual<typeof import('../src/FileEditor')>('../src/FileEditor');
    const errorChanged = vi.fn();
    const editorContainer = document.createElement('div');
    document.body.append(editorContainer);
    const editorRoot = createRoot(editorContainer);
    try {
      await act(async () => {
        editorRoot.render(
          <RealFileEditor
            path="/home/dev/notes/chart.png"
            cwd="/home/dev/code/app"
            host={VM_HOST}
            active={true}
            dirtyChanged={() => {}}
            errorChanged={errorChanged}
            commands={{ current: null }}
            renamed={() => {}}
            viewActions={null}
            openDocument={() => {}}
          />,
        );
      });
      await vi.waitFor(() => expect(watchToken).not.toBe(''));
      expect(errorChanged).toHaveBeenLastCalledWith(false);

      // Watcher reports "not editable text" after PNG bytes are written.
      await act(async () => {
        fileChangedHandler?.({ payload: { token: watchToken, error: 'not editable text' } });
      });
      expect(errorChanged).toHaveBeenLastCalledWith(true);

      // Unmount clears the error state.
      await act(async () => editorRoot.unmount());
      expect(errorChanged).toHaveBeenLastCalledWith(false);
    } finally {
      editorContainer.remove();
    }
  });

  it('defers legacy remote-qualified cwds to preview_document so they never match an identically named local tab', async () => {
    const localTab: WorkspaceTab = {
      id: 'file:/repo/config',
      kind: 'file',
      path: '/repo/config',
      cwd: '/repo',
      host: null,
    };
    const legacySshThread: Thread = {
      ...remoteThread,
      id: 'legacy-ssh-thread',
      cwd: '/repo',
      remote: 'box',
      host: undefined,
    };
    localStorage.setItem(
      `river-pilot-workspace-${legacySshThread.id}`,
      JSON.stringify({
        tabs: [instructionsTab, localTab],
        active: instructionsTab.id,
        document: '',
      }),
    );

    const previewArgs: unknown[] = [];
    const reported: unknown[] = [];
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        previewArgs.push(args);
        throw new Error('legacy remote cwd rejected: box:/repo');
      }
      if (command === 'act') {
        reported.push(args);
        return { sent: true };
      }
      return {};
    });

    const history = createNavigation(
      { thread: legacySshThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} thread={legacySshThread} />));
    expect(activeTabId()).toBe('tab-instructions');

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: '/repo/config',
            threadId: legacySshThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    // Must NOT focus the local /repo/config tab; must defer to backend preview_document with box:/repo.
    expect(previewArgs).toEqual([{ path: '/repo/config', cwd: 'box:/repo' }]);
    expect(activeTabId()).toBe('tab-instructions');
    expect(reported).toContainEqual({
      action: {
        action: 'report_error',
        id: legacySshThread.id,
        error: expect.stringContaining('box:/repo'),
      },
    });
  });

  it('refreshes a loaded image tab when its file is replaced with new image bytes on disk', async () => {
    const imgPath = '/home/dev/notes/updated.png';
    const imgTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, imgPath])}`,
      kind: 'image',
      path: imgPath,
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [imgTab], active: imgTab.id, document: '' }),
    );

    const pngV1 =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
    const pngV2 =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
    let reads = 0;
    const readImage = vi.fn<FileAccess['readImage']>(async (path) => {
      reads++;
      return { url: reads === 1 ? pngV1 : pngV2, path };
    });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document')
        return { kind: 'image', path: imgPath } satisfies FilePreview;
      return {};
    });

    const history = createNavigation({ thread: remoteThread.id, document: imgTab }, sessionStorage);
    await act(async () => root.render(<Harness history={history} readImage={readImage} />));
    await vi.waitFor(() =>
      expect(container.querySelector('.image-preview img')?.getAttribute('src')).toBe(pngV1),
    );

    // Re-click link after disk bytes changed to a new PNG -> re-reads and renders pngV2.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: imgPath,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    await vi.waitFor(() =>
      expect(container.querySelector('.image-preview img')?.getAttribute('src')).toBe(pngV2),
    );
    expect(reads).toBe(2);
  });

  it('applies the new canonical tab when a loaded image path is replaced by a symlink to another image', async () => {
    const linkPath = '/home/dev/notes/chart.png';
    const targetPath = '/home/dev/notes/target-chart.png';
    const linkTab: WorkspaceTab = {
      id: `file:${JSON.stringify([VM_HOST, linkPath])}`,
      kind: 'image',
      path: linkPath,
      cwd: remoteThread.cwd,
      host: VM_HOST,
    };
    localStorage.setItem(
      `river-pilot-workspace-${remoteThread.id}`,
      JSON.stringify({ tabs: [linkTab], active: linkTab.id, document: '' }),
    );

    const pngOld =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
    const pngTarget =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      url: path === targetPath ? pngTarget : pngOld,
      path,
    }));
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document')
        return { kind: 'image', path: targetPath } satisfies FilePreview;
      return {};
    });

    const history = createNavigation(
      { thread: remoteThread.id, document: linkTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} readImage={readImage} />));
    await vi.waitFor(() =>
      expect(container.querySelector('.image-preview img')?.getAttribute('src')).toBe(pngOld),
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: linkPath,
            threadId: remoteThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });

    const targetTabId = `file:${JSON.stringify([VM_HOST, targetPath])}`;
    await vi.waitFor(() => expect(activeTabId()).toBe(`tab-${targetTabId}`));
    await vi.waitFor(() =>
      expect(
        container
          .querySelector('.workspace-panel:not([hidden]) .image-preview img')
          ?.getAttribute('src'),
      ).toBe(pngTarget),
    );
  });

  it('loads workspace image tabs whose paths contain # or % characters on POSIX and Windows', async () => {
    const specialPath = '/Users/ada/Desktop/mockup #2 100%.png';
    const pngDataUrl =
      'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
    const localThread: Thread = {
      ...remoteThread,
      id: 'local-special-image',
      cwd: '/Users/ada/Desktop',
      host: undefined,
    };
    const imageTab: WorkspaceTab = {
      id: `file:${specialPath}`,
      kind: 'image',
      path: specialPath,
      cwd: localThread.cwd,
      host: null,
    };
    localStorage.setItem(
      `river-pilot-workspace-${localThread.id}`,
      JSON.stringify({ tabs: [instructionsTab, imageTab], active: imageTab.id, document: '' }),
    );

    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      url: pngDataUrl,
      path,
    }));
    const history = createNavigation(
      { thread: localThread.id, document: imageTab },
      sessionStorage,
    );
    await act(async () =>
      root.render(<Harness history={history} thread={localThread} readImage={readImage} />),
    );
    await vi.waitFor(() =>
      expect(container.querySelector('.image-preview img')?.getAttribute('src')).toBe(pngDataUrl),
    );
    expect(readImage).toHaveBeenCalledWith(specialPath, localThread.cwd, null);
    expect(container.querySelector('.image-error')).toBeNull();
  });

  it('revalidates a healthy open text tab when its file is atomically replaced with a symlink to another file', async () => {
    const originalPath = '/repo/notes.md';
    const symlinkTarget = '/other/notes.md';
    const localThread: Thread = {
      ...remoteThread,
      id: 'local-thread',
      cwd: '/repo',
      host: undefined,
    };
    const openTabEntry: WorkspaceTab = {
      id: `file:${originalPath}`,
      kind: 'file',
      path: originalPath,
      cwd: '/repo',
      host: null,
    };
    localStorage.setItem(
      `river-pilot-workspace-${localThread.id}`,
      JSON.stringify({
        tabs: [instructionsTab, openTabEntry],
        active: instructionsTab.id,
        document: '',
      }),
    );

    const pendingPreview = deferred<FilePreview>();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'preview_document') {
        expect(args).toEqual({ path: originalPath, cwd: '/repo' });
        return pendingPreview.promise;
      }
      return {};
    });

    const history = createNavigation(
      { thread: localThread.id, document: instructionsTab },
      sessionStorage,
    );
    await act(async () => root.render(<Harness history={history} thread={localThread} />));

    // Clicking /repo/notes.md focuses the existing healthy tab immediately (0ms, no loading pill).
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: {
            document: originalPath,
            threadId: localThread.id,
          } satisfies WorkspaceDocumentRequest,
        }),
      );
    });
    expect(activeTabId()).toBe(`tab-${openTabEntry.id}`);
    expect(container.querySelector('.file-opening')).toBeNull();

    // Background revalidation sees the atomic symlink target /other/notes.md with updated content
    // and switches to the canonical /other/notes.md editor so subsequent target edits are watched.
    await act(async () => {
      pendingPreview.resolve({
        kind: 'text',
        document: { path: symlinkTarget, content: '# Target edited', hash: 'h-target-2' },
      });
      await pendingPreview.promise;
    });
    expect(activeTabId()).toBe(`tab-file:${symlinkTarget}`);
    expect(
      container
        .querySelector('.workspace-panel:not([hidden]) [data-testid="mock-file-editor"]')
        ?.getAttribute('data-path'),
    ).toBe(symlinkTarget);
  });
});
