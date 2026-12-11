// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { localPreview } from '../src/attachmentPreviews';
import { saveAttachment } from '../src/attachments';
import { beginUpload, settleUpload } from '../src/attachmentReferences';
import { findLinkedFile } from '../src/linkedFiles';
import { composerDraft, flushDrafts, seedComposerDraft } from '../src/composerDrafts';
import { imageFile } from '../src/imageExport';
import { guardFileDrops } from '../src/dropGuard';
import { useFileDropZone, type FileDropTarget } from '../src/fileDrop';
import { createTranscriptCache, type TranscriptCache } from '../src/transcripts';
import { clearWorkspaceFilesCache } from '../src/workspaceFiles';
import { chipText } from '../src/threadMentions';
import { defaultConfig, type Attachment, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', async () => ({
  isLinkError: (await import('../src/linkError')).isLinkError,
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/linkedFiles', async (actual) => {
  const linked = await actual<typeof import('../src/linkedFiles')>();
  return { ...linked, findLinkedFile: vi.fn(linked.findLinkedFile) };
});
vi.mock('../src/attachments', () => ({
  saveAttachment: vi.fn(async (file: File) => ({
    path: `/attachments/${file.name}`,
    name: file.name,
    mediaType: file.type,
  })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;

/** Inserts `text` at the caret the way the browser's insertText edit does. */
function insertText(input: HTMLTextAreaElement, text: string) {
  const { selectionStart: start, selectionEnd: end, value } = input;
  const init = { bubbles: true, inputType: 'insertText', data: text };
  input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
  valueSetter.call(input, value.slice(0, start) + text + value.slice(end));
  input.setSelectionRange(start + text.length, start + text.length);
  input.dispatchEvent(new InputEvent('input', init));
}

const thread: Thread = {
  id: 'thread',
  title: 'Thread',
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
  // Each test starts from an empty message box.
  seedComposerDraft(thread.id, { text: '', attachments: [] });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await act(async () => root.render(<Conversation transcripts={transcripts} />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (document as Partial<Document>).execCommand;
  // Back to the mocks' own implementations, for tests that held uploads or sends.
  vi.mocked(saveAttachment).mockReset();
  vi.mocked(invoke).mockReset();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
  clearWorkspaceFilesCache();
});

let transcripts: TranscriptCache;

/** The conversation pane as App renders it: a drop zone around the thread. */
function Conversation({ transcripts }: { transcripts: TranscriptCache }) {
  const fileDrop = useRef<FileDropTarget | null>(null);
  const zone = useFileDropZone(fileDrop);
  return (
    <main className="conversation" {...zone}>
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
    </main>
  );
}

/** Lets the window work, a turn of its event loop at a time, until `condition` holds. */
async function until(condition: () => boolean) {
  for (let turn = 0; turn < 100 && !condition(); turn++)
    await act(() => new Promise((done) => setTimeout(done, 10)));
  expect(condition()).toBe(true);
}

function drag(type: string, target: Element, files: File[] = [], types = ['Files']) {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'dataTransfer', { value: { files, types, dropEffect: 'none' } });
  target.dispatchEvent(event);
  return event as Event & { dataTransfer: { dropEffect: string } };
}

it('accepts files dropped anywhere in the thread and highlights the composer meanwhile', async () => {
  const transcript = container.querySelector('.transcript-scroll')!;
  const composer = container.querySelector('.composer')!;
  await act(async () => drag('dragenter', transcript));
  expect(composer.classList.contains('drop-ready')).toBe(true);
  const over = drag('dragover', transcript);
  expect(over.defaultPrevented).toBe(true);
  expect(over.dataTransfer.dropEffect).toBe('copy');

  const files = [
    new File(['image'], 'screen.png', { type: 'image/png' }),
    new File(['notes'], 'notes.txt', { type: 'text/plain' }),
  ];
  let drop!: Event;
  await act(async () => {
    drop = drag('drop', transcript, files);
  });
  expect(drop.defaultPrevented).toBe(true);
  expect(composer.classList.contains('drop-ready')).toBe(false);
  expect(vi.mocked(saveAttachment).mock.calls.map(([file]) => file.name)).toEqual([
    'screen.png',
    'notes.txt',
  ]);
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  // A picture is named for the message to mention, and writes nothing into the text.
  expect(composer.querySelector('img[alt="Image 1"]')?.getAttribute('src')).toBe(
    `data:image/png;base64,${btoa('image')}`,
  );
  expect(composer.querySelector('.attachment-label')?.textContent).toBe('Image 1');
  expect(composer.querySelector('.attachment-file')?.textContent).toContain('notes.txt');
  expect(message().value).not.toContain('screen.png');
  await act(async () => flushDrafts(thread.id));
  expect(invoke).toHaveBeenCalledWith('compose_save_draft', {
    draft: expect.objectContaining({
      attachments: [
        expect.objectContaining({ name: 'Image 1' }),
        expect.objectContaining({ name: 'notes.txt' }),
      ],
    }),
  });
  expect(fail).not.toHaveBeenCalled();
});

it('shows a dropped picture from the file in hand, before and after the host has it', async () => {
  let land!: (attachment: Attachment) => void;
  vi.mocked(saveAttachment).mockImplementationOnce(
    () => new Promise((resolve) => (land = resolve)),
  );
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['image'], 'shot.png', { type: 'image/png' }),
    ]);
  });
  // The tile is there at once; the picture fills it once the file is read.
  const uploading = composer.querySelector('.tray li[aria-busy="true"]')!;
  expect(uploading.getAttribute('aria-label')).toBe('Uploading shot.png');
  const preview = `data:image/png;base64,${btoa('image')}`;
  await until(() => uploading.querySelector('img')?.getAttribute('src') === preview);

  await act(async () =>
    land({ path: '/attachments/shot.png', name: 'shot.png', mediaType: 'image/png' }),
  );
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  const thumbnail = composer.querySelector('.image-preview-attachment img')!;
  expect(thumbnail.getAttribute('src')).toBe(preview);
  // Nothing was read back from the host to show it, and Copy and Save have its bytes.
  expect(vi.mocked(invoke).mock.calls.some(([command]) => command === 'read_image')).toBe(false);
  const file = await imageFile(preview);
  expect([file.type, new TextDecoder().decode(file.bytes)]).toEqual(['image/png', 'image']);

  await act(async () =>
    composer.querySelector<HTMLElement>('[aria-label="Remove attachment Image 1"]')!.click(),
  );
  expect(composer.querySelector('img[alt="Image 1"]')).toBeNull();
  expect(localPreview('/attachments/shot.png')).toBeUndefined();
  expect(fail).not.toHaveBeenCalled();
});

