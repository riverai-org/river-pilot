// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { DaemonCapabilities, FileThread } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { HtmlPreview } from '../src/HtmlPreview';
import {
  CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  clearPageGrants,
  decidePage,
} from '../src/pageBridge';
import { deliverPagePreview } from '../src/pagePreview';
import { clearDebugErrors, debugErrors } from '../src/report';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => undefined) }));
const { submit } = vi.hoisted(() => ({ submit: vi.fn(async () => undefined) }));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  submit,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

type OpenCall = {
  html: string;
  cwd: string | null;
  host: string | null;
  allowScripts?: boolean;
  storage?: { host: string | null; threadId: string; canonicalPath: string };
};

let seq = 0;
let openCalls: OpenCall[] = [];
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  seq = 0;
  openCalls = [];
  submit.mockReset();
  submit.mockResolvedValue(undefined);
  clearPageGrants();
  clearDebugErrors();
  setHostsForTest({
    self: { id: 'self-host', name: 'local' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      openCalls.push(args as OpenCall);
      const session = `s-${++seq}`;
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: 'a'.repeat(64),
      };
    }
    return undefined;
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

it('gates storage scope on canonical_document_paths capability, thread ownership, and allowScripts', async () => {
  // 1. Verified local daemon passes normalized canonical storage scope.
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY, 'page_reply']}>
        <FileThread value="thread-1">
          <HtmlPreview
            html="<p>v1</p>"
            name="dash.html"
            path="dash.html"
            resolvedPath="/ws/sub/../dash.html"
            dir="/ws"
            host={null}
            pageStateEnabled
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[0]?.storage).toEqual({
    host: null,
    threadId: 'thread-1',
    canonicalPath: '/ws/dash.html',
  });
  expect(container.querySelector('iframe')?.getAttribute('sandbox')).toBe('allow-scripts');

  // 2. Legacy local daemon without `canonical_document_paths` omits storage scope.
  await act(async () => {
    root.render(
      <DaemonCapabilities value={['page_reply']}>
        <FileThread value="thread-1">
          <HtmlPreview
            html="<p>v2</p>"
            name="dash.html"
            resolvedPath="/ws/dash.html"
            dir="/ws"
            host={null}
            pageStateEnabled
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[1]?.storage).toBeUndefined();

  // 3. Peer host advertising `canonical_document_paths` passes peer host; legacy peer omits it.
  setHostsForTest({
    self: { id: 'self-host', name: 'local' },
    hosts: [
      {
        id: 'peer-new',
        name: 'peer-new',
        state: 'connected',
        daemon: { capabilities: [CANONICAL_DOCUMENT_PATHS_CAPABILITY] },
      },
      { id: 'peer-old', name: 'peer-old', state: 'connected', daemon: { capabilities: [] } },
    ],
    config: { defaultHost: '', hosts: [] },
  });
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value="thread-1">
          <HtmlPreview
            html="<p>peer-new</p>"
            name="dash.html"
            resolvedPath="/remote/dash.html"
            dir="/remote"
            host="peer-new"
            pageStateEnabled
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[2]?.storage).toEqual({
    host: 'peer-new',
    threadId: 'thread-1',
    canonicalPath: '/remote/dash.html',
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value="thread-1">
          <HtmlPreview
            html="<p>peer-old</p>"
            name="dash.html"
            resolvedPath="/remote/dash.html"
            dir="/remote"
            host="peer-old"
            pageStateEnabled
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[3]?.storage).toBeUndefined();

  // 4. Scriptless brief or unthreaded preview omits storage scope.
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value="thread-1">
          <HtmlPreview
            html="<p>brief</p>"
            name="brief.html"
            resolvedPath="/ws/brief.html"
            host={null}
            allowScripts={false}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[4]?.storage).toBeUndefined();

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value={undefined}>
          <HtmlPreview
            html="<p>unthreaded</p>"
            name="u.html"
            resolvedPath="/ws/u.html"
            host={null}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  expect(openCalls[5]?.storage).toBeUndefined();
});

