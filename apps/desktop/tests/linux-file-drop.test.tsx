// @vitest-environment jsdom
import { act, useRef, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';

const listen = vi.hoisted(() =>
  vi.fn<(event: string, cb: (event: { payload: LinuxFileDrop }) => void) => Promise<() => void>>(
    async () => () => {},
  ),
);
const invoke = vi.hoisted(() => vi.fn<(...args: unknown[]) => Promise<unknown>>(async () => true));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/attachments', () => ({
  saveAttachment: vi.fn(async (file: File) => ({
    path: `/attachments/${file.name}`,
    name: file.name,
    mediaType: file.type,
  })),
}));

import { ThreadChat } from '../src/ThreadChat';
import { saveAttachment } from '../src/attachments';
import { composerDraft, flushDrafts, seedComposerDraft } from '../src/composerDrafts';
import { guardFileDrops } from '../src/dropGuard';
import {
  isDeferredFile,
  useFileDropZone,
  type AttachInput,
  type FileDropTarget,
} from '../src/fileDrop';
import {
  LINUX_FILE_DROP_EVENT,
  linuxFileDropReplayer,
  replayLinuxFileDrops,
  type LinuxFileDrop,
} from '../src/linuxFileDrop';
import { clearDebugErrors, debugErrors } from '../src/report';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Attachment, type Thread } from '../src/types';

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

function skippedPayload(): ArrayBuffer {
  return new Uint8Array([0]).buffer;
}

function makeThread(id: string): Thread {
  return {
    id,
    title: `Thread ${id}`,
    cwd: '/tmp',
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
}

function Pane({
  id,
  inert,
  onAttach,
}: {
  id: string;
  inert?: boolean;
  onAttach(files: AttachInput[]): void;
}) {
  const [dropping, setDropping] = useState(false);
  const target = useRef<FileDropTarget>({
    attach: onAttach,
    setDropping,
  });
  const zone = useFileDropZone(target);
  return (
    <section
      id={id}
      className={dropping ? 'pane drop-ready' : 'pane'}
      {...(inert ? { inert: true } : {})}
      {...zone}
    >
      <div id={`${id}-child`}>Transcript</div>
      <textarea id={`${id}-input`} />
    </section>
  );
}

/** Single conversation container like `App.tsx`: reused outer drop zone across thread switches. */
function SingleConversation({ thread, fail }: { thread: Thread; fail: (error: unknown) => void }) {
  const fileDrop = useRef<FileDropTarget | null>(null);
  const zone = useFileDropZone(fileDrop);
  const transcripts = useRef(
    createTranscriptCache(async (threadId) => ({ threadId, items: [], before: null })),
  ).current;
  return (
    <main className="conversation" {...zone}>
      <ThreadChat
        key={thread.id}
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => thread)}
        fail={fail}
        config={defaultConfig}
        openPalette={vi.fn()}
        fileDrop={(target) => {
          fileDrop.current = target;
          return () => {
            if (fileDrop.current === target) fileDrop.current = null;
          };
        }}
      />
    </main>
  );
}

function setupBrowserShims() {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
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
  const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  const inputValueSetter = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    'value',
  )!.set!;
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: (...[command, , text = '']: Parameters<Document['execCommand']>) => {
      const input = document.activeElement;
      if (
        command !== 'insertText' ||
        !(input instanceof HTMLTextAreaElement || input instanceof HTMLInputElement)
      )
        return false;
      const start = input.selectionStart ?? input.value.length;
      const end = input.selectionEnd ?? input.value.length;
      const value = input.value;
      const init = { bubbles: true, inputType: 'insertText', data: text };
      input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
      (input instanceof HTMLTextAreaElement ? valueSetter : inputValueSetter).call(
        input,
        value.slice(0, start) + text + value.slice(end),
      );
      input.setSelectionRange(start + text.length, start + text.length);
      input.dispatchEvent(new InputEvent('input', init));
      return true;
    },
  });
}