it('lands files in the order they were given, however their uploads finish or fail', async () => {
  let landFirst!: (attachment: Attachment) => void;
  vi.mocked(saveAttachment)
    .mockImplementationOnce(() => new Promise((resolve) => (landFirst = resolve)))
    .mockRejectedValueOnce(new Error('Attachment exceeds 20 MiB'));
  const composer = container.querySelector('.composer')!;
  const shown = () =>
    [
      ...composer.querySelectorAll('.tray > li:not([aria-busy]) :is(img, .attachment-file-name)'),
    ].map((element) => element.getAttribute('alt') ?? element.textContent);
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['image'], 'first.png', { type: 'image/png' }),
      new File(['huge'], 'second.bin', { type: 'application/octet-stream' }),
      new File(['notes'], 'third.txt', { type: 'text/plain' }),
    ]);
  });
  // The second failed and the third is saved, but the third waits for the first.
  await until(() => composer.querySelectorAll('.tray > li[aria-busy="true"]').length === 2);
  expect(shown()).not.toContain('third.txt');
  await act(async () =>
    landFirst({ path: '/attachments/first.png', name: 'first.png', mediaType: 'image/png' }),
  );
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  expect(shown().slice(-2)).toEqual(['Image 1', 'third.txt']);
  expect(shown()).not.toContain('second.bin');
  expect(fail).toHaveBeenCalledOnce();
});

it('lands a picture it could not read here, reporting the read, for the host to show', async () => {
  vi.spyOn(FileReader.prototype, 'readAsDataURL').mockImplementationOnce(function (
    this: FileReader,
  ) {
    this.dispatchEvent(new Event('error'));
  });
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['image'], 'unread.png', { type: 'image/png' }),
    ]);
  });
  await until(() => !!composer.querySelector('[aria-label="Remove attachment Image 1"]'));
  expect(localPreview('/attachments/unread.png')).toBeUndefined();
  expect(fail).toHaveBeenCalledOnce();
  expect(String(fail.mock.calls[0][0])).toMatch(/Reading the picture failed/);
});

it('clears the highlight when the drag leaves and ignores drags without files', async () => {
  const transcript = container.querySelector('.transcript-scroll')!;
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('dragenter', transcript);
    drag('dragenter', composer);
    drag('dragleave', transcript);
  });
  expect(composer.classList.contains('drop-ready')).toBe(true);
  await act(async () => drag('dragleave', composer));
  expect(composer.classList.contains('drop-ready')).toBe(false);

  await act(async () => drag('dragenter', transcript, [], ['text/plain']));
  expect(composer.classList.contains('drop-ready')).toBe(false);
  expect(drag('dragover', transcript, [], ['text/plain']).defaultPrevented).toBe(false);
});

it('refuses file drops outside a drop target instead of letting the window navigate', () => {
  const release = guardFileDrops(window);
  try {
    const outside = document.createElement('div');
    document.body.append(outside);
    const over = drag('dragover', outside);
    expect(over.defaultPrevented).toBe(true);
    expect(over.dataTransfer.dropEffect).toBe('none');
    expect(drag('drop', outside, [new File(['x'], 'x.png')]).defaultPrevented).toBe(true);
    expect(drag('dragover', outside, [], ['text/plain']).defaultPrevented).toBe(false);

    const inside = drag('dragover', container.querySelector('.transcript-scroll')!);
    expect(inside.dataTransfer.dropEffect).toBe('copy');
    outside.remove();
  } finally {
    release();
  }
});

it('clears the drop outline when a nested target consumes the drop', async () => {
  const setDropping = vi.fn();
  const attach = vi.fn();
  function Zone() {
    const target = useRef<FileDropTarget | null>({ attach, setDropping });
    const zone = useFileDropZone(target);
    return (
      <section className="zone" {...zone}>
        <div
          className="nested"
          onDrop={(event) => {
            event.preventDefault();
            event.stopPropagation();
          }}
        />
      </section>
    );
  }
  await act(async () => root.render(<Zone />));
  const nested = container.querySelector('.nested')!;
  await act(async () => drag('dragenter', nested));
  expect(setDropping).toHaveBeenLastCalledWith(true);
  await act(async () => drag('drop', nested, [new File(['x'], 'x.png')]));
  expect(setDropping).toHaveBeenLastCalledWith(false);
  expect(attach).not.toHaveBeenCalled();
  await act(async () => drag('dragenter', nested));
  await act(async () => drag('dragleave', nested));
  expect(setDropping).toHaveBeenLastCalledWith(false);
});

it('refuses links dropped outside text fields but lets text fields take them', () => {
  const release = guardFileDrops(window);
  try {
    const outside = document.createElement('div');
    const field = document.createElement('textarea');
    document.body.append(outside, field);
    const link = ['text/uri-list', 'text/plain'];
    expect(drag('dragover', outside, [], link).defaultPrevented).toBe(true);
    expect(drag('drop', outside, [], link).defaultPrevented).toBe(true);
    expect(drag('dragover', field, [], link).defaultPrevented).toBe(false);
    expect(drag('drop', field, [], link).defaultPrevented).toBe(false);
    expect(drag('dragover', outside, [], ['text/plain']).defaultPrevented).toBe(false);
    outside.remove();
    field.remove();
  } finally {
    release();
  }
});

/** A path the host saves an attachment under: its SHA-256 in River Pilot's data directory. */
const savedPath = (digit: string, extension = '.png') =>
  `/home/u/.local/share/river-pilot/attachments/${digit.repeat(64)}${extension}`;

function paste(input: HTMLTextAreaElement, files: File[]) {
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', { value: { files, types: ['Files'] } });
  input.dispatchEvent(event);
  return event;
}

function press(input: HTMLTextAreaElement, key: string, init: KeyboardEventInit = {}) {
  input.dispatchEvent(
    new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key, ...init }),
  );
}

const message = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const chips = () =>
  [...container.querySelectorAll('.composer-attachment')].map((chip) => chip.textContent?.trim());
const written = () => composerDraft(thread).text;
/** A file chip as the message box shows it. */
const c = (label: string) => chipText(label, false);

it('links a pasted file at the caret, then to the copy the host saved', async () => {
  const lands: ((attachment: Attachment) => void)[] = [];
  vi.mocked(saveAttachment).mockImplementation(() => new Promise((resolve) => lands.push(resolve)));
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'Why is cut off?'));
  input.setSelectionRange('Why is'.length, 'Why is'.length);
  let pasted!: Event;
  await act(async () => {
    pasted = paste(input, [new File(['one'], 'image.pdf', { type: 'application/pdf' })]);
  });
  expect(pasted.defaultPrevented).toBe(true);
  // The chip is there before the host has the file, with the caret after it.
  expect(input.value).toBe(`Why is ${c('image.pdf')} cut off?`);
  expect(input.selectionStart).toBe(`Why is ${c('image.pdf')}`.length);
  expect(chips()).toEqual(['image.pdf']);
  expect(written()).toMatch(/^Why is \[image\.pdf\]\(<upload:[\w-]+>\) cut off\?$/);

  // A second picture with the same name gets a number.
  input.setSelectionRange(input.value.length, input.value.length);
  await act(async () => {
    paste(input, [new File(['two'], 'image.pdf', { type: 'application/pdf' })]);
  });
  expect(input.value).toBe(`Why is ${c('image.pdf')} cut off? ${c('image 2.pdf')} `);
  await until(() => lands.length === 2);

  await act(async () =>
    lands[0]({ path: savedPath('1'), name: 'image.pdf', mediaType: 'application/pdf' }),
  );
  await act(async () =>
    lands[1]({ path: savedPath('2'), name: 'image.pdf', mediaType: 'application/pdf' }),
  );
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(
    `Why is [image.pdf](<${savedPath('1')}>) cut off? [image 2.pdf](<${savedPath('2')}>) `,
  );
  expect(input.value).toBe(`Why is ${c('image.pdf')} cut off? ${c('image 2.pdf')} `);
  expect(chips()).toEqual(['image.pdf', 'image 2.pdf']);

  // Undo still steps back through the text from before the uploads landed.
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`Why is [image.pdf](<${savedPath('1')}>) cut off?`);
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe('Why is cut off?');
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(written()).toBe(`Why is [image.pdf](<${savedPath('1')}>) cut off?`);
  expect(fail).not.toHaveBeenCalled();
});

