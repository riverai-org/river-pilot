// @vitest-environment jsdom
import { act, memo, Profiler, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const native = vi.hoisted(() => ({
  invoke:
    vi.fn<
      (
        command: string,
        args?: Record<string, unknown> | Uint8Array,
        options?: { headers?: Record<string, string> },
      ) => Promise<unknown>
    >(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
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
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
  loadCompose: async () => [],
  clearCompose: () => {},
  subscribeLaunchCommitted: () => () => {},
}));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/api', async () => ({
  isLinkError: (await import('../src/linkError')).isLinkError,
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async () => ({ prs: [] })),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn(() => 1) }));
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

import { App } from '../src/App';
import { backend } from '../src/api';
import { composerDraft, flushDrafts, seedComposerDraft } from '../src/composerDrafts';
import { guardFileDrops } from '../src/dropGuard';
import type { DeferredFile } from '../src/fileDrop';
import { setHostsForTest } from '../src/hosts';
import { linuxFileDropReplayer } from '../src/linuxFileDrop';
import { NAVIGATION_KEY, type NavigationState } from '../src/navigation';
import {
  canDropFilesOnThread,
  createThreadDropBus,
  useSidebarFileDrop,
} from '../src/sidebarFileDrop';
import { SPLIT_KEY } from '../src/splitView';
import { defaultConfig, type Thread, type Warp } from '../src/types';
import { paneStart } from '../src/workspacePane';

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

function rowEntry(row: Thread) {
  return { tbl: 'threads', key: row.id, thread: row.id, seq: 1, row: { id: row.id, body: row } };
}

function drag(
  type: 'dragenter' | 'dragover' | 'dragleave' | 'drop',
  target: Element,
  files: File[] = [],
  types: readonly string[] = ['Files'],
) {
  const event = new Event(type, { bubbles: true, cancelable: true });
  const dataTransfer = { files, types, dropEffect: 'none' };
  Object.defineProperty(event, 'dataTransfer', { value: dataTransfer, configurable: true });
  target.dispatchEvent(event);
  return event as Event & { dataTransfer: typeof dataTransfer };
}

function encodeFilePayload(mediaType: string, bytes: Uint8Array): ArrayBuffer {
  const mime = new TextEncoder().encode(mediaType);
  const out = new Uint8Array(1 + 2 + mime.length + bytes.length);
  out[0] = 1;
  out[1] = (mime.length >> 8) & 0xff;
  out[2] = mime.length & 0xff;
  out.set(mime, 3);
  out.set(bytes, 3 + mime.length);
  return out.buffer;
}