it('requires opaque origin === "null" on handlePageMessage and silently ignores legacy river-pilot.state* messages', async () => {
  decidePage({ threadId: 'thread-r', host: null, path: '/ws/form.html' }, 'always');

  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY, 'page_reply']}>
        <FileThread value="thread-r">
          <HtmlPreview
            html="<button>Send</button>"
            name="form.html"
            path="form.html"
            resolvedPath="/ws/form.html"
            dir="/ws"
            host={null}
            pageReplies
            quoteTarget={{ threadId: 'thread-r', locked: false }}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });

  const frame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
  frame.focus();
  const ackSpy = vi.spyOn(frame.contentWindow!, 'postMessage');

  // Legacy river-pilot.state and river-pilot.state.get messages are silently ignored.
  await act(async () => {
    deliverPagePreview({ kind: 'interact', session: 's-1', at: Date.now() });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.state.get' },
      }),
    );
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.state', state: { open: ['card-1'] } },
      }),
    );
  });
  expect(submit).not.toHaveBeenCalled();
  expect(ackSpy).not.toHaveBeenCalled();
  expect(debugErrors()).toEqual([]);

  // Non-opaque origin and empty origin on river-pilot.reply are rejected.
  for (const badOrigin of ['https://evil.test', 'tauri://localhost', '']) {
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: 's-1', at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: frame.contentWindow,
          origin: badOrigin,
          data: { type: 'river-pilot.reply', text: `Rejected from ${badOrigin}` },
        }),
      );
    });
  }
  expect(submit).not.toHaveBeenCalled();

  // Exact opaque `"null"` origin is accepted and submits with `ack: sent`.
  await act(async () => {
    deliverPagePreview({ kind: 'interact', session: 's-1', at: Date.now() });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.reply', text: 'Accepted reply' },
      }),
    );
  });
  await vi.waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
  expect(ackSpy).toHaveBeenCalledWith({ type: 'river-pilot.ack', status: 'sent' }, '*');
});

function extractShimSource(): string {
  const rs = readFileSync(resolve(import.meta.dirname, '../src-tauri/src/page_preview.rs'), 'utf8');
  const match = /const LOCAL_STORAGE_SHIM_TEMPLATE: &str = r#"([\s\S]*?)"#;/.exec(rs);
  if (!match) throw new Error('LOCAL_STORAGE_SHIM_TEMPLATE not found in page_preview.rs');
  return match[1].replaceAll('__RIVER_PILOT_PAGE_SCHEME__', 'river-pilot-page');
}

function runShimInMockWindow({
  protocol = 'river-pilot-page:',
  hostname = 'sess123',
  host = 'sess123',
  isTop = false,
  initialStatus = 200,
  initialBody = '{}',
  postXhrStatus = 200,
  throwOnPostXhr = false,
  fetchImpl = async () => ({ ok: true, status: 200 }),
}: {
  protocol?: string;
  hostname?: string;
  host?: string;
  isTop?: boolean;
  initialStatus?: number;
  initialBody?: string;
  postXhrStatus?: number;
  throwOnPostXhr?: boolean;
  fetchImpl?: (
    url: string,
    init?: { method?: string; body?: string; keepalive?: boolean },
  ) => Promise<{ ok: boolean; status: number }>;
}) {
  const listeners = new Map<string, ((event?: unknown) => void)[]>();
  const parentMessages: unknown[] = [];
  const xhrRequests: { method: string; url: string; asyncFlag: boolean; body?: string }[] = [];
  const mockParent = {
    postMessage(msg: unknown) {
      parentMessages.push(msg);
    },
  };
  const mockWin: Record<string, unknown> = {
    parent: mockParent,
    XMLHttpRequest: class {
      status = 0;
      responseText = '';
      private method = '';
      private url = '';
      private asyncFlag = true;
      open(method: string, url: string, asyncFlag = true) {
        this.method = method;
        this.url = url;
        this.asyncFlag = asyncFlag;
      }
      send(body?: string) {
        xhrRequests.push({ method: this.method, url: this.url, asyncFlag: this.asyncFlag, body });
        if (this.method === 'GET') {
          this.status = initialStatus;
          this.responseText = initialBody;
        } else if (throwOnPostXhr) {
          throw new Error('sync XHR blocked');
        } else {
          this.status = postXhrStatus;
          this.responseText = postXhrStatus >= 200 && postXhrStatus < 300 ? '{}' : '';
        }
      }
    },
    fetch: fetchImpl,
    addEventListener(type: string, fn: (event?: unknown) => void) {
      const list = listeners.get(type) ?? [];
      list.push(fn);
      listeners.set(type, list);
    },
  };
  mockWin.top = isTop ? mockWin : mockParent;
  const mockLocation = { protocol, hostname, host };
  const fn = new Function('window', 'location', 'queueMicrotask', extractShimSource()) as (
    w: Record<string, unknown>,
    l: typeof mockLocation,
    qm: typeof queueMicrotask,
  ) => void;
  fn(mockWin, mockLocation, queueMicrotask);
  return {
    win: mockWin,
    parentMessages,
    xhrRequests,
    dispatch(type: string, event?: unknown) {
      for (const listener of listeners.get(type) ?? []) listener(event);
    },
  };
}