it('takes a file’s links out with its tile, and a failed upload’s link with it', async () => {
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({ path: savedPath('3'), name: 'shot.pdf', mediaType: 'application/pdf' })
    .mockRejectedValueOnce(new Error('Attachment exceeds 20 MiB'));
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [
      new File(['shot'], 'shot.pdf', { type: 'application/pdf' }),
      new File(['huge'], 'huge.bin', { type: 'application/octet-stream' }),
    ]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(`[shot.pdf](<${savedPath('3')}>) `);
  expect(fail).toHaveBeenCalledOnce();

  await act(async () =>
    container.querySelector<HTMLElement>('[aria-label="Remove attachment shot.pdf"]')!.click(),
  );
  expect(written()).toBe('');
  expect(chips()).toEqual([]);
});

it('links a dropped file after the text when the message box does not have the focus', async () => {
  vi.mocked(saveAttachment).mockResolvedValueOnce({
    path: savedPath('4', '.txt'),
    name: 'notes.txt',
    mediaType: 'text/plain',
  });
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'Read'));
  await act(async () => input.blur());
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['notes'], 'notes.txt', { type: 'text/plain' }),
    ]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(`Read [notes.txt](<${savedPath('4', '.txt')}>) `);
  expect(document.activeElement).toBe(input);
  expect(fail).not.toHaveBeenCalled();
});

it('restores an undone link to an upload as the copy that landed, or not at all after a failure', async () => {
  const lands: ((attachment: Attachment) => void)[] = [];
  const fails: ((error: Error) => void)[] = [];
  vi.mocked(saveAttachment).mockImplementation(
    () =>
      new Promise((resolve, reject) => {
        lands.push(resolve);
        fails.push(reject);
      }),
  );
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [new File(['one'], 'one.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 1);
  // Undone before it landed: redo brings back the saved file, not the upload.
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe('');
  await act(async () =>
    lands[0]({ path: savedPath('5'), name: 'one.pdf', mediaType: 'application/pdf' }),
  );
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(written()).toBe(`[one.pdf](<${savedPath('5')}>) `);

  // Typed over before it landed: undo brings back the saved file.
  await act(async () => {
    paste(input, [new File(['two'], 'two.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 2);
  input.setSelectionRange(0, input.value.length);
  await act(async () => insertText(input, 'replaced'));
  await act(async () =>
    lands[1]({ path: savedPath('6'), name: 'two.pdf', mediaType: 'application/pdf' }),
  );
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`[one.pdf](<${savedPath('5')}>) [two.pdf](<${savedPath('6')}>) `);

  // Undone before it failed: redo brings back no link.
  await act(async () => {
    paste(input, [new File(['three'], 'three.pdf', { type: 'application/pdf' })]);
  });
  await until(() => fails.length === 3);
  await act(async () => press(input, 'z', { metaKey: true }));
  await act(async () => fails[2](new Error('Attachment exceeds 20 MiB')));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(written()).toBe(`[one.pdf](<${savedPath('5')}>) [two.pdf](<${savedPath('6')}>) `);
  expect(fail).toHaveBeenCalledOnce();
});

it('links a file given while a message is sent in the next message', async () => {
  let sent!: () => void;
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'compose_send' ? new Promise<void>((resolve) => (sent = resolve)) : true,
  );
  vi.mocked(saveAttachment).mockResolvedValueOnce({
    path: savedPath('7', '.txt'),
    name: 'next.txt',
    mediaType: 'text/plain',
  });
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'first message'));
  await act(async () => container.querySelector<HTMLElement>('[aria-label="Send"]')!.click());
  await until(() => typeof sent === 'function');
  expect(input.readOnly).toBe(true);
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['next'], 'next.txt', { type: 'text/plain' }),
    ]);
  });
  await act(async () => sent());
  await until(() => composerDraft(thread).attachments.length === 1);
  expect(written()).toBe(`[next.txt](<${savedPath('7', '.txt')}>) `);
  expect(fail).not.toHaveBeenCalled();
});

it('settles a chip cut while its file uploaded and pasted back after it landed', async () => {
  let land: ((attachment: Attachment) => void) | undefined;
  vi.mocked(saveAttachment).mockImplementationOnce(
    () => new Promise((resolve) => (land = resolve)),
  );
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'See '));
  await act(async () => {
    paste(input, [new File(['cut'], 'cut.pdf', { type: 'application/pdf' })]);
  });
  await until(() => land !== undefined);
  // Cutting the chip puts its written link, still to the upload, on the clipboard.
  let clipboard = '';
  input.setSelectionRange('See '.length, `See ${c('cut.pdf')}`.length);
  await act(async () => {
    const event = new Event('cut', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { setData: (_type: string, text: string) => (clipboard = text) },
    });
    input.dispatchEvent(event);
  });
  expect(clipboard).toMatch(/^\[cut\.pdf\]\(<upload:[\w-]+>\)$/);
  expect(written()).toBe('See  ');
  await act(async () =>
    land!({ path: savedPath('8'), name: 'cut.pdf', mediaType: 'application/pdf' }),
  );
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  // Pasted back, it links the saved file.
  await act(async () => insertText(input, clipboard));
  expect(written()).toBe(`See [cut.pdf](<${savedPath('8')}>) `);
  expect(chips()).toEqual(['cut.pdf']);
});

