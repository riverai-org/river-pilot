// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { openUrl } from '@tauri-apps/plugin-opener';
import FileEditor from '../src/FileEditor';
import { clearDocumentCache } from '../src/documentCache';
import { preserveFileDraft } from '../src/fileDrafts';
import { fileDraftKey } from '../src/session';
import { DaemonCapabilities, FileHost, FileThread } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { HtmlPreview } from '../src/HtmlPreview';
import { clearStoredHistory } from '../src/localHistory';
import { clearPageGrants, pageDecision } from '../src/pageBridge';
import {
  CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  clearPageState,
  deleteThreadPageState,
  flushPageState,
  getPageState,
  MAX_PAGE_STATE_BYTES,
  PAGE_STATE_FLUSH_MS,
  PAGE_STATE_KEY,
  reloadPageState,
  setPageState,
} from '../src/pageState';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => undefined) }));
const { submit, report } = vi.hoisted(() => ({
  submit: vi.fn(async () => undefined),
  report: vi.fn(async () => undefined),
}));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  submit,
}));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let opened = 0;
const hashes = new Map<string, string>();
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  opened = 0;
  hashes.clear();
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const session = `state-sess-${++opened}`;
      const html = (args as { html: string }).html;
      const sha256 = hashes.get(html) ?? String(hashes.size + 1).padStart(64, 'b');
      hashes.set(html, sha256);
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html`, sha256 };
    }
    return undefined;
  });
  submit.mockReset();
  report.mockClear();
  vi.mocked(openUrl).mockClear();
  localStorage.clear();
  clearDocumentCache();
  clearPageGrants();
  clearPageState();
  setHostsForTest({
    self: { id: 'local-host', name: 'local' },
    hosts: [
      {
        id: 'vm-peer-1',
        name: 'vm-peer-1',
        state: 'connected',
        daemon: { capabilities: ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY] },
      },
    ],
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  vi.useRealTimers();
  localStorage.clear();
  clearDocumentCache();
  clearPageGrants();
  clearPageState();
  setHostsForTest({
    self: { id: 'local-host', name: 'local' },
    hosts: [
      {
        id: 'vm-peer-1',
        name: 'vm-peer-1',
        state: 'connected',
        daemon: { capabilities: ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY] },
      },
    ],
  });
});

async function mount({
  html = '<!doctype html><html><head><meta name="river-pilot-state-id" content="dash"><title>Dash v1</title></head><body><details id="c1"></details></body></html>',
  path = 'reports/dashboard.html',
  resolvedPath,
  dir = '/ws',
  host = null,
  threadId = 'thread-1',
  pageReplies = false,
  capabilities = ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY],
}: {
  html?: string;
  path?: string;
  resolvedPath?: string;
  dir?: string;
  host?: string | null;
  threadId?: string | undefined;
  pageReplies?: boolean;
  capabilities?: readonly string[];
} = {}) {
  await act(async () => {
    root.render(
      <DaemonCapabilities value={capabilities}>
        <FileHost value={host}>
          <FileThread value={threadId}>
            <HtmlPreview
              html={html}
              name={path.slice(path.lastIndexOf('/') + 1)}
              path={path}
              resolvedPath={resolvedPath}
              dir={dir}
              host={host}
              quoteTarget={threadId ? { threadId, locked: false } : undefined}
              pageReplies={pageReplies}
            />
          </FileThread>
        </FileHost>
      </DaemonCapabilities>,
    );
  });
  const frame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  expect(frame).not.toBeNull();
  return frame;
}

function spyMessages(frame: HTMLIFrameElement) {
  const sent: unknown[] = [];
  const win = frame.contentWindow!;
  vi.spyOn(win, 'postMessage').mockImplementation((message: unknown) => {
    sent.push(message);
  });
  return sent;
}

async function postFrom(source: MessageEventSource | null, data: unknown, origin = 'null') {
  await act(async () => {
    window.dispatchEvent(new MessageEvent('message', { source, data, origin }));
  });
}

it('saves and restores view state across file rewrites, thread switches, and simulated restart with pageReplies OFF and zero gestures', async () => {
  const frame1 = await mount({
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="cos-dash"><title>Dashboard (1)</title></head><body>v1</body></html>',
    pageReplies: false,
  });

  // First load with no saved state: state.get receives nothing (never clobbers defaults).
  const heard1 = spyMessages(frame1);
  await postFrom(frame1.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard1).toEqual([]);

  // Save view state with NO focus, NO gesture, and pageReplies OFF.
  expect(document.activeElement).not.toBe(frame1);
  await postFrom(frame1.contentWindow, {
    type: 'river-pilot.state',
    state: { open: ['card-2', 'card-5'], scrollY: 480, filter: 'blocked' },
  });

  // 1. Live file rewrite on disk (new HTML, new dynamic title, new sha256, new session & iframe).
  const frame2 = await mount({
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="cos-dash"><title>Dashboard (2)</title></head><body>v2</body></html>',
    pageReplies: false,
  });
  expect(frame2).not.toBe(frame1);
  const heard2 = spyMessages(frame2);
  // Host never pushes unasked before river-pilot.state.get.
  expect(heard2).toEqual([]);
  await postFrom(frame2.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard2).toEqual([
    {
      type: 'river-pilot.state.restore',
      state: { open: ['card-2', 'card-5'], scrollY: 480, filter: 'blocked' },
    },
  ]);

  // 2. Thread switch away and back (unmount & remount).
  await act(async () => root.unmount());
  root = createRoot(container);
  const frameOtherThread = await mount({
    threadId: 'thread-other',
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="cos-dash"><title>Dashboard (2)</title></head><body>v2</body></html>',
  });
  const heardOther = spyMessages(frameOtherThread);
  await postFrom(frameOtherThread.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardOther).toEqual([]);

  await act(async () => root.unmount());
  root = createRoot(container);
  const frameBack = await mount({
    threadId: 'thread-1',
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="cos-dash"><title>Dashboard (3)</title></head><body>v3</body></html>',
  });
  const heardBack = spyMessages(frameBack);
  await postFrom(frameBack.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardBack).toEqual([
    {
      type: 'river-pilot.state.restore',
      state: { open: ['card-2', 'card-5'], scrollY: 480, filter: 'blocked' },
    },
  ]);

  // 3. Simulated app restart: flush to localStorage, unmount, reload store, remount.
  flushPageState();
  expect(localStorage.getItem(PAGE_STATE_KEY)).not.toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  reloadPageState();

  const frameRestarted = await mount({
    threadId: 'thread-1',
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="cos-dash"><title>Dashboard (4)</title></head><body>v4</body></html>',
  });
  const heardRestarted = spyMessages(frameRestarted);
  await postFrom(frameRestarted.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardRestarted).toEqual([
    {
      type: 'river-pilot.state.restore',
      state: { open: ['card-2', 'card-5'], scrollY: 480, filter: 'blocked' },
    },
  ]);

  // 4. Clearing via state: null deletes saved state.
  await postFrom(frameRestarted.contentWindow, { type: 'river-pilot.state', state: null });
  const heardAfterClear = spyMessages(frameRestarted);
  await postFrom(frameRestarted.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardAfterClear).toEqual([]);
  expect(localStorage.getItem(PAGE_STATE_KEY)).toBeNull();
});

it('strictly isolates state by (thread, host, resolved canonical path) and drops state on different page at same path', async () => {
  // Save state for thread-1 on local host via symlink pointing to /real/dash.html.
  const frameA = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/ws/link.html',
    resolvedPath: '/real/dash.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>alpha</body></html>',
  });
  await postFrom(frameA.contentWindow, {
    type: 'river-pilot.state',
    state: { open: ['alpha-1'] },
  });

  // Same resolved target opened via `..` spelling shares the canonical key.
  const frameCanonical = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/ws/sub/../real/dash.html',
    resolvedPath: '/real/sub/../dash.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>alpha v2</body></html>',
  });
  const heardCanonical = spyMessages(frameCanonical);
  await postFrom(frameCanonical.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardCanonical).toEqual([
    { type: 'river-pilot.state.restore', state: { open: ['alpha-1'] } },
  ]);

  // Different host with the exact same canonical path is isolated.
  const frameRemote = await mount({
    threadId: 'thread-1',
    host: 'vm-peer-1',
    path: '/real/dash.html',
    resolvedPath: '/real/dash.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>remote</body></html>',
  });
  const heardRemote = spyMessages(frameRemote);
  await postFrom(frameRemote.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardRemote).toEqual([]);

  // Symlink retargeted to a different canonical file never reads /real/dash.html's state.
  const frameRetargeted = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/ws/link.html',
    resolvedPath: '/real/other.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>other</body></html>',
  });
  const heardRetargeted = spyMessages(frameRetargeted);
  await postFrom(frameRetargeted.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardRetargeted).toEqual([]);

  // Transient empty HTML during non-atomic truncate does NOT wipe saved state.
  const frameEmpty = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/real/dash.html',
    resolvedPath: '/real/dash.html',
    html: '',
  });
  await act(async () => {
    frameEmpty.dispatchEvent(new Event('load'));
  });
  const frameRecovered = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/real/dash.html',
    resolvedPath: '/real/dash.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>alpha v3</body></html>',
  });
  const heardRecovered = spyMessages(frameRecovered);
  await postFrom(frameRecovered.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardRecovered).toEqual([
    { type: 'river-pilot.state.restore', state: { open: ['alpha-1'] } },
  ]);

  // Different page (different <title>) written to the same path drops the prior state.
  const frameReplaced = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/real/dash.html',
    resolvedPath: '/real/dash.html',
    html: '<!doctype html><html><head><title>Page Beta</title></head><body>beta</body></html>',
  });
  const heardReplaced = spyMessages(frameReplaced);
  await postFrom(frameReplaced.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardReplaced).toEqual([]);

  // Even if Page Alpha returns later, its old state was evicted.
  const frameAlphaAgain = await mount({
    threadId: 'thread-1',
    host: null,
    path: '/real/dash.html',
    resolvedPath: '/real/dash.html',
    html: '<!doctype html><html><head><title>Page Alpha</title></head><body>alpha again</body></html>',
  });
  const heardAlphaAgain = spyMessages(frameAlphaAgain);
  await postFrom(frameAlphaAgain.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardAlphaAgain).toEqual([]);
});

it('rejects wrong event.source, nested frames, non-opaque origins, oversized/non-JSON payloads, and never escalates to chat/grants/IPC', async () => {
  const frame = await mount({ pageReplies: true });
  const heard = spyMessages(frame);

  // Save valid initial state.
  await postFrom(frame.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 200 },
  });

  // Wrong event.source (another iframe, main window, null) is rejected for both save and get.
  const otherFrame = document.createElement('iframe');
  document.body.append(otherFrame);
  const otherHeard = spyMessages(otherFrame);
  await postFrom(otherFrame.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 999 },
  });
  await postFrom(otherFrame.contentWindow, { type: 'river-pilot.state.get' });
  await postFrom(window, { type: 'river-pilot.state', state: { scrollY: 888 } });
  await postFrom(null, { type: 'river-pilot.state', state: { scrollY: 777 } });
  expect(otherHeard).toEqual([]);

  // Nested iframe (a distinct child WindowProxy, never top-level frame.contentWindow) is rejected.
  const nested = otherFrame.contentDocument!.createElement('iframe');
  otherFrame.contentDocument!.body.append(nested);
  expect(nested.contentWindow !== null).toBe(true);
  expect(nested.contentWindow !== frame.contentWindow).toBe(true);
  const nestedHeard = spyMessages(nested);
  await postFrom(nested.contentWindow, { type: 'river-pilot.state', state: { scrollY: 666 } });
  await postFrom(nested.contentWindow, { type: 'river-pilot.state.get' });
  expect(nestedHeard).toEqual([]);

  // Non-opaque origin is rejected even if source matches.
  await postFrom(
    frame.contentWindow,
    { type: 'river-pilot.state', state: { scrollY: 555 } },
    'https://attacker.example',
  );

  // Oversized (> 64 KiB) and non-JSON payloads are rejected cleanly without overwriting valid state.
  await postFrom(frame.contentWindow, {
    type: 'river-pilot.state',
    state: { big: 'x'.repeat(MAX_PAGE_STATE_BYTES) },
  });
  await postFrom(frame.contentWindow, {
    type: 'river-pilot.state',
    state: { bad: Number.NaN },
  });
  await postFrom(frame.contentWindow, {
    type: 'river-pilot.state',
    state: JSON.parse('{"__proto__":{"polluted":true}}'),
  });

  // Original state is completely untouched.
  await postFrom(frame.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard).toEqual([{ type: 'river-pilot.state.restore', state: { scrollY: 200 } }]);

  // Stale iframe from an earlier session is ignored after a rewrite.
  const frame2 = await mount({
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="dash"><title>Dash v2</title></head><body>v2</body></html>',
    pageReplies: true,
  });
  await postFrom(frame.contentWindow, { type: 'river-pilot.state', state: { scrollY: 1234 } });
  const heard2 = spyMessages(frame2);
  await postFrom(frame2.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard2).toEqual([{ type: 'river-pilot.state.restore', state: { scrollY: 200 } }]);

  // No escalation: state messages never invoke outbox, openUrl, report, grants, or permission stripe,
  // and never grant gesture credit to a subsequent river-pilot.reply.
  frame2.focus();
  await postFrom(frame2.contentWindow, {
    type: 'river-pilot.reply',
    text: 'Forged reply after state messages',
  });
  expect(submit).not.toHaveBeenCalled();
  expect(openUrl).not.toHaveBeenCalled();
  expect(report).not.toHaveBeenCalled();
  expect(container.querySelector('.html-preview-permission')).toBeNull();
  expect(
    pageDecision({ threadId: 'thread-1', host: null, path: '/ws/reports/dashboard.html' }),
  ).toBeUndefined();
  // Only page_preview_open / page_preview_close Tauri IPC calls occurred — zero state IPC.
  const commands = vi.mocked(invoke).mock.calls.map(([cmd]) => cmd);
  expect(commands.every((cmd) => cmd === 'page_preview_open' || cmd === 'page_preview_close')).toBe(
    true,
  );
  otherFrame.remove();
});

it('coalesces rapid scroll bursts in localStorage and clears state on thread deletion and history clear', async () => {
  vi.useFakeTimers();
  const setItemSpy = vi.spyOn(Storage.prototype, 'setItem');
  const frame = await mount({ threadId: 'thread-burst' });

  // Rapid burst of 40 scroll saves updates in-memory immediately and schedules only 1 storage write.
  for (let i = 1; i <= 40; i++) {
    await postFrom(frame.contentWindow, {
      type: 'river-pilot.state',
      state: { scrollY: i * 15 },
    });
  }
  expect(setItemSpy).not.toHaveBeenCalled();

  // Immediate reload before timer fires still sees latest in-memory state (scrollY = 600).
  const frameReloaded = await mount({
    threadId: 'thread-burst',
    html: '<!doctype html><html><head><meta name="river-pilot-state-id" content="dash"><title>Dash v2</title></head><body>v2</body></html>',
  });
  const heard = spyMessages(frameReloaded);
  await postFrom(frameReloaded.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard).toEqual([{ type: 'river-pilot.state.restore', state: { scrollY: 600 } }]);

  // Timer flushes exactly once to localStorage.
  vi.advanceTimersByTime(PAGE_STATE_FLUSH_MS);
  expect(setItemSpy).toHaveBeenCalledTimes(1);
  expect(setItemSpy).toHaveBeenCalledWith(PAGE_STATE_KEY, expect.any(String));
  setItemSpy.mockRestore();

  // Thread deletion removes the thread's state from memory and localStorage.
  deleteThreadPageState('thread-burst');
  expect(localStorage.getItem(PAGE_STATE_KEY)).toBeNull();
  const heardDeleted = spyMessages(frameReloaded);
  await postFrom(frameReloaded.contentWindow, { type: 'river-pilot.state.get' });
  expect(heardDeleted).toEqual([]);

  // clearStoredHistory clears river-pilot-page-state.
  await postFrom(frameReloaded.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 90 },
  });
  flushPageState();
  expect(localStorage.getItem(PAGE_STATE_KEY)).not.toBeNull();
  clearStoredHistory(localStorage, sessionStorage, false);
  expect(localStorage.getItem(PAGE_STATE_KEY)).toBeNull();
});

it('binds a retained dirty draft to buffer.base.path and reopens a fresh session on live canonical-path drift even with identical bytes', async () => {
  const fileListeners = new Set<(event: { payload: unknown }) => void>();
  vi.mocked(listen).mockImplementation(async (name, callback) => {
    if (name === 'file-changed') {
      const handler = callback as (event: { payload: unknown }) => void;
      fileListeners.add(handler);
      return () => fileListeners.delete(handler);
    }
    return () => {};
  });

  const sharedHtml =
    '<!doctype html><html><head><title>Shared Title</title></head><body>same body</body></html>';
  const draftAHtml =
    '<!doctype html><html><head><title>Shared Title</title></head><body>draft A edits</body></html>';

  // Seed separate states for canonical files A and B with the exact same title.
  setPageState({ threadId: 'thread-1', host: null, path: '/real/a.html' }, 'title:Shared Title', {
    private: 'A state',
  });
  setPageState({ threadId: 'thread-1', host: null, path: '/real/b.html' }, 'title:Shared Title', {
    private: 'B state',
  });

  // 1. Saved dirty draft for A while the watched alias `/ws/alias.html` now resolves to B.
  const aliasPath = '/ws/alias.html';
  const draftKey = fileDraftKey('/ws', aliasPath, null);
  preserveFileDraft(
    draftKey,
    {
      text: draftAHtml,
      base: { path: '/real/a.html', content: sharedHtml, hash: 'h-same', canonicalVerified: true },
      disk: { path: '/real/a.html', content: sharedHtml, hash: 'h-same', canonicalVerified: true },
    },
    localStorage,
  );

  let watchToken = '';
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const session = `editor-sess-${++opened}`;
      const html = (args as { html: string }).html;
      const sha256 = hashes.get(html) ?? String(hashes.size + 1).padStart(64, 'c');
      hashes.set(html, sha256);
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html`, sha256 };
    }
    if (command === 'watch_document') {
      watchToken = (args as { token: string }).token;
      // Alias now resolves to /real/b.html (even with identical hash/content!).
      return { path: '/real/b.html', content: sharedHtml, hash: 'h-same' };
    }
    if (command === 'read_document') {
      return { path: '/real/b.html', content: sharedHtml, hash: 'h-same' };
    }
    return undefined;
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileHost value={null}>
          <FileThread value="thread-1">
            <FileEditor
              path={aliasPath}
              cwd="/ws"
              host={null}
              active
              dirtyChanged={() => {}}
              commands={{ current: null }}
              renamed={() => {}}
              viewActions={null}
              openDocument={() => {}}
              quoteTarget={{ threadId: 'thread-1', locked: false }}
            />
          </FileThread>
        </FileHost>
      </DaemonCapabilities>,
    );
  });

  await vi.waitFor(() => {
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();
    expect(watchToken).not.toBe('');
  });

  // Conflict banner surfaces because base.path (/real/a.html) !== disk.path (/real/b.html).
  expect(container.querySelector('.file-conflict')).not.toBeNull();

  // Retained draft A MUST stay bound to /real/a.html and NEVER receive B's state.
  const draftFrame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  const draftHeard = spyMessages(draftFrame);
  await postFrom(draftFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(draftHeard).toEqual([
    { type: 'river-pilot.state.restore', state: { private: 'A state' } },
  ]);

  // Clicking Reload adopts disk (/real/b.html) and switches preview scope cleanly to B.
  const reloadBtn = [...container.querySelectorAll('.file-conflict button')].find(
    (btn) => btn.textContent === 'Reload',
  ) as HTMLButtonElement;
  expect(reloadBtn).toBeDefined();
  await act(async () => {
    reloadBtn.click();
  });
  await vi.waitFor(() => {
    const next = container.querySelector('iframe.html-preview');
    expect(next).not.toBeNull();
    expect(next).not.toBe(draftFrame);
  });
  const bFrame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  const bHeard = spyMessages(bFrame);
  await postFrom(bFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(bHeard).toEqual([{ type: 'river-pilot.state.restore', state: { private: 'B state' } }]);

  // 2. Live file-changed switches canonical path from /real/b.html to /real/c.html with IDENTICAL bytes & hash.
  await act(async () => {
    for (const listener of fileListeners) {
      listener({
        payload: {
          token: watchToken,
          document: { path: '/real/c.html', content: sharedHtml, hash: 'h-same' },
        },
      });
    }
  });
  await vi.waitFor(() => {
    const next = container.querySelector('iframe.html-preview');
    expect(next).not.toBeNull();
    expect(next).not.toBe(bFrame);
  });
  const cFrame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  const cHeard = spyMessages(cFrame);
  await postFrom(cFrame.contentWindow, { type: 'river-pilot.state.get' });
  // /real/c.html has no saved state and MUST NOT read /real/b.html's state.
  expect(cHeard).toEqual([]);
});