it('shim implements Storage Proxy, microtask-coalesced sync XHR POST, keepalive fallback, 64 KiB cap, and frame guards', async () => {
  const fetchCalls: { url: string; body: string; keepalive?: boolean }[] = [];
  const env = runShimInMockWindow({
    initialBody: JSON.stringify({ seeded: 'ok' }),
    fetchImpl: async (url, init) => {
      fetchCalls.push({ url, body: String(init?.body ?? ''), keepalive: init?.keepalive });
      return { ok: true, status: 200 };
    },
  });
  const ls = env.win.localStorage as Storage & Record<string, unknown>;
  expect(ls).toBeDefined();
  expect(env.win.sessionStorage).toBeUndefined();
  expect(env.parentMessages).toEqual([]);
  expect(env.xhrRequests).toEqual([
    {
      method: 'GET',
      url: 'river-pilot-page://sess123/__riverPilot_state__',
      asyncFlag: false,
      body: undefined,
    },
  ]);
  expect(ls.getItem('seeded')).toBe('ok');
  expect(ls.length).toBe(1);
  expect(ls.key(0)).toBe('seeded');
  expect(ls.key(1)).toBeNull();
  expect(Object.prototype.toString.call(ls)).toBe('[object Storage]');

  // Multiple synchronous mutations coalesce into ONE sync XHR POST in a microtask.
  const props = ls as unknown as Record<string, unknown>;
  props['x'] = '1';
  props['__proto__'] = 'safe-proto';
  props['toString'] = 'custom-str';
  ls.setItem('lone', '\uD800');
  expect(ls.getItem('lone')).toBe('\uFFFD');
  expect(ls.getItem('__proto__')).toBe('safe-proto');
  expect('x' in ls).toBe(true);
  expect('getItem' in ls).toBe(true);
  expect(Object.keys(ls).sort()).toEqual(['__proto__', 'lone', 'seeded', 'toString', 'x']);
  expect(env.xhrRequests).toHaveLength(1);

  await Promise.resolve();
  expect(env.xhrRequests).toHaveLength(2);
  expect(env.xhrRequests[1]).toMatchObject({
    method: 'POST',
    url: 'river-pilot-page://sess123/__riverPilot_state__',
    asyncFlag: false,
  });
  expect(JSON.parse(env.xhrRequests[1].body!)).toEqual({
    seeded: 'ok',
    x: '1',
    ['__proto__']: 'safe-proto',
    toString: 'custom-str',
    lone: '\uFFFD',
  });
  expect(fetchCalls).toHaveLength(0);

  // 64 KiB QuotaExceededError leaves existing keys untouched and triggers no POST.
  expect(() => ls.setItem('huge', 'a'.repeat(70_000))).toThrow(/QuotaExceededError|quota/i);
  expect(ls.getItem('huge')).toBeNull();
  await Promise.resolve();
  expect(env.xhrRequests).toHaveLength(2);

  // removeItem + clear write through cleanly.
  delete props['toString'];
  ls.removeItem('__proto__');
  expect(typeof ls.toString).toBe('function');
  ls.clear();
  expect(ls.length).toBe(0);
  await Promise.resolve();
  expect(env.xhrRequests).toHaveLength(3);
  expect(env.xhrRequests[2].body).toBe('{}');

  // pagehide flushes pending writes via keepalive fetch (best-effort).
  ls.setItem('beforeHide', 'yes');
  env.dispatch('pagehide');
  expect(fetchCalls).toHaveLength(1);
  expect(fetchCalls[0]).toEqual({
    url: 'river-pilot-page://sess123/__riverPilot_state__',
    body: JSON.stringify({ beforeHide: 'yes' }),
    keepalive: true,
  });

  // HTTP 500 on sync XHR POST retains dirty state so pagehide retries via keepalive fetch.
  const retryFetches: { body: string; keepalive?: boolean }[] = [];
  const err500 = runShimInMockWindow({
    postXhrStatus: 500,
    fetchImpl: async (_url, init) => {
      retryFetches.push({ body: String(init?.body ?? ''), keepalive: init?.keepalive });
      return { ok: true, status: 200 };
    },
  });
  (err500.win.localStorage as Storage).setItem('after500', 'keep');
  await Promise.resolve();
  expect(err500.xhrRequests).toHaveLength(2);
  expect(retryFetches).toHaveLength(0);
  err500.dispatch('pagehide');
  expect(retryFetches).toEqual([{ body: '{"after500":"keep"}', keepalive: true }]);

  // Fallback to keepalive fetch when sync XHR POST throws.
  const fallbackFetches: { body: string; keepalive?: boolean }[] = [];
  const fb = runShimInMockWindow({
    throwOnPostXhr: true,
    fetchImpl: async (_url, init) => {
      fallbackFetches.push({ body: String(init?.body ?? ''), keepalive: init?.keepalive });
      return { ok: true, status: 200 };
    },
  });
  (fb.win.localStorage as Storage).setItem('k', 'v');
  await Promise.resolve();
  expect(fallbackFetches).toEqual([{ body: '{"k":"v"}', keepalive: true }]);

  // Frame guards: non-preview / top frame is a no-op; Windows .localhost subframe hydrates.
  expect(
    runShimInMockWindow({
      protocol: 'tauri:',
      hostname: 'localhost',
      host: 'localhost',
      isTop: true,
    }).win.localStorage,
  ).toBeUndefined();
  expect(runShimInMockWindow({ isTop: true }).win.localStorage).toBeUndefined();
  const winPreview = runShimInMockWindow({
    protocol: 'http:',
    hostname: 'river-pilot-page.abcd1234.localhost',
    host: 'river-pilot-page.abcd1234.localhost',
    initialBody: '{"win":"ok"}',
  });
  expect((winPreview.win.localStorage as Storage).getItem('win')).toBe('ok');
});

