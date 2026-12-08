// @vitest-environment jsdom
import { act, useMemo, useSyncExternalStore } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { EditorView } from 'codemirror';
import {
  clearDocumentCache,
  getCachedDocument,
  rememberCachedDocument,
} from '../src/documentCache';
import { DaemonCapabilities, FileHost, FileThread } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import {
  createNavigation,
  NavigationContext,
  savedThreadLocation,
  type Navigation,
} from '../src/navigation';
import { clearPageGrants } from '../src/pageBridge';
import { deliverPagePreview } from '../src/pagePreview';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Thread } from '../src/types';
import { OPEN_MACHINE_FILE, type MachineFileRequest } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn(async () => undefined),
  revealItemInDir: vi.fn(),
}));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
const { submit } = vi.hoisted(() => ({ submit: vi.fn(async () => undefined) }));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  submit,
}));
vi.mock('../src/compose', async (original) => ({
  ...(await original<typeof import('../src/compose')>()),
  useLaunchCommitted: () => true,
}));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));
vi.mock('../src/PlanEditor', () => ({ default: () => null }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/ThreadInstructions', () => ({
  ThreadInstructions: () => null,
  Scratchpad: () => null,
}));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => undefined),
  backend: vi.fn(async () => undefined),
  workflow: vi.fn(async () => undefined),
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const VM_HOST = 'vm-dev-host-id';
const MAC_HOST = 'mac-local-host-id';
const DASHBOARD_HTML_V1 = `<!doctype html><html><head><title>CoS Dashboard</title></head><body><h1>Chief of Staff v1</h1><p>${'status '.repeat(1200)}</p></body></html>`;
const DASHBOARD_HTML_V2 = `<!doctype html><html><head><title>CoS Dashboard</title></head><body><h1>Chief of Staff v2</h1><p>${'updated '.repeat(1200)}</p></body></html>`;

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
  reject(error: unknown): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeThread(id: string, overrides: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: '/home/dev/notes',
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
    ...overrides,
  };
}

function Harness({
  history,
  threads,
  pageReplies = false,
}: {
  history: Navigation;
  threads: Thread[];
  pageReplies?: boolean;
}) {
  const { current: entry } = useSyncExternalStore(history.subscribe, history.getState);
  const navigation = useMemo(() => ({ history, entry }), [history, entry]);
  const selected = threads.find((item) => item.id === entry.location.thread);
  const selectedHost = selected?.host && selected.host !== MAC_HOST ? selected.host : null;
  return (
    <DaemonCapabilities value={['page_reply']}>
      <FileHost value={selectedHost}>
        <FileThread value={selected?.id}>
          <NavigationContext value={navigation}>
            <RecordPane
              key={selected?.id ?? ''}
              actionsTarget={null}
              visible
              config={{ ...defaultConfig, pageReplies }}
              warps={[]}
              threads={threads}
              reveal={() => {}}
              thread={selected}
              openPalette={() => {}}
              fail={() => {}}
              select={(id) => history.navigate(savedThreadLocation(id))}
              dates={{ from: '', to: '' }}
              setDates={() => {}}
              save={vi.fn(async () => undefined)}
              finish={vi.fn(async () => undefined)}
            />
          </NavigationContext>
        </FileThread>
      </FileHost>
    </DaemonCapabilities>
  );
}

let container: HTMLDivElement;
let root: Root;
let nextSession = 1;
const openedSessions: {
  session: string;
  html: string;
  cwd: string | null;
  host: string | null;
  sha256: string;
}[] = [];
const closedSessions: string[] = [];
const listeners = new Map<string, Set<(event: { payload: unknown }) => void>>();

function emitEvent(name: string, payload: unknown) {
  for (const handler of [...(listeners.get(name) ?? [])]) handler({ payload });
}