it('keeps a dirty draft bound to its original base path even when another canonical file has identical content', async () => {
  const baseAHtml =
    '<!doctype html><html><head><title>Shared Title</title></head><body>original A</body></html>';
  const equalDraftAndBHtml =
    '<!doctype html><html><head><title>Shared Title</title></head><body>identical text</body></html>';

  setPageState({ threadId: 'thread-1', host: null, path: '/real/a.html' }, 'title:Shared Title', {
    private: 'A state',
  });
  setPageState({ threadId: 'thread-1', host: null, path: '/real/b.html' }, 'title:Shared Title', {
    private: 'B state',
  });

  const aliasPath = '/ws/equal-alias.html';
  const draftKey = fileDraftKey('/ws', aliasPath, null);
  preserveFileDraft(
    draftKey,
    {
      text: equalDraftAndBHtml,
      base: { path: '/real/a.html', content: baseAHtml, hash: 'h-a', canonicalVerified: true },
      disk: { path: '/real/a.html', content: baseAHtml, hash: 'h-a', canonicalVerified: true },
    },
    localStorage,
  );

  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const session = `equal-sess-${++opened}`;
      const html = (args as { html: string }).html;
      const sha256 = hashes.get(html) ?? String(hashes.size + 1).padStart(64, 'd');
      hashes.set(html, sha256);
      return { session, url: `river-pilot-page://${session}/__riverPilot_index__.html`, sha256 };
    }
    if (command === 'watch_document') {
      // Alias now resolves to /real/b.html whose disk content equals the dirty draft text.
      return { path: '/real/b.html', content: equalDraftAndBHtml, hash: 'h-b' };
    }
    return undefined;
  });

  await act(async () => {
    root.render(
      <DaemonCapabilities value={['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY]}>
        <FileHost value={null}>
          <FileThread value="thread-1">
            <FileEditor
              path={aliasPath}
              cwd="/ws"
              host={null}
              active
              dirtyChanged={() => {}}
              commands={{ current: null }}
              renamed={() => {}}
              viewActions={null}
              openDocument={() => {}}
              quoteTarget={{ threadId: 'thread-1', locked: false }}
            />
          </FileThread>
        </FileHost>
      </DaemonCapabilities>,
    );
  });

  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  // Path conflict MUST stay visible and draft MUST stay bound to /real/a.html (never B!).
  expect(container.querySelector('.file-conflict')).not.toBeNull();
  const frame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  const heard = spyMessages(frame);
  await postFrom(frame.contentWindow, { type: 'river-pilot.state.get' });
  expect(heard).toEqual([{ type: 'river-pilot.state.restore', state: { private: 'A state' } }]);
});