it('gates FileEditor HTML preview storage on canonical document provenance and isolates unverified dirty drafts', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { fileDraftKey } = await import('../src/session');
  const { clearDocumentCache, rememberCachedDocument } = await import('../src/documentCache');

  clearDocumentCache();
  const feOpenCalls: Record<string, unknown>[] = [];
  vi.mocked(invoke).mockImplementation(async (command, rawArgs) => {
    const args = (rawArgs ?? {}) as Record<string, unknown>;
    if (command === 'watch_document' || command === 'read_document') {
      return {
        path: '/real/canonical/dash.html',
        content: '<p>on-disk</p>',
        hash: 'h-disk',
      };
    }
    if (command === 'unwatch_document' || command === 'page_preview_close') return undefined;
    if (command === 'page_preview_open') {
      feOpenCalls.push(args);
      return {
        session: `fe-sess-${feOpenCalls.length}`,
        url: `river-pilot-page://fe-sess-${feOpenCalls.length}/dash.html`,
        sha256: `sha-${feOpenCalls.length}`,
      };
    }
    return undefined;
  });

  // 1. Verified daemon binds storage to the canonical path `/real/canonical/dash.html`.
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value="thread-fe">
          <FileEditor
            path="/ws/link.html"
            cwd="/ws"
            host={null}
            active={true}
            dirtyChanged={vi.fn()}
            commands={{ current: null }}
            renamed={vi.fn()}
            viewActions={null}
            openDocument={vi.fn()}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  await vi.waitFor(() =>
    expect(feOpenCalls.at(-1)).toMatchObject({
      html: '<p>on-disk</p>',
      storage: {
        host: null,
        threadId: 'thread-fe',
        canonicalPath: '/real/canonical/dash.html',
      },
    }),
  );

  // 2. Unverified dirty draft omits `storage` so it cannot overwrite verified document state.
  await act(async () => root.unmount());
  feOpenCalls.length = 0;
  clearDocumentCache();
  const draftStorageKey = `river-pilot-file-draft-${fileDraftKey('/ws', '/ws/dirty-link.html', null)}`;
  const diskDoc = { path: '/ws/dirty-link.html', content: '<p>on-disk</p>', hash: 'h-disk' };
  localStorage.setItem(
    draftStorageKey,
    JSON.stringify({ text: '<p>dirty-draft</p>', base: diskDoc, disk: diskDoc }),
  );
  root = createRoot(container);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileThread value="thread-fe">
          <FileEditor
            path="/ws/dirty-link.html"
            cwd="/ws"
            host={null}
            active={true}
            dirtyChanged={vi.fn()}
            commands={{ current: null }}
            renamed={vi.fn()}
            viewActions={null}
            openDocument={vi.fn()}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  await vi.waitFor(() => expect(feOpenCalls.length).toBeGreaterThanOrEqual(1));
  expect(feOpenCalls.every((c) => c.storage === undefined)).toBe(true);

  // 3. Unverified provenance (cached document without `canonicalVerified`) omits `storage`.
  await act(async () => root.unmount());
  feOpenCalls.length = 0;
  clearDocumentCache();
  rememberCachedDocument(null, '/ws', '/ws/unverified.html', {
    path: '/ws/unverified.html',
    content: '<p>unverified-cache</p>',
    hash: 'h-u',
    canonicalVerified: false,
  });
  root = createRoot(container);
  await act(async () => {
    root.render(
      <DaemonCapabilities value={[]}>
        <FileThread value="thread-fe">
          <FileEditor
            path="/ws/unverified.html"
            cwd="/ws"
            host={null}
            active={true}
            dirtyChanged={vi.fn()}
            commands={{ current: null }}
            renamed={vi.fn()}
            viewActions={null}
            openDocument={vi.fn()}
          />
        </FileThread>
      </DaemonCapabilities>,
    );
  });
  await vi.waitFor(() => expect(feOpenCalls.length).toBeGreaterThanOrEqual(1));
  expect(feOpenCalls.every((c) => c.storage === undefined)).toBe(true);
});