it('sends a link to an upload that landed as the saved file', async () => {
  settleUpload('sent-upload', { path: savedPath('9'), name: 'x.pdf' });
  const attachment = { path: savedPath('9'), name: 'x.pdf', mediaType: 'application/pdf' };
  await act(async () =>
    seedComposerDraft(thread.id, {
      text: 'Fix [x.pdf](<upload:sent-upload>) and [y.pdf](<upload:never-landed>)',
      attachments: [attachment],
    }),
  );
  await act(async () => container.querySelector<HTMLElement>('[aria-label="Send"]')!.click());
  await until(() => vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send'));
  const [, args] = vi.mocked(invoke).mock.calls.find(([command]) => command === 'compose_send')!;
  expect((args as { message: { prompt: string } }).message.prompt).toBe(
    `Fix [x.pdf](<${savedPath('9')}>) and`,
  );
});

it('links the same file pasted twice the same way, as one tile, whichever lands first', async () => {
  const lands: ((attachment: Attachment) => void)[] = [];
  vi.mocked(saveAttachment).mockImplementation(() => new Promise((resolve) => lands.push(resolve)));
  const shot = { path: savedPath('a'), name: 'image.pdf', mediaType: 'application/pdf' };
  const link = `[image.pdf](<${shot.path}>)`;
  const input = message();
  input.focus();
  // Pasted again after the first landed.
  await act(async () => {
    paste(input, [new File(['same'], 'image.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 1);
  await act(async () => lands[0](shot));
  await act(async () => insertText(input, 'and '));
  await act(async () => {
    paste(input, [new File(['same'], 'image.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 2);
  await act(async () => lands[1](shot));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(`${link} and ${link} `);
  expect(chips()).toEqual(['image.pdf', 'image.pdf']);
  expect(container.querySelectorAll('.tray > li')).toHaveLength(1);

  // Pasted twice before either landed, the second landing first.
  await act(async () => insertText(input, 'then '));
  await act(async () => {
    paste(input, [new File(['other'], 'shot.pdf', { type: 'application/pdf' })]);
  });
  await act(async () => {
    paste(input, [new File(['other'], 'shot.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 4);
  expect(chips().slice(-2)).toEqual(['shot.pdf', 'shot 2.pdf']);
  const other = { path: savedPath('b'), name: 'shot.pdf', mediaType: 'application/pdf' };
  await act(async () => lands[3](other));
  await act(async () => lands[2](other));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  const otherLink = `[shot.pdf](<${other.path}>)`;
  expect(written()).toBe(`${link} and ${link} then ${otherLink} ${otherLink} `);
  expect(container.querySelectorAll('.tray > li')).toHaveLength(2);
  // Undo still steps back through states the landings rewrote.
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`${link} and ${link} then ${otherLink} `);
  expect(fail).not.toHaveBeenCalled();
});

/** Moves the selection the way the keyboard does, so the message box sees it. */
async function select(
  input: HTMLTextAreaElement,
  start: number,
  end = start,
  direction: 'forward' | 'backward' = 'forward',
) {
  await act(async () => {
    input.setSelectionRange(start, end, direction);
    input.dispatchEvent(new KeyboardEvent('keyup', { bubbles: true, key: 'ArrowLeft' }));
  });
}

it('keeps the selection in place when a landing renames chips around it', async () => {
  const lands: ((attachment: Attachment) => void)[] = [];
  vi.mocked(saveAttachment).mockImplementation(() => new Promise((resolve) => lands.push(resolve)));
  const shot = { path: savedPath('c'), name: 'image.pdf', mediaType: 'application/pdf' };
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'Look '));
  await act(async () => {
    paste(input, [new File(['same'], 'image.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 1);
  await act(async () => lands[0](shot));
  // The same file again, before the first link, then back to the prose.
  await select(input, 0);
  await act(async () => {
    paste(input, [new File(['same'], 'image.pdf', { type: 'application/pdf' })]);
  });
  await until(() => lands.length === 2);
  expect(input.value).toBe(`${c('image 2.pdf')} Look ${c('image.pdf')} `);
  await select(input, `${c('image 2.pdf')} L`.length, `${c('image 2.pdf')} Loo`.length, 'backward');
  await act(async () => lands[1](shot));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(input.value).toBe(`${c('image.pdf')} Look ${c('image.pdf')} `);
  expect([input.selectionStart, input.selectionEnd, input.selectionDirection]).toEqual([
    `${c('image.pdf')} L`.length,
    `${c('image.pdf')} Loo`.length,
    'backward',
  ]);
  expect(fail).not.toHaveBeenCalled();
});

it('keeps the undo history when a paste that was undone lands', async () => {
  let land: ((attachment: Attachment) => void) | undefined;
  vi.mocked(saveAttachment).mockImplementationOnce(
    () => new Promise((resolve) => (land = resolve)),
  );
  const path = savedPath('d');
  hostHolds([path]);
  const links = `[a.pdf](<${path}>) [b.pdf](<${path}>) `;
  const input = message();
  input.focus();
  // Two links to one file under two names, as pasted from elsewhere.
  await act(async () => insertText(input, links));
  await act(async () => {
    paste(input, [new File(['same'], 'a.pdf', { type: 'application/pdf' })]);
  });
  await until(() => land !== undefined);
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(links);
  await act(async () => land!({ path, name: 'a.pdf', mediaType: 'application/pdf' }));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(links);
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe('');
  expect(fail).not.toHaveBeenCalled();
});

it('links the same bytes under another extension as the file the message has', async () => {
  const hash = 'e'.repeat(64);
  const directory = '/home/u/.local/share/river-pilot/attachments';
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({
      path: `${directory}/${hash}.pdf`,
      name: 'shot.pdf',
      mediaType: 'application/pdf',
    })
    .mockResolvedValueOnce({
      path: `${directory}/${hash}.PDF`,
      name: 'shot.PDF',
      mediaType: 'application/pdf',
    });
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [new File(['same'], 'shot.pdf', { type: 'application/pdf' })]);
  });
  await until(() => composerDraft(thread).attachments.length === 1);
  await act(async () => {
    paste(input, [new File(['same'], 'shot.PDF', { type: 'application/pdf' })]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  const link = `[shot.pdf](<${directory}/${hash}.pdf>)`;
  expect(written()).toBe(`${link} ${link} `);
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([
    `${directory}/${hash}.pdf`,
  ]);
  expect(fail).not.toHaveBeenCalled();
});

it('names a file pasted twice the same, and undo still works, when its uploads land out of order', async () => {
  const lands: ((attachment: Attachment) => void)[] = [];
  vi.mocked(saveAttachment).mockImplementation(() => new Promise((resolve) => lands.push(resolve)));
  const a = { path: savedPath('1'), name: 'image.pdf', mediaType: 'application/pdf' };
  const b = { path: savedPath('2'), name: 'image.pdf', mediaType: 'application/pdf' };
  const input = message();
  input.focus();
  const pasteImage = (content: string) =>
    act(async () => {
      paste(input, [new File([content], 'image.pdf', { type: 'application/pdf' })]);
    });
  await pasteImage('a');
  await until(() => lands.length === 1);
  await act(async () => lands[0](a));
  await pasteImage('b');
  await pasteImage('b');
  await until(() => lands.length === 3);
  expect(chips()).toEqual(['image.pdf', 'image 2.pdf', 'image 3.pdf']);
  // The second picture's copy lands before it.
  await act(async () => lands[2](b));
  await act(async () => lands[1](b));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  const all = `[image.pdf](<${a.path}>) [image 3.pdf](<${b.path}>) [image 3.pdf](<${b.path}>) `;
  expect(written()).toBe(all);
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`[image.pdf](<${a.path}>) [image 2.pdf](<${b.path}>) `);
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(written()).toBe(all);
  expect(fail).not.toHaveBeenCalled();
});

/** Deletes the character before the caret the way Backspace does. */
async function backspace(input: HTMLTextAreaElement) {
  await act(async () => {
    const { selectionStart: start, value } = input;
    const init = { bubbles: true, inputType: 'deleteContentBackward' };
    input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
    valueSetter.call(input, value.slice(0, start - 1) + value.slice(start));
    input.setSelectionRange(start - 1, start - 1);
    input.dispatchEvent(new InputEvent('input', init));
  });
}

const tiles = () => container.querySelectorAll('.tray > li').length;

it('takes a file out when its last link is deleted, and brings it back on undo', async () => {
  vi.mocked(saveAttachment).mockResolvedValue({
    path: savedPath('3'),
    name: 'image.pdf',
    mediaType: 'application/pdf',
  });
  const link = `[image.pdf](<${savedPath('3')}>)`;
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'See '));
  // The same file twice: one tile, two links.
  for (const content of ['same', 'same'])
    await act(async () => {
      paste(input, [new File([content], 'image.pdf', { type: 'application/pdf' })]);
    });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(written()).toBe(`See ${link} ${link} `);
  expect(tiles()).toBe(1);
  // Deleting one link keeps the file the other still links.
  await backspace(input);
  await backspace(input);
  expect(written()).toBe(`See ${link} `);
  expect(tiles()).toBe(1);
  // Deleting the last link takes it out.
  await backspace(input);
  await backspace(input);
  expect(written()).toBe('See ');
  expect(tiles()).toBe(0);
  expect(composerDraft(thread).attachments).toEqual([]);
  // Undo brings the links back (the Backspaces were one step), and the file
  // with them; redo takes both again.
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`See ${link} ${link} `);
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([savedPath('3')]);
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(written()).toBe('See ');
  expect(tiles()).toBe(0);
  expect(fail).not.toHaveBeenCalled();
});

it('moves a file with its chip when the chip is cut and pasted back', async () => {
  vi.mocked(saveAttachment).mockResolvedValueOnce({
    path: savedPath('4'),
    name: 'shot.pdf',
    mediaType: 'application/pdf',
  });
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [new File(['shot'], 'shot.pdf', { type: 'application/pdf' })]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  await act(async () => insertText(input, 'is broken'));
  let clipboard = '';
  input.setSelectionRange(0, `${c('shot.pdf')}`.length);
  await act(async () => {
    const event = new Event('cut', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { setData: (_type: string, text: string) => (clipboard = text) },
    });
    input.dispatchEvent(event);
  });
  expect(tiles()).toBe(0);
  input.setSelectionRange(input.value.length, input.value.length);
  await act(async () => insertText(input, ` ${clipboard}`));
  expect(written()).toBe(` is broken [shot.pdf](<${savedPath('4')}>)`);
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([savedPath('4')]);
});

it('leaves out a file whose link was deleted while it uploaded, until an undo', async () => {
  let land: ((attachment: Attachment) => void) | undefined;
  vi.mocked(saveAttachment).mockImplementationOnce(
    () => new Promise((resolve) => (land = resolve)),
  );
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [new File(['late'], 'late.pdf', { type: 'application/pdf' })]);
  });
  await until(() => land !== undefined);
  await backspace(input);
  await backspace(input);
  expect(written()).toBe('');
  await act(async () =>
    land!({ path: savedPath('5'), name: 'late.pdf', mediaType: 'application/pdf' }),
  );
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(composerDraft(thread).attachments).toEqual([]);
  expect(localPreview(savedPath('5'))).toBeUndefined();
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe(`[late.pdf](<${savedPath('5')}>) `);
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([savedPath('5')]);
});

it('keeps a file a draft had before links, whatever is typed', async () => {
  const old = { path: savedPath('6'), name: 'old.pdf', mediaType: 'application/pdf' };
  await act(async () => seedComposerDraft(thread.id, { text: 'Look', attachments: [old] }));
  const input = message();
  input.focus();
  input.setSelectionRange(input.value.length, input.value.length);
  await act(async () => insertText(input, ' here'));
  await backspace(input);
  expect(composerDraft(thread)).toEqual({ text: 'Look her', attachments: [old] });
});

it('keeps one file for the same bytes when a cut chip comes back beside a copy', async () => {
  const hash = 'f'.repeat(64);
  const directory = '/home/u/.local/share/river-pilot/attachments';
  const lower = `${directory}/${hash}.pdf`;
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({ path: lower, name: 'shot.pdf', mediaType: 'application/pdf' })
    .mockResolvedValueOnce({
      path: `${directory}/${hash}.PDF`,
      name: 'shot.PDF',
      mediaType: 'application/pdf',
    });
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [new File(['same'], 'shot.pdf', { type: 'application/pdf' })]);
  });
  await until(() => composerDraft(thread).attachments.length === 1);
  // Cut the chip, which takes the file out.
  let clipboard = '';
  input.setSelectionRange(0, input.value.length);
  await act(async () => {
    const event = new Event('cut', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { setData: (_type: string, text: string) => (clipboard = text) },
    });
    input.dispatchEvent(event);
  });
  expect(composerDraft(thread).attachments).toEqual([]);
  // The same bytes again, as shot.PDF, are the file that was cut.
  await act(async () => {
    paste(input, [new File(['same'], 'shot.PDF', { type: 'application/pdf' })]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([lower]);
  // Pasting the cut chip back adds no second copy.
  await act(async () => insertText(input, clipboard));
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([lower]);
  expect(tiles()).toBe(1);
  expect(written()).toMatch(
    new RegExp(`^\\[shot\\.PDF\\]\\(<${lower}>\\) \\[shot\\.pdf\\]\\(<${lower}>\\)`),
  );
  expect(fail).not.toHaveBeenCalled();
});

/**
 * A saved file under a hash no other test saves: the files whose links a
 * message lost stay on its thread's shelf for the window's life.
 */
const freshPath = (tag: string, extension = '.pdf') =>
  `/home/u/.local/share/river-pilot/attachments/${tag.padEnd(64, '0')}${extension}`;

/**
 * The thread's host holding `files`, answering the window the way
 * `read_image` and `classify_path` do, once `ready` resolves.
 */
function hostHolds(files: string[], ready?: Promise<void>) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'read_image' && command !== 'classify_path') return true;
    await ready;
    const { path } = args as { path: string };
    const there = files.includes(path);
    if (command === 'classify_path') return { path, kind: there ? 'file' : 'missing' };
    if (!there) throw new Error(`no picture at ${path}`);
    return { url: 'data:image/png;base64,AQID' };
  });
}
/** How many files the window has asked a host for, for links that named files the message lacked. */
const asked = () => vi.mocked(findLinkedFile).mock.calls.length;
async function sent() {
  await act(async () => container.querySelector<HTMLElement>('[aria-label="Send"]')!.click());
  await until(() => vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send'));
  const [, args] = vi.mocked(invoke).mock.calls.find(([command]) => command === 'compose_send')!;
  return (args as { message: { prompt: string; attachments: Attachment[] } }).message;
}

it('attaches the files a message pasted from another thread links, and sends them', async () => {
  const shot = freshPath('a1');
  const log = freshPath('b1', '.txt');
  hostHolds([shot, log]);
  const input = message();
  input.focus();
  const pasted = `Compare [shot.pdf](<${shot}>) with [log.txt](<${log}>)`;
  await act(async () => insertText(input, pasted));
  await until(() => composerDraft(thread).attachments.length === 2);
  expect(composerDraft(thread).attachments).toEqual([
    { path: shot, name: 'shot.pdf', mediaType: 'application/pdf' },
    { path: log, name: 'log.txt', mediaType: 'text/plain' },
  ]);
  expect(chips()).toEqual(['shot.pdf', 'log.txt']);
  expect(tiles()).toBe(2);
  const message_ = await sent();
  expect(message_.prompt).toBe(pasted);
  expect(message_.attachments.map((file) => file.path)).toEqual([shot, log]);
  expect(fail).not.toHaveBeenCalled();
});

it('brings back the files of a whole message cut and pasted back, without asking the host', async () => {
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({ path: freshPath('c1'), name: 'one.pdf', mediaType: 'application/pdf' })
    .mockResolvedValueOnce({
      path: freshPath('d1'),
      name: 'two.pdf',
      mediaType: 'application/pdf',
    });
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'Compare '));
  for (const name of ['one.pdf', 'two.pdf'])
    await act(async () => {
      paste(input, [new File([name], name, { type: 'application/pdf' })]);
    });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  const whole = written();
  let clipboard = '';
  input.setSelectionRange(0, input.value.length);
  await act(async () => {
    const event = new Event('cut', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { setData: (_type: string, text: string) => (clipboard = text) },
    });
    input.dispatchEvent(event);
  });
  expect(written()).toBe('');
  expect(tiles()).toBe(0);
  await act(async () => insertText(input, clipboard));
  expect(written()).toBe(whole);
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([
    freshPath('c1'),
    freshPath('d1'),
  ]);
  expect(asked()).toBe(0);
  expect(fail).not.toHaveBeenCalled();
});

it('sends a pasted message once the host has answered for its files', async () => {
  const shot = freshPath('e1');
  let answer!: () => void;
  hostHolds([shot], new Promise<void>((resolve) => (answer = resolve)));
  const input = message();
  input.focus();
  await act(async () => insertText(input, `See [shot.pdf](<${shot}>)`));
  expect(container.querySelector('.tray li[aria-busy]')).not.toBeNull();
  await act(async () => container.querySelector<HTMLElement>('[aria-label="Send"]')!.click());
  await act(() => new Promise((done) => setTimeout(done, 30)));
  expect(vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send')).toBe(false);
  answer();
  await until(() => vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send'));
  const [, args] = vi.mocked(invoke).mock.calls.find(([command]) => command === 'compose_send')!;
  expect(
    (args as { message: { attachments: Attachment[] } }).message.attachments.map((a) => a.path),
  ).toEqual([shot]);
});

it('keeps out the file of a pasted link undone before the host answered, until a redo', async () => {
  const shot = freshPath('f1');
  let answer!: () => void;
  hostHolds([shot], new Promise<void>((resolve) => (answer = resolve)));
  const input = message();
  input.focus();
  await act(async () => insertText(input, `See [shot.pdf](<${shot}>)`));
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).toBe('');
  await act(async () => answer());
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(composerDraft(thread).attachments).toEqual([]);
  const before = asked();
  await act(async () => press(input, 'z', { metaKey: true, shiftKey: true }));
  expect(composerDraft(thread).attachments.map((a) => a.path)).toEqual([shot]);
  expect(asked()).toBe(before);
  expect(fail).not.toHaveBeenCalled();
});

it('reports a pasted link to a file the host does not have, and sends the text as written', async () => {
  const gone = freshPath('11');
  hostHolds([]);
  const input = message();
  input.focus();
  await act(async () => insertText(input, `See [gone.pdf](<${gone}>)`));
  await until(() => fail.mock.calls.length > 0);
  expect(String(fail.mock.calls[0][0])).toMatch(/gone\.pdf is not on this thread's host/);
  expect(chips()).toEqual(['gone.pdf']);
  expect(tiles()).toBe(0);
  const message_ = await sent();
  expect(message_.prompt).toBe(`See [gone.pdf](<${gone}>)`);
  expect(message_.attachments).toEqual([]);
});

it('sends each link pointing at the copy of its file the message carries', async () => {
  const here = freshPath('21');
  const there = `/Users/v/Library/Application Support/river-pilot/attachments/${'21'.padEnd(64, '0')}.pdf`;
  await act(async () =>
    seedComposerDraft(thread.id, {
      text: `See [shot.pdf](<${there}>)`,
      attachments: [{ path: here, name: 'shot.pdf', mediaType: 'application/pdf' }],
    }),
  );
  expect((await sent()).prompt).toBe(`See [shot.pdf](<${here}>)`);
});

it('attaches the file a chip pasted from another message names once its upload lands there', async () => {
  const shot = freshPath('31');
  hostHolds([shot]);
  // A picture still uploading for a message in another thread.
  beginUpload('elsewhere', 'other-thread');
  const input = message();
  input.focus();
  await act(async () => insertText(input, 'See [shot.pdf](<upload:elsewhere>)'));
  expect(container.querySelector('.tray li[aria-busy]')).not.toBeNull();
  await act(async () => container.querySelector<HTMLElement>('[aria-label="Send"]')!.click());
  await act(() => new Promise((done) => setTimeout(done, 30)));
  expect(vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send')).toBe(false);
  await act(async () => settleUpload('elsewhere', { path: shot, name: 'shot.pdf' }));
  await until(() => vi.mocked(invoke).mock.calls.some(([command]) => command === 'compose_send'));
  const [, args] = vi.mocked(invoke).mock.calls.find(([command]) => command === 'compose_send')!;
  const sent_ = (args as { message: { prompt: string; attachments: Attachment[] } }).message;
  expect(sent_.prompt).toBe(`See [shot.pdf](<${shot}>)`);
  expect(sent_.attachments.map((file) => file.path)).toEqual([shot]);
  expect(fail).not.toHaveBeenCalled();
});

it('asks again at Send for a file the draft links but lacks, as after a restart', async () => {
  const shot = freshPath('41');
  hostHolds([shot]);
  await act(async () =>
    seedComposerDraft(thread.id, { text: `See [shot.pdf](<${shot}>)`, attachments: [] }),
  );
  const message_ = await sent();
  expect(message_.prompt).toBe(`See [shot.pdf](<${shot}>)`);
  expect(message_.attachments.map((file) => file.path)).toEqual([shot]);
  expect(fail).not.toHaveBeenCalled();
});

it('takes out every link to a file with its tile, whatever host or extension it names', async () => {
  const here = freshPath('51');
  const there = `/Users/v/Library/Application Support/river-pilot/attachments/${'51'.padEnd(64, '0')}.PDF`;
  await act(async () =>
    seedComposerDraft(thread.id, {
      text: `See [shot.pdf](<${there}>) and [shot.pdf](<${here}>) twice`,
      attachments: [{ path: here, name: 'shot.pdf', mediaType: 'application/pdf' }],
    }),
  );
  await act(async () =>
    container.querySelector<HTMLElement>('[aria-label="Remove attachment shot.pdf"]')!.click(),
  );
  expect(written()).toBe('See and twice');
  expect(composerDraft(thread).attachments).toEqual([]);
});

it('follows a pasted chip of another message’s upload in this draft: to the file, or away', async () => {
  const shot = freshPath('61');
  hostHolds([shot]);
  beginUpload('copied', 'other-thread');
  beginUpload('doomed', 'other-thread');
  const input = message();
  input.focus();
  await act(async () =>
    insertText(input, 'See [shot.pdf](<upload:copied>) and [lost.pdf](<upload:doomed>)'),
  );
  await act(async () => settleUpload('copied', { path: shot, name: 'shot.pdf' }));
  await act(async () => settleUpload('doomed', undefined));
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  // The draft reads as the other message does: the landed file, and no failed one.
  expect(written()).toBe(`See [shot.pdf](<${shot}>) and`);
  expect(composerDraft(thread).attachments.map((file) => file.path)).toEqual([shot]);
  // Removing its tile then leaves nothing for Send to bring back.
  await act(async () =>
    container.querySelector<HTMLElement>('[aria-label="Remove attachment shot.pdf"]')!.click(),
  );
  expect(written()).toBe('See and');
  const message_ = await sent();
  expect(message_.attachments).toEqual([]);
  expect(fail).not.toHaveBeenCalled();
});

it('takes a file another of its links names when the first cannot be found', async () => {
  const found = freshPath('71');
  const gone = found.replace(/\.pdf$/, '.PDF');
  hostHolds([found]);
  const input = message();
  input.focus();
  await act(async () => insertText(input, `See [shot.PDF](<${gone}>) and [shot.pdf](<${found}>)`));
  await until(() => composerDraft(thread).attachments.length === 1);
  expect(composerDraft(thread).attachments[0].path).toBe(found);
  expect(fail).not.toHaveBeenCalled();
});

it('lands pasted files in the order the text links them, uploading or saved', async () => {
  const first = freshPath('81');
  const second = freshPath('91');
  hostHolds([first, second]);
  beginUpload('ordered', 'other-thread');
  const input = message();
  input.focus();
  await act(async () => insertText(input, `[a.pdf](<upload:ordered>) then [b.pdf](<${second}>)`));
  await act(() => new Promise((done) => setTimeout(done, 30)));
  await act(async () => settleUpload('ordered', { path: first, name: 'a.pdf' }));
  const message_ = await sent();
  expect(message_.attachments.map((file) => file.path)).toEqual([first, second]);
});

it('keeps a Windows-saved dropped image as a composer chip, thumbnail, and removable attachment', async () => {
  const hash = '9a'.repeat(32);
  const winNative = `C:\\Users\\_dev\\AppData\\Local\\river-pilot\\attachments\\${hash}.png`;
  vi.mocked(saveAttachment).mockResolvedValueOnce({
    path: winNative,
    name: 'win-shot.png',
    mediaType: 'image/png',
  });
  const composer = container.querySelector('.composer')!;
  const input = message();
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['image'], 'win-shot.png', { type: 'image/png' }),
    ]);
  });
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  // A picture writes no link: it waits as a tile named Image 1.
  expect(input.value).toBe('');
  expect(chips()).toEqual([]);
  expect(composerDraft(thread).attachments.map((file) => [file.path, file.name])).toEqual([
    [winNative, 'Image 1'],
  ]);
  expect(composer.querySelector('img[alt="Image 1"]')?.getAttribute('src')).toBe(
    `data:image/png;base64,${btoa('image')}`,
  );
  // Clicking Remove clears the tile.
  await act(async () =>
    composer.querySelector<HTMLElement>('[aria-label="Remove attachment Image 1"]')!.click(),
  );
  expect(composerDraft(thread)).toEqual({ text: '', attachments: [] });
  expect(chips()).toEqual([]);
  expect(fail).not.toHaveBeenCalled();
});

it('attaches a dropped image even when document.execCommand returns false (unfocused WebView2)', async () => {
  const hash = '9b'.repeat(32);
  const winNative = `C:\\Users\\dev\\AppData\\Local\\river-pilot\\attachments\\${hash}.png`;
  vi.mocked(saveAttachment).mockResolvedValueOnce({
    path: winNative,
    name: 'unfocused.png',
    mediaType: 'image/png',
  });
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: () => false,
  });
  const input = message();
  input.blur();
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['image'], 'unfocused.png', { type: 'image/png' }),
    ]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(input.value).toBe('');
  expect(chips()).toEqual([]);
  expect(composerDraft(thread).attachments.map((file) => file.path)).toEqual([winNative]);
  expect(fail).not.toHaveBeenCalled();
});