describe('sidebar thread row file drop', () => {
  let container: HTMLDivElement;
  let root: Root;
  let storage: Map<string, string>;
  let unguard: (() => void) | undefined;
  let savedAttachments: { name: string; mediaType: string; host?: string }[];

  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    sessionStorage.clear();
    storage = new Map();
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
    vi.stubGlobal(
      'IntersectionObserver',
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
    const valueSetter = Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      'value',
    )!.set!;
    Object.defineProperty(document, 'execCommand', {
      configurable: true,
      value: (...[command, , text = '']: Parameters<Document['execCommand']>) => {
        const input = document.activeElement;
        if (command !== 'insertText' || !(input instanceof HTMLTextAreaElement)) return false;
        const start = input.selectionStart ?? input.value.length;
        const end = input.selectionEnd ?? input.value.length;
        const value = input.value;
        const init = { bubbles: true, inputType: 'insertText', data: text };
        input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
        valueSetter.call(input, value.slice(0, start) + text + value.slice(end));
        input.setSelectionRange(start + text.length, start + text.length);
        input.dispatchEvent(new InputEvent('input', init));
        return true;
      },
    });
    vi.mocked(backend).mockImplementation(async (method: string) =>
      method === 'attach' ? { state: 'local' } : { docs: [], skills: [], invalidSkills: [] },
    );
    savedAttachments = [];
    unguard = guardFileDrops(window);
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    flushDrafts();
    unguard?.();
    unguard = undefined;
    await act(async () => root.unmount());
    container.remove();
    document.body.classList.remove('sorting');
    delete (document as Partial<Document>).execCommand;
    paneStart.set('beside');
    setHostsForTest({});
    native.listeners.clear();
    vi.clearAllMocks();
    vi.unstubAllGlobals();
  });

  async function mountApp(options: {
    threads: Thread[];
    warps?: Warp[];
    selected: string;
    split?: { left: string; right: string; focus: 'left' | 'right'; ratio: number };
  }) {
    for (const thread of options.threads) {
      seedComposerDraft(thread.id, { text: '', attachments: [] });
    }
    storage.set('river-pilot-selected', options.selected);
    if (options.split) {
      storage.set(SPLIT_KEY, JSON.stringify(options.split));
    }
    native.invoke.mockImplementation(async (command, args, invokeOptions) => {
      if (command === 'rows') {
        return { entries: options.threads.map(rowEntry), through: 1 };
      }
      if (command === 'views') {
        return { outstandingRequests: [], closable: [], discards: true };
      }
      if (command === 'snapshot') {
        return {
          warps: options.warps ?? [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
        };
      }
      if (command === 'transcript_page') {
        const threadId = (args as { threadId?: string } | undefined)?.threadId ?? '';
        return { threadId, items: [], before: null };
      }
      if (command === 'save_attachment') {
        const headers = invokeOptions?.headers ?? {};
        const name = headers['x-attachment-name']
          ? (JSON.parse(headers['x-attachment-name']) as string)
          : 'file';
        const mediaType = headers['x-attachment-type']
          ? (JSON.parse(headers['x-attachment-type']) as string)
          : 'application/octet-stream';
        const host = headers['x-attachment-host']
          ? (JSON.parse(headers['x-attachment-host']) as string)
          : undefined;
        savedAttachments.push({ name, mediaType, host });
        return {
          path: `/attachments/${host ?? 'local'}/${name}`,
          name,
          mediaType,
        };
      }
      if (command === 'app_notices') return [];
      if (command === 'local_history_status') return { state: 'none' };
      if (command === 'take_notification_target' || command === 'take_link') return null;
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
      ) {
        return true;
      }
      throw new Error(`Unexpected IPC command: ${command}`);
    });

    await act(async () => root.render(<App />));
    await vi.waitFor(() => {
      expect(container.querySelector('.sidebar .thread-row')).not.toBeNull();
      expect(container.querySelector('textarea[aria-label="Message"]')).not.toBeNull();
    });
  }

  it('highlights only the hovered sidebar thread row for OS file drags and ignores non-file drags', async () => {
    const warp: Warp = { id: 'warp-1', name: 'Alpha', color: 0 };
    const threadA = makeThread('thread-a', { title: 'Thread A', position: 0, warp: warp.id });
    const threadB = makeThread('thread-b', { title: 'Thread B', position: 1 });
    await mountApp({ threads: [threadA, threadB], warps: [warp], selected: threadA.id });

    const rowA = container.querySelector<HTMLElement>('.thread-row[data-thread="thread-a"]')!;
    const rowB = container.querySelector<HTMLElement>('.thread-row[data-thread="thread-b"]')!;
    const rowALabel = rowA.querySelector('.thread-select')!;
    const rowBLabel = rowB.querySelector('.thread-select')!;

    // Non-file drag must not highlight or swallow dragover.
    const textOver = drag('dragover', rowBLabel, [], ['text/plain']);
    expect(rowB.dataset.fileDrop).toBeUndefined();
    expect(textOver.defaultPrevented).toBe(false);

    // OS file drag highlights only the hovered row and accepts copy.
    drag('dragenter', rowBLabel);
    const overB = drag('dragover', rowBLabel);
    expect(overB.defaultPrevented).toBe(true);
    expect(overB.dataTransfer.dropEffect).toBe('copy');
    expect(rowB.dataset.fileDrop).toBe('true');
    expect(rowA.dataset.fileDrop).toBeUndefined();

    // Moving onto another row transfers the highlight cleanly.
    drag('dragenter', rowALabel);
    drag('dragleave', rowBLabel);
    expect(rowA.dataset.fileDrop).toBe('true');
    expect(rowB.dataset.fileDrop).toBeUndefined();

    // Internal sidebar sorting suppresses file-drop highlighting.
    document.body.classList.add('sorting');
    const sortingOver = drag('dragover', rowBLabel);
    expect(rowB.dataset.fileDrop).toBeUndefined();
    expect(rowA.dataset.fileDrop).toBeUndefined();
    expect(sortingOver.dataTransfer.dropEffect).toBe('none');
    document.body.classList.remove('sorting');

    // Window dragend clears any active highlight.
    drag('dragenter', rowBLabel);
    expect(rowB.dataset.fileDrop).toBe('true');
    window.dispatchEvent(new Event('dragend'));
    expect(rowB.dataset.fileDrop).toBeUndefined();
  });

  it('switches to an inactive thread row on drop, attaches to its composer, and focuses it', async () => {
    const warp: Warp = { id: 'warp-1', name: 'Feature', color: 1 };
    const threadA = makeThread('thread-a', { title: 'Active Thread', position: 0 });
    const threadB = makeThread('thread-b', {
      title: 'Target Thread',
      position: 1,
      warp: warp.id,
    });
    await mountApp({ threads: [threadA, threadB], warps: [warp], selected: threadA.id });

    const rowB = container.querySelector<HTMLElement>('.thread-row[data-thread="thread-b"]')!;
    const rowBButton = rowB.querySelector('.thread-select')!;
    const files = [
      new File(['png-bytes'], 'diagram.png', { type: 'image/png' }),
      new File(['hello world'], 'spec.txt', { type: 'text/plain' }),
    ];

    drag('dragenter', rowBButton);
    expect(rowB.dataset.fileDrop).toBe('true');

    let dropped!: Event;
    await act(async () => {
      dropped = drag('drop', rowBButton, files);
    });
    expect(dropped.defaultPrevented).toBe(true);
    expect(rowB.dataset.fileDrop).toBeUndefined();

    // Switched to thread B.
    await vi.waitFor(() => {
      expect(
        container
          .querySelector('.thread-row[data-thread="thread-b"]')
          ?.classList.contains('selected'),
      ).toBe(true);
    });

    // Both files attached to thread B's composer, NOT thread A's.
    await vi.waitFor(() => {
      expect(composerDraft(threadB).attachments.map((a) => a.name)).toEqual([
        'Image 1',
        'spec.txt',
      ]);
    });
    expect(composerDraft(threadA).attachments).toEqual([]);
    expect(composerDraft(threadA).text).toBe('');
    expect(savedAttachments.map((entry) => entry.name)).toEqual(['diagram.png', 'spec.txt']);

    // Thread B's composer is focused.
    const messageBox = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect(document.activeElement).toBe(messageBox);
  });

  it('attaches cleanly when dropping onto the already-selected thread row without redundant navigation', async () => {
    const threadA = makeThread('thread-a', { title: 'Current Thread', position: 0 });
    const threadB = makeThread('thread-b', { title: 'Other Thread', position: 1 });
    await mountApp({ threads: [threadA, threadB], selected: threadA.id });

    const rowA = container.querySelector<HTMLElement>('.thread-row[data-thread="thread-a"]')!;
    const rowAButton = rowA.querySelector<HTMLButtonElement>('.thread-select')!;
    // Move focus away from the composer onto the sidebar row before dropping an image-only file.
    rowAButton.focus();
    expect(document.activeElement).toBe(rowAButton);

    const historyBefore = sessionStorage.getItem(NAVIGATION_KEY);
    expect(historyBefore).not.toBeNull();
    await act(async () => {
      drag('drop', rowAButton, [new File(['img'], 'only-pic.png', { type: 'image/png' })]);
    });

    await vi.waitFor(() => {
      expect(composerDraft(threadA).attachments.map((a) => a.name)).toEqual(['Image 1']);
    });
    expect(sessionStorage.getItem(NAVIGATION_KEY)).toBe(historyBefore);
    const messageBox = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect(document.activeElement).toBe(messageBox);
  });

  it('appends dropped files without erasing a saved full-text selection on an inactive thread', async () => {
    const threadA = makeThread('thread-a', { title: 'Thread A', position: 0 });
    const threadB = makeThread('thread-b', { title: 'Thread B', position: 1 });
    await mountApp({ threads: [threadA, threadB], selected: threadB.id });

    // Type an unsent draft in Thread B and select all of it before switching away to Thread A.
    const boxB = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
    boxB.focus();
    await act(async () => {
      document.execCommand('insertText', false, 'unsent work');
    });
    boxB.setSelectionRange(0, boxB.value.length);
    expect(composerDraft(threadB).text).toBe('unsent work');

    // Switch to Thread A so Thread B's selection is saved in useComposerPosition.
    const rowAButton = container.querySelector<HTMLButtonElement>(
      '.thread-row[data-thread="thread-a"] .thread-select',
    )!;
    await act(async () => rowAButton.click());
    await vi.waitFor(() => {
      expect(
        container
          .querySelector('.thread-row[data-thread="thread-a"]')
          ?.classList.contains('selected'),
      ).toBe(true);
    });

    // Drop notes.txt onto Thread B's sidebar row: must preserve 'unsent work' and append the link.
    const rowBButton = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="thread-b"] .thread-select',
    )!;
    await act(async () => {
      drag('drop', rowBButton, [new File(['body'], 'notes.txt', { type: 'text/plain' })]);
    });

    await vi.waitFor(() => {
      expect(composerDraft(threadB).attachments.map((a) => a.name)).toEqual(['notes.txt']);
    });
    expect(composerDraft(threadB).text).toContain('unsent work');
    expect(composerDraft(threadB).text).toContain('/attachments/local/notes.txt');
  });

  it('clears the covering document in takeover navigation history when dropping onto a thread row', async () => {
    paneStart.set('takeover');
    const threadA = makeThread('thread-a', { title: 'Thread A', position: 0 });
    const threadB = makeThread('thread-b', { title: 'Thread B', position: 1 });
    sessionStorage.setItem(
      NAVIGATION_KEY,
      JSON.stringify({
        back: [],
        current: {
          location: {
            thread: threadA.id,
            document: { id: 'instructions', kind: 'instructions' },
          },
          view: {},
        },
        forward: [],
      } satisfies NavigationState),
    );
    await mountApp({ threads: [threadA, threadB], selected: threadA.id });

    const conversation = container.querySelector<HTMLElement>('main.conversation')!;
    expect(conversation.hasAttribute('inert')).toBe(true);

    const rowAButton = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="thread-a"] .thread-select',
    )!;
    await act(async () => {
      drag('drop', rowAButton, [new File(['hi'], 'takeover.txt', { type: 'text/plain' })]);
    });

    await vi.waitFor(() => {
      expect(conversation.hasAttribute('inert')).toBe(false);
      expect(composerDraft(threadA).attachments.map((a) => a.name)).toEqual(['takeover.txt']);
    });
    const nav = JSON.parse(sessionStorage.getItem(NAVIGATION_KEY)!) as NavigationState;
    expect(nav.current.location.thread).toBe(threadA.id);
    expect(nav.current.location.document).toBeUndefined();
    expect(nav.current.location.destination).toBeUndefined();
  });

  it('refuses sidebar drops when the window daemon or target host data channel is down', async () => {
    setHostsForTest({
      self: { id: 'local-host', name: 'laptop' },
      hosts: [{ id: 'vm-data-down', name: 'vm-data-down', state: 'connected', data: 'down' }],
    });
    const localThread = makeThread('local-1', {
      title: 'Local',
      host: 'local-host',
      position: 0,
    });
    const remoteDataDown = makeThread('remote-down', {
      title: 'Remote Data Down',
      host: 'vm-data-down',
      position: 1,
    });
    await mountApp({ threads: [localThread, remoteDataDown], selected: localThread.id });

    // Linked host connected on control but with data channel down refuses drop.
    const remoteRow = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="remote-down"]',
    )!;
    const remoteOver = drag('dragover', remoteRow.querySelector('.thread-select')!);
    expect(remoteRow.dataset.fileDrop).toBeUndefined();
    expect(remoteOver.dataTransfer.dropEffect).toBe('none');
    await act(async () => {
      drag('drop', remoteRow.querySelector('.thread-select')!, [
        new File(['x'], 'blocked.txt', { type: 'text/plain' }),
      ]);
    });
    expect(savedAttachments).toEqual([]);

    // Window daemon connected on control but with data channel down refuses drops on local rows too.
    await act(async () => {
      native.listeners.get('river-pilot-attach')?.({
        payload: { state: 'connected', host: 'remote-daemon', data: 'down' },
      });
    });
    const localRow = container.querySelector<HTMLElement>('.thread-row[data-thread="local-1"]')!;
    const localOver = drag('dragover', localRow.querySelector('.thread-select')!);
    expect(localRow.dataset.fileDrop).toBeUndefined();
    expect(localOver.dataTransfer.dropEffect).toBe('none');
    await act(async () => {
      drag('drop', localRow.querySelector('.thread-select')!, [
        new File(['y'], 'blocked-local.txt', { type: 'text/plain' }),
      ]);
    });
    expect(savedAttachments).toEqual([]);
  });

  it('uploads dropped files to the target thread host when switching across hosts', async () => {
    setHostsForTest({
      self: { id: 'local-host', name: 'laptop' },
      hosts: [{ id: 'vm-host', name: 'dev-vm', state: 'connected', synced: true }],
    });
    const localThread = makeThread('local-1', {
      title: 'Local Thread',
      host: 'local-host',
      position: 0,
    });
    const remoteThread = makeThread('remote-1', {
      title: 'Remote Thread',
      host: 'vm-host',
      position: 1,
    });
    await mountApp({ threads: [localThread, remoteThread], selected: localThread.id });

    const remoteRow = container.querySelector<HTMLElement>('.thread-row[data-thread="remote-1"]')!;
    await act(async () => {
      drag('drop', remoteRow.querySelector('.thread-select')!, [
        new File(['remote payload'], 'config.yaml', { type: 'text/plain' }),
      ]);
    });

    await vi.waitFor(() => {
      expect(composerDraft(remoteThread).attachments.map((a) => a.name)).toEqual(['config.yaml']);
    });
    expect(savedAttachments).toEqual([
      { name: 'config.yaml', mediaType: 'text/plain', host: 'vm-host' },
    ]);
    expect(composerDraft(localThread).attachments).toEqual([]);
  });

  it('refuses drops on retired, moved, and offline-host rows without switching or uploading', async () => {
    setHostsForTest({
      self: { id: 'local-host', name: 'laptop' },
      hosts: [{ id: 'offline-vm', name: 'offline-vm', state: 'reconnecting' }],
    });
    const activeThread = makeThread('active-1', {
      title: 'Active Thread',
      host: 'local-host',
      position: 0,
    });
    const movedThread = makeThread('moved-1', {
      title: 'Moved Thread',
      host: 'local-host',
      position: 1,
      movedTo: { host: 'other', name: 'other-host', at: '2026-01-01T00:00:00Z' },
    });
    const offlineThread = makeThread('offline-1', {
      title: 'Offline Thread',
      host: 'offline-vm',
      position: 2,
    });
    const retiredThread = makeThread('retired-1', {
      title: 'Retired Thread',
      host: 'local-host',
      placement: 'retired',
      position: 3,
      lastUsedAt: new Date().toISOString(),
    });
    await mountApp({
      threads: [activeThread, movedThread, offlineThread, retiredThread],
      selected: activeThread.id,
    });

    // Expand the Retired section so its row is visible in the sidebar.
    const retiredToggle = [
      ...container.querySelectorAll<HTMLButtonElement>('.section-toggle'),
    ].find((btn) => btn.textContent?.includes('Retired'))!;
    await act(async () => retiredToggle.click());

    for (const id of [movedThread.id, offlineThread.id, retiredThread.id]) {
      const row = container.querySelector<HTMLElement>(`.thread-row[data-thread="${id}"]`)!;
      expect(row).not.toBeNull();
      const target = row.querySelector('.thread-select')!;
      drag('dragenter', target);
      const over = drag('dragover', target);
      expect(row.dataset.fileDrop).toBeUndefined();
      expect(over.dataTransfer.dropEffect).toBe('none');

      await act(async () => {
        drag('drop', target, [new File(['x'], `${id}.txt`, { type: 'text/plain' })]);
      });
    }

    expect(
      container
        .querySelector('.thread-row[data-thread="active-1"]')
        ?.classList.contains('selected'),
    ).toBe(true);
    expect(savedAttachments).toEqual([]);
    expect(composerDraft(activeThread).attachments).toEqual([]);
    expect(composerDraft(movedThread).attachments).toEqual([]);
    expect(composerDraft(offlineThread).attachments).toEqual([]);
    expect(composerDraft(retiredThread).attachments).toEqual([]);
  });

  it('focuses the target split pane and attaches when dropping onto a split-view sidebar pill', async () => {
    const leftThread = makeThread('left-thread', { title: 'Left', position: 0 });
    const rightThread = makeThread('right-thread', { title: 'Right', position: 1 });
    await mountApp({
      threads: [leftThread, rightThread],
      selected: leftThread.id,
      split: { left: leftThread.id, right: rightThread.id, focus: 'left', ratio: 0.5 },
    });

    const rightPill = container.querySelector<HTMLElement>(
      '.split-pill[data-pill-thread="right-thread"]',
    )!;
    expect(rightPill).not.toBeNull();
    const rightPillButton = rightPill.querySelector('.thread-select')!;

    drag('dragenter', rightPillButton);
    const over = drag('dragover', rightPillButton);
    expect(over.defaultPrevented).toBe(true);
    expect(over.dataTransfer.dropEffect).toBe('copy');
    expect(rightPill.dataset.fileDrop).toBe('true');

    await act(async () => {
      drag('drop', rightPillButton, [new File(['split'], 'right.txt', { type: 'text/plain' })]);
    });

    // Both panes remain open; right pane is now focused and receives the file.
    await vi.waitFor(() => {
      const rightPane = container.querySelector<HTMLElement>(
        '.thread-pane[data-pane-thread="right-thread"]',
      );
      expect(rightPane?.dataset.focused).toBe('true');
      expect(composerDraft(rightThread).attachments.map((a) => a.name)).toEqual(['right.txt']);
    });
    expect(container.querySelectorAll('.thread-pane')).toHaveLength(2);
    expect(composerDraft(leftThread).attachments).toEqual([]);
    const rightInput = container.querySelector<HTMLTextAreaElement>(
      '.thread-pane[data-pane-thread="right-thread"] textarea[aria-label="Message"]',
    )!;
    expect(document.activeElement).toBe(rightInput);
  });

  it('does not steal focus from the other split pane when a delayed Wayland sidebar drop resolves', async () => {
    const leftThread = makeThread('left-thread', { title: 'Left', position: 0 });
    const rightThread = makeThread('right-thread', { title: 'Right', position: 1 });
    await mountApp({
      threads: [leftThread, rightThread],
      selected: leftThread.id,
      split: { left: leftThread.id, right: rightThread.id, focus: 'left', ratio: 0.5 },
    });

    const rightPillTarget = container.querySelector<HTMLElement>(
      '.split-pill[data-pill-thread="right-thread"] .thread-select',
    )!;
    const replayer = linuxFileDropReplayer({
      at: () => rightPillTarget,
      pageWidth: () => 1000,
      readFile: async () => encodeFilePayload('text/plain', new TextEncoder().encode('delayed')),
      discard: () => {},
      setAccepted: () => {},
    });

    // Start a lazy Wayland drop on the right split pill, which focuses the right pane.
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'wl-split', x: 100, y: 80, width: 1000 });
    });
    const leftInput = container.querySelector<HTMLTextAreaElement>(
      '.thread-pane[data-pane-thread="left-thread"] textarea[aria-label="Message"]',
    )!;

    // Before the lazy drop resolves, the user switches back to the left split pane and focuses its composer.
    const leftPillButton = container.querySelector<HTMLButtonElement>(
      '.split-pill[data-pill-thread="left-thread"] .thread-select',
    )!;
    await act(async () => leftPillButton.click());
    leftInput.focus();
    expect(document.activeElement).toBe(leftInput);

    // Resolve the delayed Wayland drop on the right pane: attaches to right without stealing focus from left.
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        dropId: 'wl-split',
        x: 100,
        y: 80,
        width: 1000,
        token: 'tok-wl-split',
        files: [{ name: 'late.txt', mediaType: 'text/plain' }],
      });
    });

    await vi.waitFor(() => {
      expect(composerDraft(rightThread).attachments.map((a) => a.name)).toEqual(['late.txt']);
    });
    expect(composerDraft(leftThread).attachments).toEqual([]);
    expect(document.activeElement).toBe(leftInput);
  });

  it('routes Linux GTK3 immediate and lazy Wayland file drops onto sidebar thread rows', async () => {
    const threadA = makeThread('thread-a', { title: 'Thread A', position: 0 });
    const threadB = makeThread('thread-b', { title: 'Thread B', position: 1 });
    const retired = makeThread('thread-retired', {
      title: 'Retired',
      placement: 'retired',
      position: 2,
      lastUsedAt: new Date().toISOString(),
    });
    await mountApp({ threads: [threadA, threadB, retired], selected: threadA.id });

    const retiredToggle = [
      ...container.querySelectorAll<HTMLButtonElement>('.section-toggle'),
    ].find((btn) => btn.textContent?.includes('Retired'))!;
    await act(async () => retiredToggle.click());

    const rowB = container.querySelector<HTMLElement>('.thread-row[data-thread="thread-b"]')!;
    const rowBTarget = rowB.querySelector('.thread-select')!;
    const retiredTarget = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="thread-retired"] .thread-select',
    )!;

    const accepted: boolean[] = [];
    const discarded: string[] = [];
    let pointerTarget: Element | null = retiredTarget;
    const replayer = linuxFileDropReplayer({
      at: () => pointerTarget,
      pageWidth: () => 1000,
      readFile: async (_token, index) =>
        encodeFilePayload('text/plain', new TextEncoder().encode(`linux-file-${index}`)),
      discard: (token) => discarded.push(token),
      setAccepted: (value) => accepted.push(value),
    });

    // Hovering a retired row rejects the drag and discards on drop.
    await act(async () => {
      replayer.handle({ phase: 'enter', x: 50, y: 300, width: 1000 });
    });
    expect(accepted).toEqual([false]);
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 50,
        y: 300,
        width: 1000,
        token: 'tok-retired',
        files: [{ name: 'nope.txt', mediaType: 'text/plain' }],
      });
    });
    expect(discarded).toEqual(['tok-retired']);
    expect(savedAttachments).toEqual([]);

    // Moving onto inactive Thread B highlights it, accepts, switches, and attaches.
    pointerTarget = rowBTarget;
    await act(async () => {
      replayer.handle({ phase: 'enter', x: 50, y: 120, width: 1000 });
    });
    expect(accepted).toEqual([false, true]);
    expect(rowB.dataset.fileDrop).toBe('true');

    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 50,
        y: 120,
        width: 1000,
        token: 'tok-b',
        files: [{ name: 'from-linux.txt', mediaType: 'text/plain' }],
      });
    });
    expect(rowB.dataset.fileDrop).toBeUndefined();
    await vi.waitFor(() => {
      expect(composerDraft(threadB).attachments.map((a) => a.name)).toEqual(['from-linux.txt']);
    });
    expect(composerDraft(threadA).attachments).toEqual([]);
    expect(discarded).toEqual(['tok-retired', 'tok-b']);

    // Lazy Wayland drop (drop_start -> drop) onto Thread A switches back and attaches.
    const rowATarget = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="thread-a"] .thread-select',
    )!;
    pointerTarget = rowATarget;
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'wl-1', x: 50, y: 80, width: 1000 });
    });
    await vi.waitFor(() => {
      expect(
        container
          .querySelector('.thread-row[data-thread="thread-a"]')
          ?.classList.contains('selected'),
      ).toBe(true);
    });
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        dropId: 'wl-1',
        x: 50,
        y: 80,
        width: 1000,
        token: 'tok-wl',
        files: [{ name: 'wayland.txt', mediaType: 'text/plain' }],
      });
    });
    await vi.waitFor(() => {
      expect(composerDraft(threadA).attachments.map((a) => a.name)).toEqual(['wayland.txt']);
    });
    expect(discarded).toEqual(['tok-retired', 'tok-b', 'tok-wl']);
  });

  it('switches to a backlog thread row on drop and attaches files to its composer', async () => {
    const activeThread = makeThread('active-thread', { title: 'Active', position: 0 });
    const backlogThread = makeThread('backlog-thread', {
      title: 'Backlog Item',
      placement: 'backlog',
      position: 1,
    });
    await mountApp({ threads: [activeThread, backlogThread], selected: activeThread.id });

    const backlogToggle = [
      ...container.querySelectorAll<HTMLButtonElement>('.section-toggle'),
    ].find((btn) => btn.textContent?.includes('Backlog'))!;
    await act(async () => backlogToggle.click());

    const backlogRow = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="backlog-thread"]',
    )!;
    expect(backlogRow).not.toBeNull();
    const target = backlogRow.querySelector('.thread-select')!;

    drag('dragenter', target);
    const over = drag('dragover', target);
    expect(over.defaultPrevented).toBe(true);
    expect(over.dataTransfer.dropEffect).toBe('copy');
    expect(backlogRow.dataset.fileDrop).toBe('true');

    await act(async () => {
      drag('drop', target, [new File(['backlog data'], 'backlog.md', { type: 'text/markdown' })]);
    });

    await vi.waitFor(() => {
      expect(
        container
          .querySelector('.thread-row[data-thread="backlog-thread"]')
          ?.classList.contains('selected'),
      ).toBe(true);
      expect(composerDraft(backlogThread).attachments.map((a) => a.name)).toEqual(['backlog.md']);
    });
    expect(composerDraft(activeThread).attachments).toEqual([]);
  });

  it('leaves a destination page and attaches when dropping onto a sidebar thread row', async () => {
    const threadA = makeThread('thread-a', { title: 'Thread A', position: 0 });
    const threadB = makeThread('thread-b', { title: 'Thread B', position: 1 });
    await mountApp({ threads: [threadA, threadB], selected: threadA.id });

    // Navigate to the History destination so no ThreadChat is mounted.
    const historyButton = container.querySelector<HTMLButtonElement>(
      'button.destination[data-destination="history"]',
    )!;
    expect(historyButton).not.toBeNull();
    await act(async () => historyButton.click());
    await vi.waitFor(() => {
      expect(container.querySelector('textarea[aria-label="Message"]')).toBeNull();
    });

    const rowA = container.querySelector<HTMLElement>(
      '.thread-row[data-thread="thread-a"] .thread-select',
    )!;
    await act(async () => {
      drag('drop', rowA, [new File(['from-history'], 'notes.txt', { type: 'text/plain' })]);
    });

    await vi.waitFor(() => {
      expect(composerDraft(threadA).attachments.map((a) => a.name)).toEqual(['notes.txt']);
    });
    const messageBox = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect(document.activeElement).toBe(messageBox);
  });

  it('does not re-render sidebar thread rows when file drag hover moves across them', async () => {
    let rowRenders = 0;
    const Row = memo(function Row({ id }: { id: string }) {
      rowRenders += 1;
      return (
        <div className="thread-row" data-thread={id}>
          <button className="thread-select">{id}</button>
        </div>
      );
    });

    function SidebarHarness() {
      const [ids] = useState(['r1', 'r2', 'r3']);
      const dropHandlers = useSidebarFileDrop({
        canDrop: () => true,
        onDrop: () => {},
      });
      return (
        <Profiler id="sidebar" onRender={() => {}}>
          <aside className="sidebar" {...dropHandlers}>
            {ids.map((id) => (
              <Row key={id} id={id} />
            ))}
          </aside>
        </Profiler>
      );
    }

    await act(async () => root.render(<SidebarHarness />));
    expect(rowRenders).toBe(3);

    const rows = ['r1', 'r2', 'r3'].map((id) =>
      container.querySelector<HTMLElement>(`.thread-row[data-thread="${id}"]`)!,
    );
    drag('dragenter', rows[0].querySelector('.thread-select')!);
    drag('dragover', rows[0].querySelector('.thread-select')!);
    drag('dragenter', rows[1].querySelector('.thread-select')!);
    drag('dragleave', rows[0].querySelector('.thread-select')!);
    drag('dragenter', rows[2].querySelector('.thread-select')!);
    drag('dragleave', rows[1].querySelector('.thread-select')!);

    expect(rows[2].dataset.fileDrop).toBe('true');
    expect(rows[0].dataset.fileDrop).toBeUndefined();
    expect(rows[1].dataset.fileDrop).toBeUndefined();
    expect(rowRenders).toBe(3);
  });

  it('cancels queued deferred files if a thread is pruned or bus is disposed before mount', () => {
    const bus = createThreadDropBus();
    const cancelA = vi.fn();
    const cancelB = vi.fn();
    const deferred = (name: string, cancel: () => void): DeferredFile => ({
      name,
      type: 'text/plain',
      load: async () => null,
      cancel,
    });

    bus.deliver('gone-thread', { kind: 'files', files: [deferred('a.txt', cancelA)] });
    bus.deliver('still-live', { kind: 'files', files: [deferred('b.txt', cancelB)] });
    bus.prune(new Set(['still-live']));

    expect(cancelA).toHaveBeenCalledOnce();
    expect(cancelB).not.toHaveBeenCalled();

    bus.dispose();
    expect(cancelB).toHaveBeenCalledOnce();
  });

  it('respects daemon reachability and thread writability in canDropFilesOnThread', () => {
    const live = makeThread('live', { host: 'local-host' });
    const failedCreate = makeThread('failed', { provisional: { failed: 'error' } });
    const hosts = {
      self: { id: 'local-host', name: 'laptop' },
      hosts: [],
      config: { defaultHost: '', hosts: [] },
    };
    expect(canDropFilesOnThread(live, hosts, true)).toBe(true);
    expect(canDropFilesOnThread(live, hosts, false)).toBe(false);
    expect(canDropFilesOnThread(failedCreate, hosts, true)).toBe(false);
    expect(
      canDropFilesOnThread(makeThread('unlinked', { host: 'unknown-host' }), hosts, true),
    ).toBe(false);
  });
});