it('gates page-state persistence on canonical_document_paths from the serving daemon across local, peer, rollback, and legacy drafts', async () => {
  const html =
    '<!doctype html><html><head><meta name="river-pilot-state-id" content="dash"><title>Dash</title></head><body>ok</body></html>';
  const localScope = { threadId: 'thread-1', host: null, path: '/ws/dash.html' };
  const peerScope = { threadId: 'thread-1', host: 'vm-old', path: '/ws/dash.html' };
  setPageState(localScope, 'id:dash', { scrollY: 120 });
  setPageState(peerScope, 'id:dash', { scrollY: 240 });

  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'page_preview_open') {
      const session = `cap-sess-${++opened}`;
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: String(opened).padStart(64, 'e'),
      };
    }
    if (command === 'watch_document' || command === 'read_document') {
      return { path: '/ws/dash.html', content: html, hash: 'h-dash' };
    }
    return undefined;
  });

  const renderEditor = async (
    capabilities: readonly string[],
    fileHost: string | null,
    filePath = '/ws/dash.html',
  ) => {
    await act(async () => {
      root.render(
        <DaemonCapabilities value={capabilities}>
          <FileHost value={fileHost}>
            <FileThread value="thread-1">
              <FileEditor
                path={filePath}
                cwd="/ws"
                host={fileHost}
                active
                dirtyChanged={() => {}}
                commands={{ current: null }}
                renamed={() => {}}
                viewActions={null}
                openDocument={() => {}}
                quoteTarget={{ threadId: 'thread-1', locked: false }}
              />
            </FileThread>
          </FileHost>
        </DaemonCapabilities>,
      );
    });
    await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
    return container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  };

  // 1. Old local daemon lacking canonical_document_paths: restore & save are disabled.
  const oldLocalFrame = await renderEditor(['page_reply'], null);
  const oldLocalHeard = spyMessages(oldLocalFrame);
  await postFrom(oldLocalFrame.contentWindow, { type: 'river-pilot.state.get' });
  await postFrom(oldLocalFrame.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 999 },
  });
  expect(oldLocalHeard).toEqual([]);
  expect(getPageState(localScope, 'id:dash')).toEqual({ scrollY: 120 });

  // 2. Local daemon upgrades (advertises canonical_document_paths) -> enabled; then rolls back -> disabled immediately.
  await act(async () => root.unmount());
  root = createRoot(container);
  clearDocumentCache();
  const newLocalFrame = await renderEditor(
    ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY],
    null,
  );
  const newLocalHeard = spyMessages(newLocalFrame);
  await postFrom(newLocalFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(newLocalHeard).toEqual([{ type: 'river-pilot.state.restore', state: { scrollY: 120 } }]);

  // Simulate local daemon rollback without unmounting the preview.
  await renderEditor(['page_reply'], null);
  const rolledBackHeard = spyMessages(newLocalFrame);
  await postFrom(newLocalFrame.contentWindow, { type: 'river-pilot.state.get' });
  await postFrom(newLocalFrame.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 888 },
  });
  expect(rolledBackHeard).toEqual([]);
  expect(getPageState(localScope, 'id:dash')).toEqual({ scrollY: 120 });

  // 3. Linked peer lacking canonical_document_paths (even when local hub advertises it): disabled for peer files.
  await act(async () => root.unmount());
  root = createRoot(container);
  clearDocumentCache();
  setHostsForTest({
    self: { id: 'local-host', name: 'local' },
    hosts: [
      {
        id: 'vm-old',
        name: 'vm-old',
        state: 'connected',
        daemon: { capabilities: ['page_reply'] },
      },
    ],
  });
  const oldPeerFrame = await renderEditor(
    ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY],
    'vm-old',
  );
  const oldPeerHeard = spyMessages(oldPeerFrame);
  await postFrom(oldPeerFrame.contentWindow, { type: 'river-pilot.state.get' });
  await postFrom(oldPeerFrame.contentWindow, {
    type: 'river-pilot.state',
    state: { scrollY: 777 },
  });
  expect(oldPeerHeard).toEqual([]);
  expect(getPageState(peerScope, 'id:dash')).toEqual({ scrollY: 240 });

  // 4. Peer advertises canonical_document_paths -> enabled; peer disconnects/rolls back -> immediately disabled.
  await act(async () => root.unmount());
  root = createRoot(container);
  clearDocumentCache();
  setHostsForTest({
    self: { id: 'local-host', name: 'local' },
    hosts: [
      {
        id: 'vm-old',
        name: 'vm-old',
        state: 'connected',
        daemon: { capabilities: ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY] },
      },
    ],
  });
  const upgradedPeerFrame = await renderEditor(
    ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY],
    'vm-old',
  );
  const upgradedPeerHeard = spyMessages(upgradedPeerFrame);
  await postFrom(upgradedPeerFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(upgradedPeerHeard).toEqual([
    { type: 'river-pilot.state.restore', state: { scrollY: 240 } },
  ]);

  await act(async () => {
    setHostsForTest({
      self: { id: 'local-host', name: 'local' },
      hosts: [{ id: 'vm-old', name: 'vm-old', state: 'reconnecting' }],
    });
  });
  const disconnectedPeerHeard = spyMessages(upgradedPeerFrame);
  await postFrom(upgradedPeerFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(disconnectedPeerHeard).toEqual([]);

  // 5. Legacy dirty draft (canonicalVerified absent) stays gated OFF even after local daemon upgrades.
  await act(async () => root.unmount());
  root = createRoot(container);
  clearDocumentCache();
  const legacyPath = '/ws/legacy-draft.html';
  const legacyDraftKey = fileDraftKey('/ws', legacyPath, null);
  preserveFileDraft(
    legacyDraftKey,
    {
      text: `${html}<!-- draft -->`,
      base: { path: '/ws/dash.html', content: html, hash: 'h-old' },
      disk: { path: '/ws/dash.html', content: html, hash: 'h-old' },
    },
    localStorage,
  );
  const legacyDraftFrame = await renderEditor(
    ['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY],
    null,
    legacyPath,
  );
  const legacyHeard = spyMessages(legacyDraftFrame);
  await postFrom(legacyDraftFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(legacyHeard).toEqual([]);
});

it('keeps an unverified displayed iframe gated during an in-place daemon upgrade while replacement preview open is deferred', async () => {
  const sharedTitleHtml = (marker: string) =>
    `<!doctype html><html><head><title>Shared Dash</title></head><body>${marker}</body></html>`;
  const scopeA = { threadId: 'thread-1', host: null, path: '/real/a.html' };
  const scopeB = { threadId: 'thread-1', host: null, path: '/real/b.html' };
  setPageState(scopeA, 'title:Shared Dash', { secret: 'A-only' });
  setPageState(scopeB, 'title:Shared Dash', { secret: 'B-only' });

  let resolveReplacementPreview:
    ((value: { session: string; url: string; sha256: string }) => void) | undefined;
  let watchCount = 0;

  vi.mocked(invoke).mockImplementation((command, args) => {
    if (command === 'page_preview_open') {
      const html = (args as { html: string }).html;
      if (html.includes('from-b-upgraded')) {
        // Defer the replacement preview session to expose the in-place upgrade interval.
        return new Promise((resolve) => {
          resolveReplacementPreview = resolve;
        });
      }
      const session = `upgrade-sess-${++opened}`;
      return Promise.resolve({
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: String(opened).padStart(64, 'f'),
      });
    }
    if (command === 'watch_document') {
      watchCount++;
      if (watchCount === 1) {
        // Older daemon served B's bytes under stale path /real/a.html.
        return Promise.resolve({
          path: '/real/a.html',
          content: sharedTitleHtml('from-b-stale'),
          hash: 'h-b-stale',
        });
      }
      // Upgraded daemon returns B's true canonical path /real/b.html.
      return Promise.resolve({
        path: '/real/b.html',
        content: sharedTitleHtml('from-b-upgraded'),
        hash: 'h-b-upgraded',
      });
    }
    return Promise.resolve(undefined);
  });

  const fileListeners = new Set<(event: { payload: unknown }) => void>();
  vi.mocked(listen).mockImplementation(async (name, callback) => {
    if (name === 'file-changed') {
      const handler = callback as (event: { payload: unknown }) => void;
      fileListeners.add(handler);
      return () => fileListeners.delete(handler);
    }
    return () => {};
  });

  // 1. Mount under an older local daemon (lacks canonical_document_paths).
  let watchToken = '';
  const origInvoke = vi.mocked(invoke).getMockImplementation()!;
  vi.mocked(invoke).mockImplementation((command, args) => {
    if (command === 'watch_document') watchToken = (args as { token: string }).token;
    return origInvoke(command, args);
  });

  const renderInPlace = async (capabilities: readonly string[]) => {
    await act(async () => {
      root.render(
        <DaemonCapabilities value={capabilities}>
          <FileHost value={null}>
            <FileThread value="thread-1">
              <FileEditor
                path="/ws/alias.html"
                cwd="/ws"
                host={null}
                active
                dirtyChanged={() => {}}
                commands={{ current: null }}
                renamed={() => {}}
                viewActions={null}
                openDocument={() => {}}
                quoteTarget={{ threadId: 'thread-1', locked: false }}
              />
            </FileThread>
          </FileHost>
        </DaemonCapabilities>,
      );
    });
  };

  await renderInPlace(['page_reply']);
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const oldFrame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;

  // 2. Daemon upgrades in-place WITHOUT unmounting FileEditor/HtmlPreview, and delivers the verified B document.
  await renderInPlace(['page_reply', CANONICAL_DOCUMENT_PATHS_CAPABILITY]);
  await act(async () => {
    for (const listener of fileListeners) {
      listener({
        payload: {
          token: watchToken,
          document: {
            path: '/real/b.html',
            content: sharedTitleHtml('from-b-upgraded'),
            hash: 'h-b-upgraded',
          },
        },
      });
    }
  });
  await vi.waitFor(() => expect(resolveReplacementPreview).toBeDefined());

  // While replacement page_preview_open is still pending, oldFrame is STILL mounted.
  // It MUST remain gated OFF and NEVER receive /real/a.html's saved state or write to it.
  expect(container.querySelector('iframe.html-preview')).toBe(oldFrame);
  const staleWindowHeard = spyMessages(oldFrame);
  await postFrom(oldFrame.contentWindow, { type: 'river-pilot.state.get' });
  await postFrom(oldFrame.contentWindow, {
    type: 'river-pilot.state',
    state: { secret: 'poisoned' },
  });
  expect(staleWindowHeard).toEqual([]);
  expect(getPageState(scopeA, 'title:Shared Dash')).toEqual({ secret: 'A-only' });
  expect(getPageState(scopeB, 'title:Shared Dash')).toEqual({ secret: 'B-only' });

  // 3. Once the deferred replacement preview resolves, the new verified iframe mounts scoped strictly to /real/b.html.
  await act(async () => {
    resolveReplacementPreview!({
      session: `upgrade-sess-${++opened}`,
      url: `river-pilot-page://upgrade-sess-${opened}/__riverPilot_index__.html`,
      sha256: String(opened).padStart(64, 'a'),
    });
  });
  await vi.waitFor(() => {
    const next = container.querySelector('iframe.html-preview');
    expect(next).not.toBeNull();
    expect(next).not.toBe(oldFrame);
  });
  const newFrame = container.querySelector('iframe.html-preview') as HTMLIFrameElement;
  const newFrameHeard = spyMessages(newFrame);
  await postFrom(newFrame.contentWindow, { type: 'river-pilot.state.get' });
  expect(newFrameHeard).toEqual([
    { type: 'river-pilot.state.restore', state: { secret: 'B-only' } },
  ]);
  expect(getPageState(scopeA, 'title:Shared Dash')).toEqual({ secret: 'A-only' });
});