it('previews dropped Windows images whose File.type is empty or a legacy alias', async () => {
  const hash1 = '9c'.repeat(32);
  const hash2 = '9d'.repeat(32);
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({
      path: `C:\\data\\attachments\\${hash1}.webp`,
      name: 'photo.webp',
      mediaType: 'image/webp',
    })
    .mockResolvedValueOnce({
      path: `C:\\data\\attachments\\${hash2}.png`,
      name: 'legacy.png',
      mediaType: 'image/png',
    });
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['webp-bytes'], 'photo.webp', { type: '' }),
      new File(['png-bytes'], 'legacy.png', { type: 'image/x-png' }),
    ]);
  });
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  expect(composer.querySelector('img[alt="Image 1"]')?.getAttribute('src')).toBe(
    `data:image/webp;base64,${btoa('webp-bytes')}`,
  );
  expect(composer.querySelector('img[alt="Image 2"]')?.getAttribute('src')).toBe(
    `data:image/png;base64,${btoa('png-bytes')}`,
  );
  expect(fail).not.toHaveBeenCalled();
});

it('handles unknown prototype-named extensions with empty File.type without stalling later uploads', async () => {
  const hash1 = '9e'.repeat(32);
  const hash2 = '9f'.repeat(32);
  const hash3 = 'a0'.repeat(32);
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({
      path: `C:\\data\\attachments\\${hash1}.constructor`,
      name: 'notes.constructor',
      mediaType: 'application/octet-stream',
    })
    .mockResolvedValueOnce({
      path: `C:\\data\\attachments\\${hash2}.__proto__`,
      name: 'notes.__proto__',
      mediaType: 'application/octet-stream',
    })
    .mockResolvedValueOnce({
      path: `C:\\data\\attachments\\${hash3}.png`,
      name: 'after.png',
      mediaType: 'image/png',
    });
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('drop', container.querySelector('.transcript-scroll')!, [
      new File(['a'], 'notes.constructor', { type: '' }),
      new File(['b'], 'notes.__proto__', { type: '' }),
      new File(['png'], 'after.png', { type: '' }),
    ]);
  });
  await until(() => !composer.querySelector('.tray li[aria-busy]'));
  expect(composerDraft(thread).attachments.map((file) => file.name)).toEqual([
    'notes.constructor',
    'notes.__proto__',
    'Image 1',
  ]);
  expect(composer.querySelector('img[alt="Image 1"]')?.getAttribute('src')).toBe(
    `data:image/png;base64,${btoa('png')}`,
  );
  expect(fail).not.toHaveBeenCalled();
});

