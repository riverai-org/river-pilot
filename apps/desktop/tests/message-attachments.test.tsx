// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { fileReference } from '../src/fileReference';
import { FileHost, Files, type FileAccess } from '../src/hooks';
import { resolveLocalRevealPath } from '../src/linkActions';
import { classifyLink } from '../src/linkClassifier';
import { markdownUrl } from '../src/markdownTree';
import { MessageAttachments } from '../src/MessageAttachments';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));

afterEach(() => {
  document.body.innerHTML = '';
  vi.mocked(invoke).mockClear();
  vi.unstubAllGlobals();
});

const attachments = [
  { path: '/state/attachments/a1b2.png', name: 'shot.png', mediaType: 'image/png' },
  { path: '/state/attachments/c3d4.pdf', name: 'spec.pdf', mediaType: 'application/pdf' },
  { path: '/state/attachments/e5f6.heic', name: 'photo.heic', mediaType: 'image/heic' },
];

/** The attachments of a message on a thread run by `host`, whose pictures `readImage` reads. */
async function render(
  host: string | null,
  readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' }),
) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <FileHost value={host}>
          <MessageAttachments attachments={attachments} fail={() => {}} />
        </FileHost>
      </Files.Provider>,
    ),
  );
  return { container, readImage, unmount: () => act(async () => root.unmount()) };
}

/** The menu items a right-click on `target` offers. */
async function menu(target: Element) {
  await act(async () => {
    target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 1, clientY: 1 }));
  });
  const items = [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent);
  await act(async () => {
    document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
  });
  return items;
}

it('shows a picture as a thumbnail that enlarges, and other files as cards', async () => {
  const { container, readImage, unmount } = await render(null);
  expect(readImage).toHaveBeenCalledExactlyOnceWith('/state/attachments/a1b2.png', '', null);
  const thumbnail = container.querySelector('.image-preview-attachment .image-thumbnail')!;
  expect(thumbnail.getAttribute('aria-label')).toBe('Enlarge shot.png');
  expect(thumbnail.getAttribute('title')).toBe('shot.png');
  expect(thumbnail.querySelector('img')?.getAttribute('alt')).toBe('shot.png');
  // A picture the host cannot read as one is a file like any other.
  const cards = [...container.querySelectorAll('.attachment-file')].map((card) => [
    card.querySelector('.attachment-file-name')?.textContent,
    card.querySelector('.attachment-file-kind')?.textContent,
  ]);
  expect(cards).toEqual([
    ['spec.pdf', 'PDF'],
    ['photo.heic', 'HEIC'],
  ]);

  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.removeAttribute('open');
  };
  await act(async () => (thumbnail as HTMLElement).click());
  expect(document.querySelector('dialog.image-lightbox')?.getAttribute('aria-label')).toBe(
    'shot.png',
  );
  await unmount();
});

it('opens and saves a file here, under its own name rather than its stored one', async () => {
  const { container, unmount } = await render(null);
  const card = container.querySelector<HTMLElement>('button.attachment-file')!;
  expect(card.title).toBe('Open spec.pdf');
  await act(async () => card.click());
  expect(invoke).toHaveBeenCalledWith('open_attachment', { path: '/state/attachments/c3d4.pdf' });
  expect(await menu(card)).toEqual(['Save as…']);
  const picture = container.querySelector('.image-preview-attachment .image-shot')!;
  expect(await menu(picture)).toEqual(['Copy image', 'Save image as…']);
  await unmount();
});

it('reads a peer thread’s pictures from its host, and offers nothing for a file that is not here', async () => {
  const { container, readImage, unmount } = await render('f80eac92');
  expect(readImage).toHaveBeenCalledExactlyOnceWith('/state/attachments/a1b2.png', '', 'f80eac92');
  expect(container.querySelector('button.attachment-file')).toBeNull();
  const card = container.querySelector<HTMLElement>('.attachment-file')!;
  expect(card.title).toBe("spec.pdf is on the thread's host");
  expect(await menu(card)).toEqual([]);
  await unmount();
});