function shaFor(html: string): string {
  let acc = 0;
  for (let i = 0; i < html.length; i++) acc = (acc * 31 + html.charCodeAt(i)) >>> 0;
  return acc.toString(16).padStart(64, '0');
}

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  clearDocumentCache();
  nextSession = 1;
  openedSessions.length = 0;
  closedSessions.length = 0;
  listeners.clear();
  submit.mockReset();
  submit.mockResolvedValue(undefined);
  clearPageGrants();
  setHostsForTest({
    self: { id: MAC_HOST, name: 'mac', os: 'macos', home: '/Users/dev' },
    hosts: [
      {
        id: VM_HOST,
        name: 'vm-dev',
        state: 'connected',
        daemon: {
          host: VM_HOST,
          name: 'vm-dev',
          capabilities: ['page_reply'],
          os: 'linux',
          home: '/home/dev',
        },
      },
    ],
  });
  vi.mocked(listen).mockImplementation(async (name, handler) => {
    let set = listeners.get(name);
    if (!set) listeners.set(name, (set = new Set()));
    const wrapped = handler as (event: { payload: unknown }) => void;
    set.add(wrapped);
    return () => {
      set?.delete(wrapped);
    };
  });
  // jsdom lays nothing out; CodeMirror measures text through ranges.
  Object.defineProperty(Range.prototype, 'getClientRects', {
    configurable: true,
    value: () => [],
  });
  Object.defineProperty(Range.prototype, 'getBoundingClientRect', {
    configurable: true,
    value: () => ({ left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 }),
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (Range.prototype as Partial<Range>).getClientRects;
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  clearDocumentCache();
  vi.clearAllMocks();
});