it('clears the drop outline on window dragend or blur even if dragenter depth drifted', async () => {
  const transcript = container.querySelector('.transcript-scroll')!;
  const composer = container.querySelector('.composer')!;
  await act(async () => {
    drag('dragenter', transcript);
    drag('dragenter', composer);
  });
  expect(composer.classList.contains('drop-ready')).toBe(true);
  await act(async () => {
    window.dispatchEvent(new Event('dragend'));
  });
  expect(composer.classList.contains('drop-ready')).toBe(false);

  await act(async () => {
    drag('dragenter', transcript);
    drag('dragenter', composer);
  });
  expect(composer.classList.contains('drop-ready')).toBe(true);
  await act(async () => {
    window.dispatchEvent(new Event('blur'));
  });
  expect(composer.classList.contains('drop-ready')).toBe(false);
});

it('keeps the drop outline when a descendant dragleave bubbles with null relatedTarget (WebKit)', async () => {
  const transcript = container.querySelector('.transcript-scroll')!;
  const composer = container.querySelector('.composer')!;
  const main = container.querySelector('main.conversation')!;
  const outside = document.createElement('div');
  document.body.append(outside);
  const NativeDragEvent =
    typeof DragEvent !== 'undefined'
      ? DragEvent
      : class extends MouseEvent {
          dataTransfer: unknown = null;
        };
  if (typeof DragEvent === 'undefined') vi.stubGlobal('DragEvent', NativeDragEvent);
  const realDrag = (type: string, target: Element, relatedTarget: EventTarget | null) => {
    const event = new NativeDragEvent(type, { bubbles: true, cancelable: true, relatedTarget });
    Object.defineProperty(event, 'dataTransfer', {
      value: { files: [], types: ['Files'], dropEffect: 'none' },
    });
    target.dispatchEvent(event);
  };
  try {
    await act(async () => {
      realDrag('dragenter', transcript, null);
      realDrag('dragenter', composer, null);
      // Bubbling descendant dragleave with null relatedTarget must not collapse depth to 0.
      realDrag('dragleave', transcript, null);
    });
    expect(composer.classList.contains('drop-ready')).toBe(true);
    // Moving to a node outside the drop zone clears the outline even with depth > 1.
    await act(async () => {
      realDrag('dragenter', transcript, null);
      realDrag('dragleave', transcript, outside);
    });
    expect(composer.classList.contains('drop-ready')).toBe(false);
    // Leaving the drop zone element itself with null relatedTarget also clears the outline.
    await act(async () => {
      realDrag('dragenter', transcript, null);
      realDrag('dragenter', composer, null);
      realDrag('dragleave', main, null);
    });
    expect(composer.classList.contains('drop-ready')).toBe(false);
  } finally {
    outside.remove();
  }
});