describe('Linux GTK3 file drag-and-drop bridge', () => {
  let container: HTMLDivElement | undefined;
  let root: Root | undefined;
  let unguard: (() => void) | undefined;

  afterEach(async () => {
    flushDrafts();
    unguard?.();
    unguard = undefined;
    if (root) {
      await act(async () => root!.unmount());
      root = undefined;
    }
    container?.remove();
    container = undefined;
    document.body.replaceChildren();
    listen.mockReset();
    listen.mockImplementation(async () => () => {});
    invoke.mockReset();
    invoke.mockImplementation(async () => true);
    vi.mocked(saveAttachment).mockClear();
    clearDebugErrors();
  });

  async function mountPanes(options?: { inertLeft?: boolean }) {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    unguard = guardFileDrops(window);
    const attached = { left: [] as File[], right: [] as File[] };
    const loadInto = (bucket: File[]) => (inputs: AttachInput[]) => {
      for (const item of inputs) {
        if (isDeferredFile(item)) {
          void item.load().then(
            (file) => {
              if (file) bucket.push(file);
            },
            () => {},
          );
        } else {
          bucket.push(item);
        }
      }
    };
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () =>
      root!.render(
        <div>
          <aside id="sidebar">Sidebar</aside>
          <Pane id="left" inert={options?.inertLeft} onAttach={loadInto(attached.left)} />
          <Pane id="right" onAttach={loadInto(attached.right)} />
        </div>,
      ),
    );
    return {
      attached,
      sidebar: document.getElementById('sidebar')!,
      left: document.getElementById('left')!,
      leftChild: document.getElementById('left-child')!,
      leftInput: document.getElementById('left-input')!,
      right: document.getElementById('right')!,
      rightChild: document.getElementById('right-child')!,
    };
  }

  it('highlights the hovered split pane, syncs acceptance, and attaches dropped files', async () => {
    const { attached, sidebar, left, leftChild, right, rightChild } = await mountPanes();
    const accepted: boolean[] = [];
    const discarded: string[] = [];
    const bytes = encodeFilePayload('image/png', new Uint8Array([137, 80, 78, 71]));
    const readFile = vi.fn(async () => bytes);
    let currentTarget: Element | null = sidebar;

    const replayer = linuxFileDropReplayer({
      at: () => currentTarget,
      pageWidth: () => 1000,
      readFile,
      discard: (token) => discarded.push(token),
      setAccepted: (value) => accepted.push(value),
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 50, y: 100, width: 1000 });
    });
    expect(accepted).toEqual([false]);
    expect(left.classList.contains('drop-ready')).toBe(false);

    // Move onto left pane
    currentTarget = leftChild;
    await act(async () => {
      replayer.handle({ phase: 'over', x: 300, y: 200, width: 1000 });
    });
    expect(accepted).toEqual([false, true]);
    expect(left.classList.contains('drop-ready')).toBe(true);
    expect(right.classList.contains('drop-ready')).toBe(false);

    // Move across into right pane: left clears, right lights up
    currentTarget = rightChild;
    await act(async () => {
      replayer.handle({ phase: 'over', x: 750, y: 200, width: 1000 });
    });
    expect(left.classList.contains('drop-ready')).toBe(false);
    expect(right.classList.contains('drop-ready')).toBe(true);

    // Drop on right pane
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 750,
        y: 200,
        width: 1000,
        token: 'tok-1',
        files: [{ name: 'shot.png', mediaType: 'image/png' }],
      });
    });
    await vi.waitFor(() => expect(attached.right).toHaveLength(1));
    expect(attached.left).toHaveLength(0);
    expect(attached.right[0].name).toBe('shot.png');
    expect(attached.right[0].type).toBe('image/png');
    expect(new Uint8Array(await attached.right[0].arrayBuffer())).toEqual(
      new Uint8Array([137, 80, 78, 71]),
    );
    expect(readFile).toHaveBeenCalledWith('tok-1', 0);
    expect(discarded).toEqual(['tok-1']);
    expect(right.classList.contains('drop-ready')).toBe(false);
  });

  it('snapshots the recipient thread on drop so switching threads mid-read never attaches to thread B', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-a');
    const threadB = makeThread('thread-b');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    seedComposerDraft(threadB.id, { text: '', attachments: [] });
    const fail = vi.fn();

    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    let resolveRead!: (bytes: ArrayBuffer) => void;
    const discarded: string[] = [];
    const replayer = linuxFileDropReplayer({
      at: () => container!.querySelector('.transcript-scroll'),
      pageWidth: () => 1000,
      readFile: () => new Promise<ArrayBuffer>((resolve) => (resolveRead = resolve)),
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    // Drop private-a.txt on thread A while readFile is held.
    await act(async () => {
      replayer.handle({ phase: 'enter', x: 400, y: 200, width: 1000 });
      replayer.handle({
        phase: 'drop',
        x: 400,
        y: 200,
        width: 1000,
        token: 'tok-a',
        files: [{ name: 'private-a.txt', mediaType: 'text/plain' }],
      });
    });

    // Switch the reused conversation container from thread A to thread B before bytes arrive.
    await act(async () => root!.render(<SingleConversation thread={threadB} fail={fail} />));

    // Resolve the deferred read and wait for the attachment to land.
    await act(async () => {
      resolveRead(encodeFilePayload('text/plain', new TextEncoder().encode('secret for A')));
    });
    await vi.waitFor(() => expect(composerDraft(threadA).attachments).toHaveLength(1));

    expect(composerDraft(threadA).attachments[0].name).toBe('private-a.txt');
    expect(composerDraft(threadB).attachments).toHaveLength(0);
    expect(composerDraft(threadB).text).toBe('');
    expect(discarded).toEqual(['tok-a']);
    expect(fail).not.toHaveBeenCalled();
  });

  it('tracks accepted deferred files immediately so Send waits for held reads before submitting', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-send');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    const fail = vi.fn();

    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    let resolveRead!: (bytes: ArrayBuffer) => void;
    const discarded: string[] = [];
    const replayer = linuxFileDropReplayer({
      at: () => container!.querySelector('.transcript-scroll'),
      pageWidth: () => 1000,
      readFile: () => new Promise<ArrayBuffer>((resolve) => (resolveRead = resolve)),
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 400, y: 200, width: 1000 });
      replayer.handle({
        phase: 'drop',
        x: 400,
        y: 200,
        width: 1000,
        token: 'tok-send',
        files: [{ name: 'delayed.txt', mediaType: 'text/plain' }],
      });
    });

    // Pending feedback shows immediately before bytes finish loading.
    await vi.waitFor(() =>
      expect(container!.querySelector('.composer .tray > li[aria-busy="true"]')).not.toBeNull(),
    );

    const sent = () =>
      invoke.mock.calls
        .filter(([command]) => command === 'compose_send')
        .map(
          ([, args]) =>
            (args as { message: { prompt: string; attachments: Attachment[] } }).message,
        );

    // Click Send while readFile is still held: submission must wait.
    const sendButton = container!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
    await act(async () => {
      sendButton.click();
    });
    await act(async () => {
      await new Promise((done) => setTimeout(done, 25));
    });
    expect(sent()).toHaveLength(0);

    // Release the file read: Send completes with the dropped file attached.
    await act(async () => {
      resolveRead(encodeFilePayload('text/plain', new TextEncoder().encode('hello')));
    });
    await vi.waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0].attachments.map((file) => file.name)).toEqual(['delayed.txt']);
    expect(sent()[0].prompt).toContain('/attachments/delayed.txt');
    expect(discarded).toEqual(['tok-send']);
    expect(fail).not.toHaveBeenCalled();
  });

  it('scales webview pixels to CSS pixels by page width', async () => {
    const { leftChild } = await mountPanes();
    const seen: [number, number][] = [];
    const replayer = linuxFileDropReplayer({
      at: (x, y) => {
        seen.push([x, y]);
        return leftChild;
      },
      pageWidth: () => 800,
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 500, y: 200, width: 1000 });
    });
    expect(seen).toEqual([[400, 160]]);
  });

  it('refuses drops outside drop zones or over inert covered chat without reading bytes', async () => {
    const { attached, sidebar, leftChild } = await mountPanes({ inertLeft: true });
    const readFile = vi.fn();
    const discarded: string[] = [];
    let currentTarget: Element | null = sidebar;

    const replayer = linuxFileDropReplayer({
      at: () => currentTarget,
      pageWidth: () => 1000,
      readFile,
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 40,
        y: 40,
        width: 1000,
        token: 'tok-sidebar',
        files: [{ name: 'a.txt', mediaType: 'text/plain' }],
      });
    });
    expect(readFile).not.toHaveBeenCalled();
    expect(discarded).toEqual(['tok-sidebar']);

    currentTarget = leftChild;
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 300,
        y: 200,
        width: 1000,
        token: 'tok-inert',
        files: [{ name: 'b.txt', mediaType: 'text/plain' }],
      });
    });
    expect(readFile).not.toHaveBeenCalled();
    expect(discarded).toEqual(['tok-sidebar', 'tok-inert']);
    expect(attached.left).toHaveLength(0);
  });

  it('clears drop-ready on leave even when the hovered child element is removed mid-drag', async () => {
    const { left, leftChild } = await mountPanes();
    const replayer = linuxFileDropReplayer({
      at: () => leftChild,
      pageWidth: () => 1000,
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 300, y: 200, width: 1000 });
    });
    expect(left.classList.contains('drop-ready')).toBe(true);

    leftChild.remove();
    await act(async () => {
      replayer.handle({ phase: 'leave' });
    });
    expect(left.classList.contains('drop-ready')).toBe(false);
  });

  it('coordinates native WebKitGTK dragover/drop only during local file drags', async () => {
    const { sidebar, leftChild, leftInput } = await mountPanes();
    let clock = 1000;
    let currentTarget: Element | null = leftChild;
    const replayer = linuxFileDropReplayer({
      at: () => currentTarget,
      pageWidth: () => 1000,
      readFile: async () => encodeFilePayload('text/plain', new Uint8Array([1])),
      discard: () => {},
      setAccepted: () => {},
      now: () => clock,
    });
    window.addEventListener('dragover', replayer.onNativeDragOver, true);
    window.addEventListener('drop', replayer.onNativeDrop, true);
    try {
      const dispatchNative = (type: string, target: Element, types = ['text/uri-list']) => {
        const event = new Event(type, { bubbles: true, cancelable: true });
        Object.defineProperty(event, 'dataTransfer', {
          value: { files: [], types, dropEffect: 'none' },
          configurable: true,
        });
        target.dispatchEvent(event);
        return event as Event & { dataTransfer: { dropEffect: string } };
      };

      // Inactive: dragging a web link into a textarea stays untouched.
      expect(dispatchNative('dragover', leftInput).defaultPrevented).toBe(false);
      expect(dispatchNative('drop', leftInput).defaultPrevented).toBe(false);

      // Active over chat: native dragover advertises 'copy' so GTK/Wayland allows the drop.
      await act(async () => {
        replayer.handle({ phase: 'enter', x: 300, y: 200, width: 1000 });
      });
      const overChat = dispatchNative('dragover', leftChild);
      expect(overChat.defaultPrevented).toBe(true);
      expect(overChat.dataTransfer.dropEffect).toBe('copy');

      // Active over sidebar: native dragover refuses with 'none'.
      currentTarget = sidebar;
      await act(async () => {
        replayer.handle({ phase: 'over', x: 50, y: 200, width: 1000 });
      });
      const overSidebar = dispatchNative('dragover', sidebar);
      expect(overSidebar.defaultPrevented).toBe(true);
      expect(overSidebar.dataTransfer.dropEffect).toBe('none');

      // Drop on chat suppresses WebKitGTK's trailing empty native drop on textarea.
      currentTarget = leftInput;
      await act(async () => {
        replayer.handle({
          phase: 'drop',
          x: 300,
          y: 250,
          width: 1000,
          token: 'tok-2',
          files: [{ name: 'note.txt', mediaType: 'text/plain' }],
        });
      });
      expect(dispatchNative('drop', leftInput).defaultPrevented).toBe(true);

      // Once the brief suppression window passes, link drops into textarea work again.
      clock += 300;
      expect(dispatchNative('drop', leftInput).defaultPrevented).toBe(false);
    } finally {
      window.removeEventListener('dragover', replayer.onNativeDragOver, true);
      window.removeEventListener('drop', replayer.onNativeDrop, true);
    }
  });

  it('reports read errors, still attaches other files, and clears pending state if all fail', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-err');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    const fail = vi.fn();

    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    const discarded: string[] = [];
    const replayer = linuxFileDropReplayer({
      at: () => container!.querySelector('.transcript-scroll'),
      pageWidth: () => 1000,
      readFile: async (token, index) => {
        if (token === 'tok-partial' && index === 0) throw new Error('Attachment exceeds 20 MiB');
        if (token === 'tok-fail') throw new Error('Permission denied');
        return encodeFilePayload('text/plain', new Uint8Array([42]));
      },
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 300, y: 200, width: 1000 });
      replayer.handle({
        phase: 'drop',
        x: 300,
        y: 200,
        width: 1000,
        token: 'tok-partial',
        files: [
          { name: 'huge.bin', mediaType: 'application/octet-stream' },
          { name: 'ok.txt', mediaType: 'text/plain' },
        ],
      });
    });
    await vi.waitFor(() => expect(composerDraft(threadA).attachments).toHaveLength(1));
    expect(composerDraft(threadA).attachments[0].name).toBe('ok.txt');
    expect(fail).toHaveBeenCalledTimes(1);
    expect(discarded).toEqual(['tok-partial']);

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 300, y: 200, width: 1000 });
    });
    expect(container!.querySelector('.composer.drop-ready')).not.toBeNull();
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        x: 300,
        y: 200,
        width: 1000,
        token: 'tok-fail',
        files: [{ name: 'secret.txt', mediaType: 'text/plain' }],
      });
    });
    await vi.waitFor(() => expect(fail).toHaveBeenCalledTimes(2));
    expect(container!.querySelector('.composer.drop-ready')).toBeNull();
    expect(container!.querySelector('.composer .tray > li[aria-busy="true"]')).toBeNull();
    expect(discarded).toEqual(['tok-partial', 'tok-fail']);
  });

  it('captures recipient and blocks Send during lazy URI retrieval across thread switches and cancellation', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-lazy-a');
    const threadB = makeThread('thread-lazy-b');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    seedComposerDraft(threadB.id, { text: 'please check', attachments: [] });
    const fail = vi.fn();

    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    const discarded: string[] = [];
    const replayer = linuxFileDropReplayer({
      at: () => container!.querySelector('.transcript-scroll'),
      pageWidth: () => 1000,
      readFile: async () =>
        encodeFilePayload('text/plain', new TextEncoder().encode('lazy payload')),
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    // 1. Release over thread A starts lazy URI retrieval; switch to B BEFORE URIs arrive.
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'lazy-1', x: 400, y: 200, width: 1000 });
    });
    await act(async () => root!.render(<SingleConversation thread={threadB} fail={fail} />));
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        dropId: 'lazy-1',
        x: 400,
        y: 200,
        width: 1000,
        token: 'tok-lazy-1',
        files: [{ name: 'lazy-a.txt', mediaType: 'text/plain' }],
      });
    });
    await vi.waitFor(() => expect(composerDraft(threadA).attachments).toHaveLength(1));
    expect(composerDraft(threadA).attachments[0].name).toBe('lazy-a.txt');
    expect(composerDraft(threadB).attachments).toHaveLength(0);
    expect(discarded).toEqual(['tok-lazy-1']);

    // 2. Press Send on thread B while a lazy URI drop is still awaiting URI retrieval.
    const sent = () =>
      invoke.mock.calls
        .filter(([command]) => command === 'compose_send')
        .map(
          ([, args]) =>
            (args as { message: { prompt: string; attachments: Attachment[] } }).message,
        );
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'lazy-2', x: 400, y: 200, width: 1000 });
    });
    const sendButton = container!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
    await act(async () => {
      sendButton.click();
    });
    await act(async () => {
      await new Promise((done) => setTimeout(done, 25));
    });
    expect(sent()).toHaveLength(0);

    // Deliver the URI list: Send waits for bytes/upload and submits with the file attached.
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        dropId: 'lazy-2',
        x: 400,
        y: 200,
        width: 1000,
        token: 'tok-lazy-2',
        files: [{ name: 'lazy-b.txt', mediaType: 'text/plain' }],
      });
    });
    await vi.waitFor(() => expect(sent()).toHaveLength(1));
    expect(sent()[0].attachments.map((file) => file.name)).toEqual(['lazy-b.txt']);
    expect(discarded).toEqual(['tok-lazy-1', 'tok-lazy-2']);

    // 3. A lazy drop started while Send A is in flight gates Send B once Send A finishes.
    let finishSendA!: () => void;
    let heldFirstSend = false;
    invoke.mockImplementation(async (command, args) => {
      if (command === 'compose_send' && !heldFirstSend) {
        heldFirstSend = true;
        await new Promise<void>((resolve) => {
          finishSendA = resolve;
        });
        return { ok: true, args };
      }
      return true;
    });
    const input = container!.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
    const setMessage = (text: string) => {
      input.focus();
      input.setSelectionRange(0, input.value.length);
      document.execCommand('insertText', false, text);
    };
    await act(async () => {
      setMessage('message A');
    });
    const beforeCount = sent().length;
    await act(async () => {
      sendButton.click();
    });
    await vi.waitFor(() => expect(sent()).toHaveLength(beforeCount + 1));

    // Start lazy drop while Send A is held.
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'lazy-after-a', x: 400, y: 200, width: 1000 });
    });
    // Complete Send A; composer unlocks for message B.
    await act(async () => {
      finishSendA();
    });
    await vi.waitFor(() => expect(input.readOnly).toBe(false));

    // Type message B and press Send before lazy URIs arrive: Send B must wait!
    await act(async () => {
      setMessage('message B');
    });
    await act(async () => {
      sendButton.click();
    });
    await act(async () => {
      await new Promise((done) => setTimeout(done, 25));
    });
    expect(sent()).toHaveLength(beforeCount + 1);

    // Deliver the URIs: Send B now submits with its dropped attachment.
    await act(async () => {
      replayer.handle({
        phase: 'drop',
        dropId: 'lazy-after-a',
        x: 400,
        y: 200,
        width: 1000,
        token: 'tok-lazy-after-a',
        files: [{ name: 'for-b.txt', mediaType: 'text/plain' }],
      });
    });
    await vi.waitFor(() => expect(sent()).toHaveLength(beforeCount + 2));
    expect(
      sent()
        .at(-1)!
        .attachments.map((file) => file.name),
    ).toEqual(['for-b.txt']);
    expect(discarded).toEqual(['tok-lazy-1', 'tok-lazy-2', 'tok-lazy-after-a']);

    // 4. A lazy drop cancelled by the host unblocks Send cleanly.
    await act(async () => {
      replayer.handle({ phase: 'drop_start', dropId: 'lazy-3', x: 400, y: 200, width: 1000 });
      replayer.handle({ phase: 'drop_cancel', dropId: 'lazy-3' });
    });
    expect(fail).not.toHaveBeenCalled();
  });

  it('inserts delayed non-file URLs into text fields (including while Send waits) and accepts tentative drags over outside inputs', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-url');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    const fail = vi.fn();

    container = document.createElement('div');
    const outsideInput = document.createElement('input');
    outsideInput.type = 'text';
    outsideInput.id = 'outside-search';
    document.body.append(outsideInput, container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    const input = container!.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
    const transcript = container!.querySelector('.transcript-scroll')!;
    const sendButton = container!.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
    const accepted: boolean[] = [];
    let currentTarget: Element = outsideInput;
    const replayer = linuxFileDropReplayer({
      at: () => currentTarget,
      pageWidth: () => 1000,
      setAccepted: (value) => accepted.push(value),
    });

    window.addEventListener('dragover', replayer.onNativeDragOver, true);
    try {
      // 1. Tentative URI drag over an editable input outside any chat drop zone
      // advertises copy so a lazy HTTPS link drop reaches drop_start; confirming
      // it as local files (tentative: false) flips acceptance to false.
      await act(async () => {
        replayer.handle({ phase: 'enter', x: 100, y: 40, width: 1000, tentative: true });
      });
      expect(accepted).toEqual([true]);
      const nativeTentative = new Event('dragover', { bubbles: true, cancelable: true });
      Object.defineProperty(nativeTentative, 'dataTransfer', {
        value: { files: [], types: ['text/uri-list'], dropEffect: 'none' },
        configurable: true,
      });
      outsideInput.dispatchEvent(nativeTentative);
      expect(
        (nativeTentative as Event & { dataTransfer: { dropEffect: string } }).dataTransfer
          .dropEffect,
      ).toBe('copy');

      await act(async () => {
        replayer.handle({ phase: 'over', x: 100, y: 40, width: 1000, tentative: false });
      });
      expect(accepted).toEqual([true, false]);

      // Dropping a delayed URL onto the outside input inserts it there.
      await act(async () => {
        replayer.handle({ phase: 'drop_start', dropId: 'url-out', x: 100, y: 40, width: 1000 });
        replayer.handle({
          phase: 'drop_cancel',
          dropId: 'url-out',
          fallbackUris: ['https://example.com/search'],
        });
      });
      expect(outsideInput.value).toBe('https://example.com/search');

      // 2. Delayed HTTPS link dropped onto the composer textarea while idle inserts as text.
      currentTarget = input;
      await act(async () => {
        replayer.handle({ phase: 'drop_start', dropId: 'url-1', x: 400, y: 500, width: 1000 });
        replayer.handle({
          phase: 'drop_cancel',
          dropId: 'url-1',
          fallbackUris: ['https://example.com/docs'],
        });
      });
      await vi.waitFor(() => expect(input.value).toContain('https://example.com/docs'));
      expect(composerDraft(threadA).attachments).toHaveLength(0);

      // 3. Delayed HTTPS link dropped onto the composer textarea, then Send pressed
      // BEFORE URI retrieval finishes (locking the textarea readOnly): the link
      // must be committed to the draft before Send submits.
      const sent = () =>
        invoke.mock.calls
          .filter(([command]) => command === 'compose_send')
          .map(
            ([, args]) =>
              (args as { message: { prompt: string; attachments: Attachment[] } }).message,
          );
      await act(async () => {
        replayer.handle({ phase: 'drop_start', dropId: 'url-send', x: 400, y: 500, width: 1000 });
      });
      await act(async () => {
        sendButton.click();
      });
      await vi.waitFor(() => expect(input.readOnly).toBe(true));
      expect(sent()).toHaveLength(0);

      await act(async () => {
        replayer.handle({
          phase: 'drop_cancel',
          dropId: 'url-send',
          fallbackUris: ['https://example.com/sent'],
        });
      });
      await vi.waitFor(() => expect(sent()).toHaveLength(1));
      expect(sent()[0].prompt).toContain('https://example.com/docs');
      expect(sent()[0].prompt).toContain('https://example.com/sent');

      // 4. Delayed HTTPS link dropped onto a non-composer editable field inside
      // the conversation drop zone (like ChatFind) inserts into that field,
      // leaving the composer and thread draft untouched.
      const findInput = document.createElement('input');
      findInput.type = 'search';
      findInput.setAttribute('aria-label', 'Find in thread');
      container!.querySelector('main.conversation')!.append(findInput);
      const draftBeforeFind = composerDraft(threadA).text;
      currentTarget = findInput;
      await act(async () => {
        replayer.handle({ phase: 'drop_start', dropId: 'url-find', x: 400, y: 80, width: 1000 });
        replayer.handle({
          phase: 'drop_cancel',
          dropId: 'url-find',
          fallbackUris: ['https://example.com/find-query'],
        });
      });
      await vi.waitFor(() => expect(findInput.value).toBe('https://example.com/find-query'));
      expect(composerDraft(threadA).text).toBe(draftBeforeFind);
      expect(composerDraft(threadA).attachments).toHaveLength(0);
      findInput.remove();

      // 5. Delayed HTTPS link dropped onto the transcript (not a text field) is ignored.
      currentTarget = transcript;
      await act(async () => {
        replayer.handle({ phase: 'drop_start', dropId: 'url-2', x: 400, y: 200, width: 1000 });
        replayer.handle({
          phase: 'drop_cancel',
          dropId: 'url-2',
          fallbackUris: ['https://example.com/other'],
        });
      });
      expect(composerDraft(threadA).text).not.toContain('https://example.com/other');
      expect(fail).not.toHaveBeenCalled();
    } finally {
      window.removeEventListener('dragover', replayer.onNativeDragOver, true);
      outsideInput.remove();
    }
  });

  it('skips dropped directories without error and shows pending preview for sniffed extensionless images', async () => {
    setupBrowserShims();
    unguard = guardFileDrops(window);
    const threadA = makeThread('thread-skip');
    seedComposerDraft(threadA.id, { text: '', attachments: [] });
    const fail = vi.fn();

    let releaseUpload!: (saved: Attachment) => void;
    vi.mocked(saveAttachment).mockImplementationOnce(
      () => new Promise<Attachment>((resolve) => (releaseUpload = resolve)),
    );

    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () => root!.render(<SingleConversation thread={threadA} fail={fail} />));

    const discarded: string[] = [];
    const replayer = linuxFileDropReplayer({
      at: () => container!.querySelector('.transcript-scroll'),
      pageWidth: () => 1000,
      readFile: async (_token, index) =>
        index === 0
          ? skippedPayload()
          : encodeFilePayload('image/gif', new TextEncoder().encode('GIF89a')),
      discard: (token) => discarded.push(token),
      setAccepted: () => {},
    });

    await act(async () => {
      replayer.handle({ phase: 'enter', x: 300, y: 200, width: 1000 });
      replayer.handle({
        phase: 'drop',
        x: 300,
        y: 200,
        width: 1000,
        token: 'tok-mix',
        files: [
          { name: 'folder', mediaType: 'application/octet-stream' },
          { name: 'extensionless', mediaType: 'application/octet-stream' },
        ],
      });
    });

    // While saveAttachment is still held, the extensionless image's pending tile
    // updates to image/gif and renders its data: preview thumbnail.
    await vi.waitFor(() => {
      const img = container!.querySelector<HTMLImageElement>(
        '.composer .tray > li[aria-busy="true"] img[alt="extensionless"]',
      );
      expect(img).not.toBeNull();
      expect(img!.src.startsWith('data:image/gif;base64,')).toBe(true);
    });

    await act(async () => {
      releaseUpload({
        path: '/attachments/extensionless',
        name: 'extensionless',
        mediaType: 'image/gif',
      });
    });

    await vi.waitFor(() => expect(composerDraft(threadA).attachments).toHaveLength(1));
    expect(composerDraft(threadA).attachments[0]).toEqual({
      path: '/attachments/extensionless',
      name: 'extensionless',
      mediaType: 'image/gif',
    });
    expect(fail).not.toHaveBeenCalled();
    expect(discarded).toEqual(['tok-mix']);
  });

  it('listens for host events until stopped, including early cleanup and listener errors', async () => {
    let registered!: (unlisten: () => void) => void;
    listen.mockReturnValue(new Promise((resolve) => (registered = resolve)));
    const stop = replayLinuxFileDrops();
    stop();
    await vi.waitFor(() =>
      expect(listen).toHaveBeenCalledWith(LINUX_FILE_DROP_EVENT, expect.any(Function)),
    );
    const unlisten = vi.fn();
    registered(unlisten);
    await vi.waitFor(() => expect(unlisten).toHaveBeenCalledOnce());

    listen.mockRejectedValue(new Error('event listener failed'));
    const stopFailed = replayLinuxFileDrops();
    await vi.waitFor(() => expect(debugErrors().at(-1)).toContain('event listener failed'));
    stopFailed();
  });

  it('ignores host events arriving after cleanup', async () => {
    let handler!: (event: { payload: LinuxFileDrop }) => void;
    listen.mockImplementation(async (_name, cb) => {
      handler = cb;
      return () => {};
    });
    const stop = replayLinuxFileDrops();
    await vi.waitFor(() => expect(handler).toBeTypeOf('function'));
    stop();
    handler({ payload: { phase: 'leave' } });
    expect(invoke).not.toHaveBeenCalled();
  });
});