it('shows a picture it cannot read or decode as a card, which still opens and saves the file', async () => {
  // The host refuses to read it as an image.
  const unread = await render(
    null,
    vi.fn<FileAccess['readImage']>().mockRejectedValue(new Error('not a supported image')),
  );
  const names = (container: Element) =>
    [...container.querySelectorAll('button.attachment-file .attachment-file-name')].map(
      (name) => name.textContent,
    );
  expect(unread.container.querySelector('.image-preview')).toBeNull();
  expect(names(unread.container)).toEqual(['shot.png', 'spec.pdf', 'photo.heic']);
  const card = unread.container.querySelector<HTMLElement>('button.attachment-file')!;
  await act(async () => card.click());
  expect(invoke).toHaveBeenCalledWith('open_attachment', { path: '/state/attachments/a1b2.png' });
  expect(await menu(card)).toEqual(['Save as…']);
  await unread.unmount();

  // The host reads it, but the window cannot decode it.
  const undecoded = await render(null);
  await act(async () => {
    undecoded.container
      .querySelector('.image-preview-attachment img')!
      .dispatchEvent(new Event('error'));
  });
  expect(undecoded.container.querySelector('.image-preview')).toBeNull();
  expect(names(undecoded.container)).toEqual(['shot.png', 'spec.pdf', 'photo.heic']);
  await undecoded.unmount();
});

it('shows a Windows-path image attachment without needing a workspace cwd', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const winAttachment = String.raw`C:\Users\ada\AppData\Local\river-pilot\attachments\50038285.png`;
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValue({ path: winAttachment, url: 'data:image/png;base64,AAAA' });
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <FileHost value={null}>
          <MessageAttachments
            attachments={[{ path: winAttachment, name: 'shot.png', mediaType: 'image/png' }]}
            fail={() => {}}
          />
        </FileHost>
      </Files.Provider>,
    ),
  );
  expect(readImage).toHaveBeenCalledExactlyOnceWith(winAttachment, '', null);
  expect(container.querySelector('.image-preview-attachment img')?.getAttribute('src')).toBe(
    'data:image/png;base64,AAAA',
  );
  await act(async () => root.unmount());
});

it('renders Windows attachment thumbnails without cwd and classifies Windows attachment links', async () => {
  const hash = 'a'.repeat(64);
  const winPath = `C:\\Users\\dev\\AppData\\Local\\river-pilot\\attachments\\${hash}.png`;
  const winSlash = `C:/Users/dev/AppData/Local/river-pilot/attachments/${hash}.png`;
  const winEncoded = `C:%5CUsers%5Cdev%5CAppData%5CLocal%5Criver-pilot%5Cattachments%5C${hash}.png`;
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA', path: winPath });

  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <FileHost value={null}>
          <MessageAttachments
            attachments={[{ path: winPath, name: 'win.png', mediaType: 'image/png' }]}
            fail={() => {}}
          />
        </FileHost>
      </Files.Provider>,
    ),
  );
  expect(readImage).toHaveBeenCalledExactlyOnceWith(winPath, '', null);
  expect(container.querySelector('.image-preview-attachment img')?.getAttribute('alt')).toBe(
    'win.png',
  );
  await act(async () => root.unmount());

  expect(markdownUrl(winSlash, 'href')).toBe(winSlash);
  expect(markdownUrl(winPath, 'href')).toBe(winPath);
  expect(markdownUrl(winEncoded, 'href')).toBe(winEncoded);
  expect(fileReference(winSlash)).toEqual({ path: winSlash, location: undefined });
  expect(fileReference(winEncoded)).toEqual({ path: winPath, location: undefined });
  expect(fileReference(`file:///${winSlash}`)).toEqual({ path: winSlash, location: undefined });
  expect(classifyLink(winSlash)).toEqual({
    kind: 'file',
    reference: { path: winSlash, location: undefined },
  });
  expect(await resolveLocalRevealPath(winPath, '')).toBe(winPath);
  expect(await resolveLocalRevealPath('src/app.ts', 'C:\\Users\\dev\\repo')).toBe(
    'C:\\Users\\dev\\repo\\src\\app.ts',
  );
  // POSIX paths preserve literal backslashes in directory and file names.
  expect(await resolveLocalRevealPath('shot.png', '/tmp/work\\')).toBe('/tmp/work\\/shot.png');
  expect(await resolveLocalRevealPath('.\\shot.png', '/tmp/work')).toBe('/tmp/work/.\\shot.png');
});