it('names pasted pictures Image N, and offers them to @ by that name as a chip', async () => {
  // Paths no other test saves under, as the composer remembers what each holds.
  const own = (pair: string) =>
    `/home/u/.local/share/river-pilot/attachments/${pair.repeat(32)}.png`;
  const saved = [own('7e'), own('8e')];
  vi.mocked(saveAttachment).mockImplementation(async (file: File) => ({
    path: saved.shift() ?? own('9e'),
    name: file.name,
    mediaType: file.type,
  }));
  const input = message();
  input.focus();
  await act(async () => {
    paste(input, [
      new File(['one'], 'Screenshot 2026-12-09 at 17.01.02.png', { type: 'image/png' }),
      new File(['two'], 'other.png', { type: 'image/png' }),
    ]);
  });
  await until(() => !container.querySelector('.tray li[aria-busy]'));
  expect(input.value).toBe('');
  expect(composerDraft(thread).attachments.map((file) => file.name)).toEqual([
    'Image 1',
    'Image 2',
  ]);
  expect(
    [...container.querySelectorAll('.attachment-label')].map((label) => label.textContent),
  ).toEqual(['Image 1', 'Image 2']);
  await act(async () => insertText(input, 'Look at @image2'));
  const options = [...container.querySelectorAll('[role="option"]')];
  expect(options.map((option) => option.querySelector('strong')?.textContent)).toContain('Image 2');
  expect(options.map((option) => option.querySelector('strong')?.textContent)).not.toContain(
    'Image 1',
  );
  const image2 = options.find(
    (option) => option.querySelector('strong')?.textContent === 'Image 2',
  )!;
  // Each picture shows beside its name.
  await vi.waitFor(() => expect(image2.querySelector('img.completer-thumbnail')).not.toBeNull());
  await act(async () =>
    image2.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true })),
  );
  expect(input.value).toBe(`Look at ${chipText('Image 2', true)} `);
  expect(written()).toBe(`Look at [Image 2](<${own('8e')}>) `);
  expect(chips()).toEqual(['Image 2']);
  // The picture's chip shows its thumbnail, in the room its text leaves for it.
  await vi.waitFor(() =>
    expect(
      container.querySelector('.composer-attachment img.composer-chip-thumbnail'),
    ).not.toBeNull(),
  );
  // Taking the mention back out leaves the picture in the message.
  await act(async () => press(input, 'z', { metaKey: true }));
  expect(written()).not.toContain('[Image 2]');
  expect(composerDraft(thread).attachments.map((file) => file.name)).toEqual([
    'Image 1',
    'Image 2',
  ]);
  // Let the caret move the completion asked for land here, not in a later test.
  await act(() => new Promise<void>((done) => requestAnimationFrame(() => done())));
});

