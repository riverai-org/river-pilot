// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { backend } from '../src/api';
import { saveAttachment } from '../src/attachments';
import { composerDraft, seedComposerDraft } from '../src/composerDrafts';
import { useFileDropZone, type FileDropTarget } from '../src/fileDrop';
import { DaemonCapabilities } from '../src/hooks';
import type { Availability } from '../src/model-availability';
import { createTranscriptCache, type TranscriptCache } from '../src/transcripts';
import { defaultConfig, type Attachment, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));
vi.mock('../src/attachments', () => ({ saveAttachment: vi.fn() }));

/**
 * A send held because no provider seemed to serve the thread's model is an
 * ordinary send with one more step: the message is built as any Send builds
 * it, every file it carries with it, the composer locked meanwhile, and the
 * thread's host is asked whether it serves the model just before it goes.
 */
const MODEL = 'hosted/held-model';
const unserved: Availability = {
  available: false,
  reason: `No provider here serves ${MODEL}.`,
  waiting: [],
  default: null,
};

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
/** Whether the host serves the model when asked next. */
let serves: boolean;
/** Each pending upload's landing, in the order the files were given. */
let lands: { resolve: (file: Attachment) => void; reject: (error: Error) => void }[];
/** Releases the host's answers about saved files, once given. */
let answerFiles: () => void;
const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;

const thread: Thread = {
  id: 'held-thread',
  title: 'Held',
  cwd: '/tmp',
  model: MODEL,
  effort: 'high',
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

/** Inserts `text` at the caret the way the browser's insertText edit does. */
function insertText(input: HTMLTextAreaElement, text: string) {
  const { selectionStart: start, selectionEnd: end, value } = input;
  const init = { bubbles: true, inputType: 'insertText', data: text };
  input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
  valueSetter.call(input, value.slice(0, start) + text + value.slice(end));
  input.setSelectionRange(start + text.length, start + text.length);
  input.dispatchEvent(new InputEvent('input', init));
}

function paste(input: HTMLTextAreaElement, files: File[]) {
  input.setSelectionRange(input.value.length, input.value.length);
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', { value: { files, types: ['Files'] } });
  input.dispatchEvent(event);
}

function drop(target: Element, files: File[]) {
  for (const type of ['dragenter', 'dragover', 'drop']) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'dataTransfer', {
      value: { files: type === 'drop' ? files : [], types: ['Files'], dropEffect: 'none' },
    });
    target.dispatchEvent(event);
  }
}

/** Lets the window work, a turn of its event loop at a time, until `condition` holds. */
async function until(condition: () => boolean) {
  for (let turn = 0; turn < 100 && !condition(); turn++)
    await act(() => new Promise((done) => setTimeout(done, 10)));
  expect(condition()).toBe(true);
}

const savedPath = (tag: string, extension = '.png') =>
  `/home/u/.local/share/river-pilot/attachments/${tag.padEnd(64, '0')}${extension}`;
const saved = (tag: string, name: string): Attachment => ({
  path: savedPath(tag),
  name,
  mediaType: 'image/png',
});
const message = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const notice = () => container.querySelector('.model-unavailable-notice');
const written = () => composerDraft(thread);
const sent = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'compose_send')
    .map(
      ([, args]) => (args as { message: { prompt: string; attachments: Attachment[] } }).message,
    );
const asked = () =>
  vi.mocked(backend).mock.calls.filter(([method]) => method === 'model_availability').length;

/** The conversation pane as App renders it: a drop zone around the thread. */
function Conversation({ transcripts }: { transcripts: TranscriptCache }) {
  const fileDrop = useRef<FileDropTarget | null>(null);
  const zone = useFileDropZone(fileDrop);
  return (
    <main className="conversation" {...zone}>
      <DaemonCapabilities value={['model_availability']}>
        <ThreadChat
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
            return () => (fileDrop.current = null);
          }}
        />
      </DaemonCapabilities>
    </main>
  );
}

beforeEach(async () => {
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
  // jsdom has no editing commands; this one edits the focused box like a browser.
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: (...[command, , text = '']: Parameters<Document['execCommand']>) => {
      const input = document.activeElement;
      if (command !== 'insertText' || !(input instanceof HTMLTextAreaElement)) return false;
      insertText(input, text);
      return true;
    },
  });
  serves = false;
  lands = [];
  const filesAnswered = new Promise<void>((resolve) => (answerFiles = resolve));
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'model_availability') return serves ? { available: true } : unserved;
    if (method === 'models') return { models: [], errors: [] };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  // The host holds the saved picture a pasted link names, and says so once let.
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'read_image' && command !== 'classify_path') return true;
    await filesAnswered;
    const { path } = args as { path: string };
    if (command === 'classify_path') return { path, kind: 'file' };
    return { url: 'data:image/png;base64,AQID' };
  });
  vi.mocked(saveAttachment).mockImplementation(
    () => new Promise((resolve, reject) => lands.push({ resolve, reject })),
  );
  seedComposerDraft(thread.id, { text: '', attachments: [] });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  await act(async () => root.render(<Conversation transcripts={transcripts} />));
  await until(() => !!container.querySelector('.model-button.unavailable'));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (document as Partial<Document>).execCommand;
  vi.mocked(saveAttachment).mockReset();
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke).mockImplementation(async () => true);
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