function installPreviewHandlers(
  onCommand: (command: string, args: Record<string, unknown>) => Promise<unknown> | unknown,
) {
  vi.mocked(invoke).mockImplementation(async (command, rawArgs) => {
    const args = (rawArgs ?? {}) as Record<string, unknown>;
    if (command === 'page_preview_open') {
      const html = String(args.html ?? '');
      const session = `sess-${nextSession++}`;
      const sha256 = shaFor(html);
      openedSessions.push({
        session,
        html,
        cwd: (args.cwd as string | null) ?? null,
        host: (args.host as string | null) ?? null,
        sha256,
      });
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html`, sha256 };
    }
    if (command === 'page_preview_close') {
      closedSessions.push(String(args.session));
      return undefined;
    }
    if (command === 'unwatch_document') return undefined;
    return onCommand(command, args);
  });
}

describe('HTML preview fast thread switch-back', () => {
  it('renders cached HTML immediately on switch A -> B -> A with delayed remote watch_document, without reloading iframe on identical revalidation', async () => {
    const path = '/home/dev/notes/dashboard.html';
    const chief = makeThread('chief', { title: 'Chief of Staff', document: path });
    const worker = makeThread('worker', { title: 'Worker' });
    const threads = [chief, worker];

    let watchCalls = 0;
    let delayedWatch: Deferred<{ path: string; content: string; hash: string }> | null = null;
    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' } };
      }
      if (command === 'watch_document') {
        watchCalls++;
        if (delayedWatch) return delayedWatch.promise;
        return { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={threads} />));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(watchCalls).toBe(1);

    // Switch A -> B.
    await act(async () => history.navigate(savedThreadLocation('worker')));
    expect(container.querySelector('iframe.html-preview')).toBeNull();

    // Gate remote watch_document on switch-back to simulate slow VM RTT (e.g. 200 ms).
    delayedWatch = deferred();
    const opensBeforeSwitchBack = openedSessions.length;

    // Switch B -> A.
    await act(async () => history.navigate(savedThreadLocation('chief')));

    // Must paint cached HTML immediately with ZERO "Opening file…" flash while watch_document is still pending.
    expect(container.textContent).not.toContain('Opening file…');
    expect(container.querySelector('.cm-editor')).toBeNull();
    const frameDuringRevalidate = container.querySelector('iframe.html-preview');
    expect(frameDuringRevalidate).not.toBeNull();
    expect(frameDuringRevalidate!.getAttribute('sandbox')).toBe('allow-scripts');
    expect(openedSessions.length).toBe(opensBeforeSwitchBack + 1);
    expect(openedSessions.at(-1)!.html).toBe(DASHBOARD_HTML_V1);

    // Background revalidation must have been started.
    await vi.waitFor(() => expect(watchCalls).toBe(2));

    // Revalidation returns identical bytes: MUST NOT reopen page_preview_open or reload iframe.
    await act(async () =>
      delayedWatch!.resolve({ path, content: DASHBOARD_HTML_V1, hash: 'h-v1' }),
    );
    expect(openedSessions.length).toBe(opensBeforeSwitchBack + 1);
    expect(container.querySelector('iframe.html-preview')).toBe(frameDuringRevalidate);
  });

  it('seeds FileEditor from preview_document on initial open without waiting for a second remote watch_document RTT', async () => {
    const path = '/home/dev/notes/dashboard-first-open.html';
    const chief = makeThread('chief-first', { title: 'Chief First', document: path });
    const watchGate = deferred<{ path: string; content: string; hash: string }>();
    let previewCalls = 0;
    let watchCalls = 0;

    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        previewCalls++;
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-first' } };
      }
      if (command === 'watch_document') {
        watchCalls++;
        return watchGate.promise;
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-first' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief]} />));

    // After preview_document resolves, FileEditor should immediately render HtmlPreview even though watch_document has not returned yet!
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(previewCalls).toBe(1);
    expect(container.textContent).not.toContain('Opening file…');
    const frameBeforeWatch = container.querySelector('iframe.html-preview');
    const opensBeforeWatch = openedSessions.length;

    await vi.waitFor(() => expect(watchCalls).toBe(1));
    await act(async () => watchGate.resolve({ path, content: DASHBOARD_HTML_V1, hash: 'h-first' }));
    expect(openedSessions.length).toBe(opensBeforeWatch);
    expect(container.querySelector('iframe.html-preview')).toBe(frameBeforeWatch);
  });

  it('updates cleanly to new bytes and sha256 when remote file changed while away', async () => {
    const path = '/home/dev/notes/dashboard-changed.html';
    const chief = makeThread('chief-chg', { title: 'Chief', document: path });
    const worker = makeThread('worker-chg', { title: 'Worker' });

    let delayedWatch: Deferred<{ path: string; content: string; hash: string }> | null = null;
    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' } };
      }
      if (command === 'watch_document') {
        if (delayedWatch) return delayedWatch.promise;
        return { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-chg' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief, worker]} />));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

    await act(async () => history.navigate(savedThreadLocation('worker-chg')));
    delayedWatch = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-chg')));

    const staleFrame = container.querySelector('iframe.html-preview')!;
    expect(staleFrame).not.toBeNull();
    const staleSession = openedSessions.at(-1)!;
    expect(staleSession.html).toBe(DASHBOARD_HTML_V1);

    // Remote file changed to v2 while away.
    await act(async () =>
      delayedWatch!.resolve({ path, content: DASHBOARD_HTML_V2, hash: 'h-v2' }),
    );
    const updatedFrame = container.querySelector('iframe.html-preview')!;
    expect(updatedFrame).not.toBe(staleFrame);
    expect(openedSessions.at(-1)!.html).toBe(DASHBOARD_HTML_V2);
    expect(openedSessions.at(-1)!.sha256).toBe(shaFor(DASHBOARD_HTML_V2));
    expect(closedSessions).toContain(staleSession.session);
  });

  it('transitions cleanly to error state and drops stale HTML when remote file was deleted while away', async () => {
    const path = '/home/dev/notes/dashboard-deleted.html';
    const chief = makeThread('chief-del', { title: 'Chief', document: path });
    const worker = makeThread('worker-del', { title: 'Worker' });

    let delayedWatch: Deferred<{ path: string; content: string; hash: string }> | null = null;
    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' } };
      }
      if (command === 'watch_document') {
        if (delayedWatch) return delayedWatch.promise;
        return { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-del' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief, worker]} />));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

    await act(async () => history.navigate(savedThreadLocation('worker-del')));
    delayedWatch = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-del')));

    expect(container.querySelector('iframe.html-preview')).not.toBeNull();

    // Remote file was deleted while away.
    await act(async () => delayedWatch!.reject(new Error('No such file or directory')));

    expect(container.querySelector('iframe.html-preview')).toBeNull();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      'No such file or directory',
    );
    expect(container.textContent).not.toContain('Opening file…');

    // Switching away and back again must NOT resurrect deleted HTML from cache.
    await act(async () => history.navigate(savedThreadLocation('worker-del')));
    delayedWatch = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-del')));
    expect(container.querySelector('iframe.html-preview')).toBeNull();
    expect(container.textContent).toContain('Opening file…');
  });

  it('persists page_replies Always and Never grants across thread switch A -> B -> A and file edit/revert while hidden, attaching live sha256', async () => {
    const path = '/home/dev/notes/dashboard-replies.html';
    const chief = makeThread('chief-rep', { title: 'Chief', document: path });
    const worker = makeThread('worker-rep', { title: 'Worker', document: path });
    let watchToken = '';

    installPreviewHandlers(async (command, args) => {
      if (command === 'preview_document') {
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' } };
      }
      if (command === 'watch_document') {
        watchToken = String(args.token ?? '');
        return { path, content: DASHBOARD_HTML_V1, hash: 'h-v1' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-rep' }, sessionStorage);
    await act(async () =>
      root.render(<Harness history={history} threads={[chief, worker]} pageReplies />),
    );
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

    const clickReply = async (text: string) => {
      const frame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
      const session = /^river-pilot-page:\/\/([^/]+)\//.exec(frame.getAttribute('src')!)![1];
      frame.focus();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session, at: Date.now() });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: frame.contentWindow,
            origin: 'null',
            data: { type: 'river-pilot.reply', text },
          }),
        );
      });
    };

    const submitted = () =>
      (submit.mock.calls as unknown as [{ page?: { sha256?: string } }][]).map(([entry]) => entry);

    // 1. Grant Always on thread A.
    await clickReply('First action');
    const alwaysBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Always',
    )!;
    expect(alwaysBtn).toBeDefined();
    await act(async () => alwaysBtn.click());
    expect(submit).toHaveBeenCalledTimes(1);
    expect(submitted()[0].page?.sha256).toBe(shaFor(DASHBOARD_HTML_V1));

    // 2. Switch A -> B: same file on thread B asks separately; choose Never for B.
    await act(async () => history.navigate(savedThreadLocation('worker-rep')));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(container.querySelector('.html-preview-replies-toggle')).toBeNull();
    await clickReply('For B');
    expect(container.querySelector('.html-preview-permission')).not.toBeNull();
    const neverBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Never',
    )!;
    await act(async () => neverBtn.click());
    expect(
      container.querySelector('.html-preview-replies-toggle[aria-pressed="false"]'),
    ).not.toBeNull();
    expect(submit).toHaveBeenCalledTimes(1);

    // 3. Switch B -> A: cached HTML paints immediately and Always grant on A SURVIVES!
    await act(async () => history.navigate(savedThreadLocation('chief-rep')));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(
      container.querySelector('.html-preview-replies-toggle[aria-pressed="true"]'),
    ).not.toBeNull();

    await clickReply('After switch');
    expect(container.querySelector('.html-preview-permission')).toBeNull();
    expect(submit).toHaveBeenCalledTimes(2);

    // 4. Switch A -> B: Never grant on B also SURVIVES!
    await act(async () => history.navigate(savedThreadLocation('worker-rep')));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(
      container.querySelector('.html-preview-replies-toggle[aria-pressed="false"]'),
    ).not.toBeNull();
    await clickReply('B still blocked');
    expect(container.querySelector('.html-preview-permission')).toBeNull();
    expect(submit).toHaveBeenCalledTimes(2);

    // 5. Switch back to A, switch to Editor, edit on disk (v1 -> v2), switch back to Preview:
    //    Always grant SURVIVES and next reply carries v2's live sha256!
    await act(async () => history.navigate(savedThreadLocation('chief-rep')));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

    const editorBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Editor',
    )!;
    await act(async () => editorBtn.click());
    expect(container.querySelector('iframe.html-preview')).toBeNull();

    await act(async () => {
      emitEvent('file-changed', {
        token: watchToken,
        document: { path, content: DASHBOARD_HTML_V2, hash: 'h-v2' },
      });
    });

    const previewBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Preview',
    )!;
    await act(async () => previewBtn.click());
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    expect(
      container.querySelector('.html-preview-replies-toggle[aria-pressed="true"]'),
    ).not.toBeNull();

    await clickReply('After v2 edit');
    expect(container.querySelector('.html-preview-permission')).toBeNull();
    expect(submit).toHaveBeenCalledTimes(3);
    expect(submitted()[2].page?.sha256).toBe(shaFor(DASHBOARD_HTML_V2));
  });

  it('isolates cached HTML across hosts even for identical file paths and updates cache on local saves and file-changed events', async () => {
    const sharedPath = '/shared/dashboard.html';
    const vmHtml = '<h1>VM copy</h1>';
    const macHtml = '<h1>Mac copy</h1>';
    const vmThread = makeThread('vm-t', {
      title: 'VM',
      cwd: '/shared',
      host: VM_HOST,
      document: sharedPath,
    });
    const macThread = makeThread('mac-t', {
      title: 'Mac',
      cwd: '/shared',
      host: MAC_HOST,
      document: sharedPath,
    });
    let vmWatchGate: Deferred<{ path: string; content: string; hash: string }> | null = null;
    let macWatchGate: Deferred<{ path: string; content: string; hash: string }> | null = null;

    installPreviewHandlers(async (command, args) => {
      const isVm = args.host === VM_HOST;
      if (command === 'preview_document') {
        return {
          kind: 'text',
          document: {
            path: sharedPath,
            content: isVm ? vmHtml : macHtml,
            hash: isVm ? 'vm-1' : 'mac-1',
          },
        };
      }
      if (command === 'watch_document') {
        if (isVm && vmWatchGate) return vmWatchGate.promise;
        if (!isVm && macWatchGate) return macWatchGate.promise;
        return {
          path: sharedPath,
          content: isVm ? vmHtml : macHtml,
          hash: isVm ? 'vm-1' : 'mac-1',
        };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'vm-t' }, sessionStorage);
    await act(async () =>
      root.render(<Harness history={history} threads={[vmThread, macThread]} />),
    );
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe(vmHtml));

    await act(async () => history.navigate(savedThreadLocation('mac-t')));
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe(macHtml));

    // Switch back to VM with pending watch: must paint VM copy, NOT Mac copy!
    vmWatchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('vm-t')));
    expect(openedSessions.at(-1)?.html).toBe(vmHtml);
    await act(async () =>
      vmWatchGate!.resolve({ path: sharedPath, content: vmHtml, hash: 'vm-1' }),
    );

    // Switch back to Mac with pending watch: must paint Mac copy, NOT VM copy!
    macWatchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('mac-t')));
    expect(openedSessions.at(-1)?.html).toBe(macHtml);
    await act(async () =>
      macWatchGate!.resolve({ path: sharedPath, content: macHtml, hash: 'mac-1' }),
    );

    // Disconnecting VM evicts VM cache while keeping local Mac cache warm.
    setHostsForTest({
      self: { id: MAC_HOST, name: 'mac', os: 'macos', home: '/Users/dev' },
      hosts: [
        {
          id: VM_HOST,
          name: 'vm-dev',
          state: 'reconnecting',
          daemon: {
            host: VM_HOST,
            name: 'vm-dev',
            capabilities: ['page_reply'],
            os: 'linux',
            home: '/home/dev',
          },
        },
      ],
    });
    vmWatchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('vm-t')));
    expect(container.querySelector('iframe.html-preview')).toBeNull();
    expect(container.textContent).toContain('Opening file…');
    await act(async () =>
      vmWatchGate!.resolve({ path: sharedPath, content: vmHtml, hash: 'vm-1' }),
    );

    // Local Mac cache survived VM disconnect.
    macWatchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('mac-t')));
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();
    expect(openedSessions.at(-1)?.html).toBe(macHtml);
    await act(async () =>
      macWatchGate!.resolve({ path: sharedPath, content: macHtml, hash: 'mac-1' }),
    );
  });

  it('updates cache on local Editor saves and live file-changed updates, and prefers dirty drafts over cached disk bytes', async () => {
    const path = '/home/dev/notes/dashboard-editable.html';
    const chief = makeThread('chief-edit', { title: 'Chief Edit', document: path });
    const worker = makeThread('worker-edit', { title: 'Worker Edit' });
    let disk = { path, content: '<h1>v1</h1>', hash: 'h1' };
    let watchToken = '';
    let watchGate: Deferred<{ path: string; content: string; hash: string }> | null = null;

    installPreviewHandlers(async (command, args) => {
      if (command === 'preview_document') return { kind: 'text', document: { ...disk } };
      if (command === 'watch_document') {
        watchToken = String(args.token ?? '');
        if (watchGate) return watchGate.promise;
        return { ...disk };
      }
      if (command === 'write_document') {
        disk = { path, content: String(args.content ?? ''), hash: 'h2' };
        return { status: 'saved', document: { ...disk } };
      }
      if (command === 'read_document') return { ...disk };
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-edit' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief, worker]} />));
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe('<h1>v1</h1>'));

    // 1. Live file-changed updates the cache so switch-back shows the live version immediately.
    disk = { path, content: '<h1>live-v1.5</h1>', hash: 'h15' };
    await act(async () => {
      emitEvent('file-changed', { token: watchToken, document: { ...disk } });
    });
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe('<h1>live-v1.5</h1>'));

    await act(async () => history.navigate(savedThreadLocation('worker-edit')));
    watchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-edit')));
    expect(openedSessions.at(-1)?.html).toBe('<h1>live-v1.5</h1>');
    await act(async () => watchGate!.resolve({ ...disk }));

    // 2. Local edit + save in Editor view updates the cache so switching away and back shows saved HTML.
    const editorBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Editor',
    )!;
    await act(async () => editorBtn.click());
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    await act(async () => {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: '<h1>saved-v2</h1>' },
      });
    });
    await act(async () => {
      container
        .querySelector('.file-editor')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true }));
    });
    await vi.waitFor(() => expect(disk.content).toBe('<h1>saved-v2</h1>'));

    const previewBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Preview',
    )!;
    await act(async () => previewBtn.click());
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe('<h1>saved-v2</h1>'));

    await act(async () => history.navigate(savedThreadLocation('worker-edit')));
    watchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-edit')));
    expect(openedSessions.at(-1)?.html).toBe('<h1>saved-v2</h1>');
    await act(async () => watchGate!.resolve({ ...disk }));

    // 3. Unsaved dirty draft wins over cached disk bytes on switch-back.
    const editorBtn2 = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Editor',
    )!;
    await act(async () => editorBtn2.click());
    const view2 = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    await act(async () => {
      view2.dispatch({
        changes: { from: 0, to: view2.state.doc.length, insert: '<h1>dirty-draft</h1>' },
      });
    });
    const previewBtn2 = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Preview',
    )!;
    await act(async () => previewBtn2.click());
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe('<h1>dirty-draft</h1>'));

    await act(async () => history.navigate(savedThreadLocation('worker-edit')));
    watchGate = deferred();
    await act(async () => history.navigate(savedThreadLocation('chief-edit')));
    expect(openedSessions.at(-1)?.html).toBe('<h1>dirty-draft</h1>');
    await act(async () => watchGate!.resolve({ ...disk }));
  });

  it('still opens Editor and jumps to line/column on location navigation when CodeEditor mount is deferred in Preview mode', async () => {
    const path = '/home/dev/notes/dashboard-loc.html';
    const chief = makeThread('chief-loc', { title: 'Chief Loc', document: path });
    const html = '<!doctype html>\n<html>\n<body><p>target</p></body>\n</html>\n';

    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        return { kind: 'text', document: { path, content: html, hash: 'h-loc' } };
      }
      if (command === 'watch_document') {
        return { path, content: html, hash: 'h-loc' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-loc' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief]} />));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    // Deferred CodeEditor: not mounted while in Preview mode.
    expect(container.querySelector('.cm-editor')).toBeNull();

    // Open same file at line 3, column 7 via OPEN_MACHINE_FILE.
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent<MachineFileRequest>(OPEN_MACHINE_FILE, {
          detail: { path, host: VM_HOST, location: { line: 3, column: 7 } },
        }),
      );
    });
    await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    const line3 = view.state.doc.line(3);
    expect(view.state.selection.main.anchor).toBe(line3.from + 6);
  });

  it('rejects late preview_document and write_document responses after newer file-changed events or cache clear', async () => {
    const path = '/home/dev/notes/dashboard-races.html';
    const chief = makeThread('chief-race', { title: 'Chief Race', document: path });
    const worker = makeThread('worker-race', { title: 'Worker Race' });

    let watchToken = '';
    let previewGate: Deferred<{
      kind: 'text';
      document: { path: string; content: string; hash: string };
    }> | null = null;
    let writeGate: Deferred<{
      status: 'saved';
      document: { path: string; content: string; hash: string };
    }> | null = null;

    installPreviewHandlers(async (command, args) => {
      if (command === 'preview_document') {
        if (previewGate) return previewGate.promise;
        return { kind: 'text', document: { path, content: '<h1>v1</h1>', hash: 'h1' } };
      }
      if (command === 'watch_document') {
        watchToken = String(args.token ?? '');
        return { path, content: '<h1>v1</h1>', hash: 'h1' };
      }
      if (command === 'write_document') {
        return writeGate!.promise;
      }
      if (command === 'read_document') {
        return { path, content: '<h1>v3-disk</h1>', hash: 'h3' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-race' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief, worker]} />));
    await vi.waitFor(() => expect(openedSessions.at(-1)?.html).toBe('<h1>v1</h1>'));

    // Sequence 1: start preview_document(v1) -> receive file-changed(v2) -> release old preview(v1) -> cache stays v2.
    previewGate = deferred();
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent<MachineFileRequest>(OPEN_MACHINE_FILE, {
          detail: { path, host: VM_HOST },
        }),
      );
    });
    await act(async () => {
      emitEvent('file-changed', {
        token: watchToken,
        document: { path, content: '<h1>v2-live</h1>', hash: 'h2' },
      });
    });
    await act(async () =>
      previewGate!.resolve({
        kind: 'text',
        document: { path, content: '<h1>v1-stale</h1>', hash: 'h1' },
      }),
    );
    expect(getCachedDocument(VM_HOST, '/home/dev/notes', path)?.content).toBe('<h1>v2-live</h1>');

    // Sequence 2: start write_document(saved) -> receive newer file-changed(v3) -> unmount -> release save -> cache stays v3.
    const editorBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === 'Editor',
    )!;
    await act(async () => editorBtn.click());
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    await act(async () => {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: '<h1>saved-old</h1>' },
      });
    });
    writeGate = deferred();
    await act(async () => {
      container
        .querySelector('.file-editor')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true }));
    });
    await act(async () => {
      emitEvent('file-changed', {
        token: watchToken,
        document: { path, content: '<h1>v3-newer</h1>', hash: 'h3' },
      });
    });
    await act(async () => history.navigate(savedThreadLocation('worker-race')));
    await act(async () =>
      writeGate!.resolve({
        status: 'saved',
        document: { path, content: '<h1>saved-old</h1>', hash: 'h2-saved' },
      }),
    );
    expect(getCachedDocument(VM_HOST, '/home/dev/notes', path)?.content).toBe('<h1>v3-newer</h1>');

    // Sequence 3: start preview_document -> unmount -> clearDocumentCache() -> release response -> cache stays empty.
    previewGate = deferred();
    await act(async () => {
      window.dispatchEvent(
        new CustomEvent<MachineFileRequest>(OPEN_MACHINE_FILE, {
          detail: { path, host: VM_HOST },
        }),
      );
    });
    await act(async () => root.unmount());
    clearDocumentCache();
    await act(async () =>
      previewGate!.resolve({
        kind: 'text',
        document: { path, content: '<h1>stale-after-clear</h1>', hash: 'h-stale' },
      }),
    );
    expect(getCachedDocument(VM_HOST, '/home/dev/notes', path)).toBeUndefined();
    // Re-create root so afterEach unmount stays clean.
    root = createRoot(container);
  });

  it('defers line/column location navigation until cached buffer revalidates against current file lines', async () => {
    const path = '/home/dev/notes/dashboard-lines.html';
    const twoLines = 'line 1\nline 2';
    const hundredLines = Array.from(
      { length: 100 },
      (_, i) => `line ${String(i + 1).padStart(3, '0')}`,
    ).join('\n');
    const chief = makeThread('chief-lines', { title: 'Chief Lines' });

    // Seed cache with stale 2-line version and saved workspace tab requesting line 50, col 3.
    rememberCachedDocument(VM_HOST, '/home/dev/notes', path, {
      path,
      content: twoLines,
      hash: 'h-2',
    });
    const tabId = `file:${JSON.stringify([VM_HOST, path])}`;
    const tab = {
      id: tabId,
      kind: 'file' as const,
      path,
      cwd: '/home/dev/notes',
      host: VM_HOST,
      location: { line: 50, column: 3, request: 42 },
    };
    localStorage.setItem(
      'river-pilot-workspace-chief-lines',
      JSON.stringify({ tabs: [tab], active: tabId, document: '' }),
    );

    const watchGate = deferred<{ path: string; content: string; hash: string }>();
    let watchToken = '';
    installPreviewHandlers(async (command, args) => {
      if (command === 'watch_document') {
        watchToken = String(args.token ?? '');
        return watchGate.promise;
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-lines', document: tab }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief]} />));

    // Switches to Editor immediately while revalidation is still pending.
    await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    expect(view.state.doc.lines).toBe(2);

    // Revalidation brings the current 100-line file: cursor must land at line 50, col 3.
    await act(async () => watchGate.resolve({ path, content: hundredLines, hash: 'h-100' }));
    expect(view.state.doc.lines).toBe(100);
    const line50 = view.state.doc.line(50);
    expect(view.state.selection.main.anchor).toBe(line50.from + 2);

    // Move cursor elsewhere; subsequent unrelated file-changed must NOT snap cursor back to line 50.
    await act(async () => view.dispatch({ selection: { anchor: 0 } }));
    await act(async () => {
      emitEvent('file-changed', {
        token: watchToken,
        document: { path, content: `${hundredLines}\nline 101`, hash: 'h-101' },
      });
    });
    expect(view.state.selection.main.anchor).toBe(0);
  });

  it('measures switch-back latency across repeated samples under realistic 80 ms remote VM RTT', async () => {
    const RTT_MS = 80;
    const SAMPLES = 5;
    const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
    const path = '/home/dev/notes/dashboard-bench.html';
    const chief = makeThread('chief-bench', { title: 'Chief', document: path });
    const worker = makeThread('worker-bench', { title: 'Worker' });
    let remoteRpcsDuringPaint = 0;

    installPreviewHandlers(async (command) => {
      if (command === 'preview_document') {
        await sleep(RTT_MS);
        return { kind: 'text', document: { path, content: DASHBOARD_HTML_V1, hash: 'h-bench' } };
      }
      if (command === 'watch_document') {
        await sleep(RTT_MS);
        return { path, content: DASHBOARD_HTML_V1, hash: 'h-bench' };
      }
      return undefined;
    });

    const history = createNavigation({ thread: 'chief-bench' }, sessionStorage);
    await act(async () => root.render(<Harness history={history} threads={[chief, worker]} />));
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull(), {
      timeout: 2000,
    });

    const samples: number[] = [];
    for (let i = 0; i < SAMPLES; i++) {
      await act(async () => history.navigate(savedThreadLocation('worker-bench')));
      const t0 = performance.now();
      await act(async () => history.navigate(savedThreadLocation('chief-bench')));
      await vi.waitFor(
        () => expect(container.querySelector('iframe.html-preview')).not.toBeNull(),
        {
          timeout: 2000,
        },
      );
      const elapsed = performance.now() - t0;
      if (elapsed >= RTT_MS) remoteRpcsDuringPaint++;
      samples.push(elapsed);
    }
    const sorted = [...samples].sort((a, b) => a - b);
    const median = sorted[Math.floor(sorted.length / 2)];
    const max = sorted.at(-1)!;
    console.info(
      `[bench] switch-back iframe ready across ${SAMPLES} runs: median=${median.toFixed(1)} ms, max=${max.toFixed(1)} ms (VM RTT=${RTT_MS} ms, samples blocked on VM=${remoteRpcsDuringPaint})`,
    );
    expect(median).toBeLessThan(RTT_MS / 2);
    expect(max).toBeLessThan(RTT_MS);
  });
});