it('a sent message with pasted file and picture chips never contains chip padding (\\u202f / \\u2007)', async () => {
  const pdfPath = `/home/u/.local/share/river-pilot/attachments/${'a1'.repeat(32)}.pdf`;
  const picPath = `/home/u/.local/share/river-pilot/attachments/${'b2'.repeat(32)}.png`;
  vi.mocked(saveAttachment)
    .mockResolvedValueOnce({
      path: pdfPath,
      name: 'image.pdf',
      mediaType: 'application/pdf',
    })
    .mockResolvedValueOnce({
      path: picPath,
      name: 'shot.png',
      mediaType: 'image/png',
    });

  const input = message();
  input.focus();
  await act(async () => insertText(input, 'Compare with'));
  input.setSelectionRange('Compare'.length, 'Compare'.length);
  await act(async () => {
    paste(input, [new File(['pdf'], 'image.pdf', { type: 'application/pdf' })]);
  });
  await until(() => container.querySelectorAll('.tray > li:not([aria-busy])').length === 1);

  await act(async () => {
    paste(input, [new File(['png'], 'shot.png', { type: 'image/png' })]);
  });
  await until(() => container.querySelectorAll('.tray > li:not([aria-busy])').length === 2);

  // Mention the attached picture via @ so both a file chip (\u202f) and a picture chip
  // (\u202f + \u2007\u2007) appear in the composer textarea.
  input.setSelectionRange(input.value.length, input.value.length);
  await act(async () => insertText(input, ' @image1'));
  const option = [...container.querySelectorAll('[role="option"]')].find(
    (item) => item.querySelector('strong')?.textContent === 'Image 1',
  )!;
  await act(async () =>
    option.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true })),
  );

  // The shown textarea text carries chip padding (\u202f and \u2007\u2007), while the written
  // draft and sent prompt never contain either padding character.
  expect(input.value).toBe(
    `Compare ${chipText('image.pdf', false)} with ${chipText('Image 1', true)} `,
  );
  expect(input.value).toContain('\u202f');
  expect(input.value).toContain('\u2007');
  expect(written()).not.toContain('\u202f');
  expect(written()).not.toContain('\u2007');

  const delivered = await sent();
  expect(delivered.prompt).toBe(`Compare [image.pdf](<${pdfPath}>) with [Image 1](<${picPath}>) `);
  expect(delivered.prompt).not.toContain('\u202f');
  expect(delivered.prompt).not.toContain('\u2007');
  await act(() => new Promise<void>((done) => requestAnimationFrame(() => done())));
});