async function type(text: string) {
  const input = message();
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
  await act(async () => insertText(input, text));
}

async function pressSend() {
  await act(async () =>
    message().dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    ),
  );
}

/**
 * Presses Send while a file is still on its way, then checks the send runs
 * as any other: the notice up, the composer locked, nothing sent and the
 * host not yet asked; then lets the file arrive with `arrive`, the host
 * serving the model now, as after a sign-in there.
 */
async function sendHeldWhile(arrive: () => Promise<void>) {
  await pressSend();
  expect(notice()).not.toBeNull();
  expect(message().readOnly).toBe(true);
  expect(sent()).toEqual([]);
  const before = asked();
  await act(() => new Promise((done) => setTimeout(done, 30)));
  expect(asked()).toBe(before);
  serves = true;
  await arrive();
  await until(() => sent().length === 1);
}

it('sends a pasted picture with a held message once it has uploaded', async () => {
  await type('Why is this cut off?');
  await act(async () => paste(message(), [new File(['one'], 'pasted.png', { type: 'image/png' })]));
  await until(() => lands.length === 1);
  await sendHeldWhile(async () => {
    await act(async () => lands[0].resolve(saved('a1', 'pasted.png')));
  });
  // A picture waits unlinked as Image 1, and is linked by that name as it is sent.
  expect(sent()[0].prompt).toBe(`Why is this cut off?\n\n[Image 1](<${savedPath('a1')}>)`);
  expect(sent()[0].attachments.map((file) => file.path)).toEqual([savedPath('a1')]);
  await until(() => written().text === '');
  expect(written().attachments).toEqual([]);
  expect(notice()).toBeNull();
  expect(message().readOnly).toBe(false);
});

it('sends a dropped file with a held message once it has uploaded', async () => {
  await type('See the notes');
  await act(async () =>
    drop(container.querySelector('.transcript-scroll')!, [
      new File(['notes'], 'notes.txt', { type: 'text/plain' }),
    ]),
  );
  await until(() => lands.length === 1);
  await sendHeldWhile(async () => {
    await act(async () =>
      lands[0].resolve({
        path: savedPath('b1', '.txt'),
        name: 'notes.txt',
        mediaType: 'text/plain',
      }),
    );
  });
  expect(sent()[0].prompt).toContain(`[notes.txt](<${savedPath('b1', '.txt')}>)`);
  expect(sent()[0].attachments.map((file) => file.path)).toEqual([savedPath('b1', '.txt')]);
  await until(() => written().text === '');
});

it('sends a saved file a held message links once the host has found it', async () => {
  const shot = savedPath('c1');
  const text = `Compare [shot.png](<${shot}>)`;
  await type(text);
  await sendHeldWhile(async () => {
    await act(async () => answerFiles());
  });
  expect(sent()[0].prompt).toBe(text);
  expect(sent()[0].attachments.map((file) => file.path)).toEqual([shot]);
  await until(() => written().text === '');
  expect(fail).not.toHaveBeenCalled();
});

it('sends nothing and keeps everything when the host, asked afresh, still serves nothing', async () => {
  await type('Why is this cut off?');
  await act(async () => paste(message(), [new File(['one'], 'pasted.png', { type: 'image/png' })]));
  await until(() => lands.length === 1);
  await pressSend();
  const before = asked();
  await act(async () => lands[0].resolve(saved('d1', 'pasted.png')));
  await until(() => asked() > before);
  await until(() => !message().readOnly);
  expect(sent()).toEqual([]);
  expect(written().text).toBe('Why is this cut off?');
  expect(written().attachments.map((file) => file.path)).toEqual([savedPath('d1')]);
  expect(notice()?.textContent).toContain('isn’t served by any provider here');
  // A file added once the composer is free again stays for the next message.
  await act(async () => paste(message(), [new File(['two'], 'later.png', { type: 'image/png' })]));
  await until(() => lands.length === 2);
  await act(async () => lands[1].resolve(saved('d2', 'later.png')));
  await until(() => written().attachments.length === 2);
  expect(written().attachments.map((file) => file.name)).toEqual(['Image 1', 'Image 2']);
});
