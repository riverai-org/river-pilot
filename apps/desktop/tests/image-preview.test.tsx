// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { Files, type FileAccess } from '../src/hooks';
import { ImagePreview } from '../src/ImagePreview';
import { LINK_PREFIX } from '../src/linkError';
import { clearDebugErrors, debugErrors } from '../src/report';
import { pinchReplayer, type TouchpadPinch } from '../src/touchpadPinch';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const events = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    events.set(name, listener);
    return () => events.delete(name);
  },
}));

const raw = `${LINK_PREFIX}f80eac92 is not linked to this daemon; add it in Settings → Hosts`;

beforeEach(() => {
  // jsdom lays nothing out, so the enlarged image's pane never changes size.
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
});

const roots: ReturnType<typeof createRoot>[] = [];

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount());
  events.clear();
  document.body.innerHTML = '';
  vi.mocked(invoke).mockReset();
  clearDebugErrors();
});

async function show(readImage: FileAccess['readImage'], src = '/tmp/kind.png') {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  roots.push(root);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: false, readImage }}>
        <ImagePreview src={src} alt="kind mode" host="f80eac92" />
      </Files.Provider>,
    ),
  );
  return container;
}

it('shows a link failure as a placeholder, and loads the image once the host syncs', async () => {
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockRejectedValueOnce(raw)
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const container = await show(readImage);
  const placeholder = container.querySelector('.image-error');
  expect(placeholder?.textContent).toMatch(/kind mode/);
  expect(placeholder?.textContent).toMatch(/offline/);
  expect(container.textContent).not.toContain('not linked');
  expect(container.textContent).not.toContain(LINK_PREFIX.trim());

  await act(async () => events.get('river-pilot-peer-synced')?.({ payload: { host: 'f80eac92' } }));
  expect(readImage).toHaveBeenCalledTimes(2);
  expect(container.querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AAAA');
  expect(container.querySelector('.image-error')).toBeNull();
});

it('retries a failed image on a click, and never shows the raw error', async () => {
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockRejectedValueOnce(
      new Error('reading /tmp/kind.png: No such file or directory (os error 2)'),
    )
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const container = await show(readImage);
  const placeholder = container.querySelector<HTMLElement>('.image-error');
  expect(placeholder?.textContent).toMatch(/kind mode/);
  expect(container.textContent).not.toContain('os error');

  await act(async () => placeholder?.click());
  expect(readImage).toHaveBeenCalledTimes(2);
  expect(container.querySelector('img')).not.toBeNull();
});

it('retries at once when the host synced while the failing load was in flight', async () => {
  let fail: (reason: unknown) => void = () => {};
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockReturnValueOnce(
      new Promise((_resolve, reject) => {
        fail = reject;
      }),
    )
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const container = await show(readImage);
  expect(events.has('river-pilot-peer-synced')).toBe(true);
  await act(async () => events.get('river-pilot-peer-synced')?.({ payload: { host: 'f80eac92' } }));
  await act(async () => fail(raw));
  expect(readImage).toHaveBeenCalledTimes(2);
  expect(container.querySelector('img')).not.toBeNull();
});

it('keeps one fixed-height frame while the image loads, shows, fails and retries', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  let resolve!: (image: { url: string }) => void;
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockImplementationOnce(() => new Promise((done) => (resolve = done)))
    .mockRejectedValueOnce(new Error('reading /tmp/kind.png: gone'));
  const container = await show(readImage);
  const frame = container.querySelector<HTMLElement>('.image-preview > .image-frame')!;
  const height = () => getComputedStyle(frame).height;
  expect(height()).toBe('240px');
  expect(frame.querySelector('[role="status"]')).not.toBeNull();
  await act(async () => resolve({ url: 'data:image/png;base64,AAAA' }));
  expect(container.querySelector('.image-preview > .image-frame')).toBe(frame);
  expect(frame.querySelector('img')).not.toBeNull();
  expect(height()).toBe('240px');
  await act(async () => frame.querySelector('img')!.dispatchEvent(new Event('error')));
  expect(container.querySelector('.image-preview > .image-frame')).toBe(frame);
  expect(frame.querySelector('.image-error')).not.toBeNull();
  expect(height()).toBe('240px');
  style.remove();
});

/** Shows the image at `src` and enlarges it; returns its lightbox. */
async function enlarge(
  src: string,
  { host = null, local = true, cwd }: { host?: string | null; local?: boolean; cwd?: string } = {},
) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local, readImage }}>
        <ImagePreview src={src} alt="chart" cwd={cwd} host={host} />
      </Files.Provider>,
    ),
  );
  await act(async () => container.querySelector<HTMLElement>('.image-thumbnail')!.click());
  const lightbox = document.querySelector<HTMLElement>('dialog.image-lightbox')!;
  const button = (name: string) =>
    [...lightbox.querySelectorAll('button')].find(
      (button) => button.getAttribute('aria-label') === name || button.textContent === name,
    );
  return { lightbox, button, unmount: () => act(async () => root.unmount()) };
}

it('opens an enlarged image file on this machine in its default app', async () => {
  vi.mocked(invoke).mockResolvedValue(undefined);
  const shown = await enlarge('out/base%20models.png', { cwd: '/work/repo' });
  expect(shown.button('Actual size')).toBeDefined();
  await act(async () => shown.button('Open file')!.click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith('open_image_file', {
    path: 'out/base models.png',
    cwd: '/work/repo',
  });
  // The picture stays up: opening it elsewhere does not put it away here.
  expect(document.querySelector('dialog.image-lightbox')).toBe(shown.lightbox);
  await shown.unmount();

  // An absolute path needs no workspace.
  vi.mocked(invoke).mockClear();
  const absolute = await enlarge('/tmp/Chart.PNG');
  await act(async () => absolute.button('Open file')!.click());
  expect(invoke).toHaveBeenCalledExactlyOnceWith('open_image_file', {
    path: '/tmp/Chart.PNG',
    cwd: '',
  });
});

it('offers no file to open for an image that is not an image file on this machine', async () => {
  for (const [src, where] of [
    // On another host: nothing on this machine opens it.
    ['/tmp/kind.png', { host: 'f80eac92' }],
    ['/tmp/kind.png', { local: false }],
    // Not a file.
    ['https://example.com/kind.png', {}],
    ['data:image/png;base64,AAAA', {}],
    // Shown by its bytes, but the system would pick its app by this name.
    ['/tmp/kind.command', {}],
    ['/tmp/kind', {}],
    // SVG is previewed inline, never opened externally in a browser.
    ['/tmp/kind.svg', {}],
  ] as const) {
    const shown = await enlarge(src, where);
    expect(shown.button('Actual size'), src).toBeDefined();
    expect(shown.button('Open file'), src).toBeUndefined();
    await shown.unmount();
    document.body.innerHTML = '';
  }
  expect(invoke).not.toHaveBeenCalled();
});

it('logs a file that would not open to the debug log, and keeps the image shown', async () => {
  vi.mocked(invoke).mockRejectedValue('Opening /tmp/kind.png in its default app: no app');
  const shown = await enlarge('/tmp/kind.png');
  await act(async () => shown.button('Open file')!.click());
  expect(debugErrors().at(-1)).toBe('Opening /tmp/kind.png in its default app: no app');
  expect(shown.lightbox.querySelector('img')).not.toBeNull();
  expect(shown.lightbox.textContent).not.toContain('no app');
});

it('saves an image as its own bytes under its file name, from the corner and the lightbox', async () => {
  vi.mocked(invoke).mockResolvedValue('/Users/me/Downloads/kind.png');
  const shown = await enlarge('/tmp/kind.png');
  const corner = document.querySelector<HTMLElement>('.image-actions [aria-label="Save image"]')!;
  for (const save of [corner, shown.button('Save…')!]) {
    vi.mocked(invoke).mockClear();
    await act(async () => save.click());
    expect(invoke).toHaveBeenCalledExactlyOnceWith('save_file', expect.any(Uint8Array), {
      headers: { 'x-file-name': '"kind.png"' },
    });
    // AAAA is three zero bytes.
    expect([...(vi.mocked(invoke).mock.calls[0][1] as Uint8Array)]).toEqual([0, 0, 0]);
  }
  await shown.unmount();
});

it('offers file actions on a right-click only for an image file on this machine', async () => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const menuItems = () =>
    [...document.querySelectorAll('[role="menu"] [role="menuitem"]')].map(
      (item) => item.textContent,
    );
  for (const [where, expected] of [
    [{}, ['Copy image', 'Save image as…', 'Copy path', 'Reveal in Finder', 'Open in default app']],
    [{ host: 'f80eac92' }, ['Copy image', 'Save image as…']],
  ] as const) {
    const readImage = vi
      .fn<FileAccess['readImage']>()
      .mockResolvedValue({ url: 'data:image/png;base64,AAAA', path: '/tmp/kind.png' });
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    await act(async () =>
      root.render(
        <Files.Provider value={{ local: true, readImage }}>
          <ImagePreview src="/tmp/kind.png" alt="kind" host={'host' in where ? where.host : null} />
        </Files.Provider>,
      ),
    );
    await act(async () =>
      container
        .querySelector('.image-shot')!
        .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 5, clientY: 5 })),
    );
    expect(menuItems()).toEqual(expected);
    await act(async () => root.unmount());
    document.body.innerHTML = '';
  }
});

it('steps through the images of its series with the arrow keys, in one lightbox', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.removeAttribute('open');
  };
  const readImage = vi.fn<FileAccess['readImage']>(async (path) => {
    if (path.includes('missing')) throw new Error(`reading ${path}: gone`);
    return { url: `data:image/png;base64,${btoa(path)}` };
  });
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <div data-image-gallery="">
          <ImagePreview src="/tmp/one.png" alt="one" host={null} />
          <ImagePreview src="/tmp/missing.png" alt="missing" host={null} />
          <ImagePreview src="/tmp/two.png" alt="two" host={null} />
          <ImagePreview src="/tmp/three.png" alt="three" host={null} />
        </div>
        <ImagePreview src="/tmp/elsewhere.png" alt="elsewhere" host={null} />
      </Files.Provider>,
    ),
  );
  const thumbnail = (alt: string) =>
    container.querySelector<HTMLElement>(`.image-thumbnail:has(img[alt="${alt}"])`)!;
  const dialog = () => document.querySelector<HTMLDialogElement>('dialog.image-lightbox[open]');
  const shown = () => ({
    label: dialog()?.getAttribute('aria-label'),
    src: dialog()?.querySelector('.zoom-viewer img')?.getAttribute('src'),
    position: dialog()?.querySelector('.lightbox-steps output')?.textContent,
  });
  const at = (name: string, position: string) => ({
    label: name,
    src: `data:image/png;base64,${btoa(`/tmp/${name}.png`)}`,
    position,
  });
  const press = (key: string, init: KeyboardEventInit = {}) =>
    act(async () => {
      dialog()!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...init }));
    });
  const button = (name: string) =>
    [...dialog()!.querySelectorAll('button')].find(
      (button) => button.getAttribute('aria-label') === name || button.textContent === name,
    )!;

  await act(async () => thumbnail('two').click());
  const lightbox = dialog();
  // The image that failed to load is not part of the series.
  expect(shown()).toEqual(at('two', '2 of 3'));
  await press('ArrowRight');
  expect(shown()).toEqual(at('three', '3 of 3'));
  expect(button('Next image').disabled).toBe(true);
  await press('ArrowRight');
  expect(shown()).toEqual(at('three', '3 of 3'));
  // Shortcuts with modifiers are left alone.
  await press('ArrowLeft', { metaKey: true });
  await press('ArrowLeft', { shiftKey: true });
  expect(shown()).toEqual(at('three', '3 of 3'));
  await press('ArrowLeft');
  await press('ArrowLeft');
  expect(shown()).toEqual(at('one', '1 of 3'));
  expect(button('Previous image').disabled).toBe(true);
  // The header's arrows step too, and each image starts fitted.
  await act(async () => button('Actual size').click());
  await act(async () => button('Next image').click());
  expect(shown()).toEqual(at('two', '2 of 3'));
  expect(button('Actual size')).toBeDefined();
  // One lightbox the whole way: it is not closed and opened again per image.
  expect(dialog()).toBe(lightbox);

  await press('Escape');
  expect(dialog()).toBeNull();

  // An image outside any series has nothing to step to.
  await act(async () => thumbnail('elsewhere').click());
  expect(dialog()?.querySelector('.lightbox-steps')).toBeNull();
  await press('ArrowLeft');
  expect(dialog()?.getAttribute('aria-label')).toBe('elsewhere');
  await act(async () => root.unmount());
});

it('follows its series while open, as images load, arrive and leave', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.removeAttribute('open');
  };
  let loadTwo!: (image: { url: string }) => void;
  const readImage = vi.fn<FileAccess['readImage']>((path) =>
    path.includes('two')
      ? new Promise((done) => (loadTwo = done))
      : Promise.resolve({ url: `data:image/png;base64,${btoa(path)}` }),
  );
  // One file access throughout, as the app provides: a new one reads every image again.
  const files = { local: true, readImage };
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const show = (names: string[]) =>
    act(async () =>
      root.render(
        <Files.Provider value={files}>
          <div data-image-gallery="">
            {names.map((name) => (
              <ImagePreview key={name} src={`/tmp/${name}.png`} alt={name} host={null} />
            ))}
          </div>
        </Files.Provider>,
      ),
    );
  const dialog = () => document.querySelector<HTMLDialogElement>('dialog.image-lightbox[open]');
  const shown = () => [
    dialog()?.getAttribute('aria-label'),
    dialog()?.querySelector('.lightbox-steps output')?.textContent,
  ];
  const press = (key: string) =>
    act(async () => {
      dialog()!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    });
  const next = () => dialog()!.querySelector<HTMLButtonElement>('[aria-label="Next image"]')!;

  await show(['one', 'two']);
  await act(async () => container.querySelector<HTMLElement>('.image-thumbnail')!.click());
  // The second image is still loading: there is nothing to step to yet.
  expect(shown()).toEqual(['one', undefined]);
  await press('ArrowRight');
  expect(shown()).toEqual(['one', undefined]);
  await act(async () => loadTwo({ url: 'data:image/png;base64,AAAA' }));
  expect(shown()).toEqual(['one', '1 of 2']);
  await press('ArrowRight');
  expect(shown()).toEqual(['two', '2 of 2']);
  expect(next().disabled).toBe(true);

  // A newer image arrives: the end of the series moves with it.
  await show(['one', 'two', 'three']);
  expect(shown()).toEqual(['two', '2 of 3']);
  expect(next().disabled).toBe(false);
  await press('ArrowRight');
  expect(shown()).toEqual(['three', '3 of 3']);

  // The image shown leaves the transcript: the lightbox closes with it.
  await show(['one', 'two']);
  expect(dialog()).toBeNull();
  await act(async () => root.unmount());
});

it('keeps nested data-image-gallery strips separate from their enclosing gallery', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.removeAttribute('open');
  };
  const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
    url: `data:image/png;base64,${btoa(path)}`,
  }));
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <div data-image-gallery="">
          <ImagePreview src="/tmp/outer-1.png" alt="outer-1" host={null} />
          <div data-image-gallery="">
            <ImagePreview src="/tmp/inner-1.png" alt="inner-1" host={null} />
            <ImagePreview src="/tmp/inner-2.png" alt="inner-2" host={null} />
          </div>
          <ImagePreview src="/tmp/outer-2.png" alt="outer-2" host={null} />
        </div>
      </Files.Provider>,
    ),
  );
  const thumbnail = (alt: string) =>
    container.querySelector<HTMLElement>(`.image-thumbnail:has(img[alt="${alt}"])`)!;
  const dialog = () => document.querySelector<HTMLDialogElement>('dialog.image-lightbox[open]');
  const shown = () => [
    dialog()?.getAttribute('aria-label'),
    dialog()?.querySelector('.lightbox-steps output')?.textContent,
  ];
  const press = (key: string) =>
    act(async () => {
      dialog()!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    });

  // Opening an image in the outer gallery skips images owned by the nested gallery.
  await act(async () => thumbnail('outer-1').click());
  expect(shown()).toEqual(['outer-1', '1 of 2']);
  await press('ArrowRight');
  expect(shown()).toEqual(['outer-2', '2 of 2']);
  await press('Escape');
  expect(dialog()).toBeNull();

  // Opening an image in the nested gallery steps only within that nested gallery.
  await act(async () => thumbnail('inner-1').click());
  expect(shown()).toEqual(['inner-1', '1 of 2']);
  await press('ArrowRight');
  expect(shown()).toEqual(['inner-2', '2 of 2']);
  await press('Escape');
  expect(dialog()).toBeNull();
  await act(async () => root.unmount());
});

describe('enlarged image', () => {
  /** Each picture's own size, by the name of its file. */
  const sizes: Record<string, { width: number; height: number }> = {
    sheet: { width: 1900, height: 720 },
    mark: { width: 160, height: 96 },
    tall: { width: 400, height: 2000 },
    // A picture that reports no size of its own, as an SVG may.
    bare: { width: 0, height: 0 },
  };
  const url = (name: string) => `data:image/png;base64,${btoa(name)}`;
  const sizeOf = (image: HTMLImageElement) => sizes[atob(image.getAttribute('src')!.split(',')[1])];
  const pane = { width: 1000, height: 600 };
  let frames: FrameRequestCallback[];
  let container: HTMLElement;
  let root: ReturnType<typeof createRoot>;
  let readImage: ReturnType<typeof vi.fn<FileAccess['readImage']>>;

  beforeEach(() => {
    frames = [];
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    vi.stubGlobal('cancelAnimationFrame', () => {});
    HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
      this.setAttribute('open', '');
    };
    HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
      this.removeAttribute('open');
    };
    Element.prototype.setPointerCapture = vi.fn();
    Object.defineProperties(HTMLDivElement.prototype, {
      clientWidth: { get: () => pane.width, configurable: true },
      clientHeight: { get: () => pane.height, configurable: true },
    });
    Object.defineProperties(HTMLImageElement.prototype, {
      complete: { get: () => true, configurable: true },
      naturalWidth: {
        get(this: HTMLImageElement) {
          return sizeOf(this).width;
        },
        configurable: true,
      },
      naturalHeight: {
        get(this: HTMLImageElement) {
          return sizeOf(this).height;
        },
        configurable: true,
      },
    });
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
    for (const property of ['clientWidth', 'clientHeight'])
      delete (HTMLDivElement.prototype as unknown as Record<string, unknown>)[property];
    for (const property of ['complete', 'naturalWidth', 'naturalHeight'])
      delete (HTMLImageElement.prototype as unknown as Record<string, unknown>)[property];
  });

  async function frame() {
    await act(async () => {
      for (const callback of frames.splice(0)) callback(0);
    });
  }
  /** Shows `names` as one series and enlarges the first. */
  async function enlargeFirst(...names: string[]) {
    readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      url: url(path.split('/').pop()!.replace('.png', '')),
    }));
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
    await act(async () =>
      root.render(
        <Files.Provider value={{ local: true, readImage }}>
          <div data-image-gallery="">
            {names.map((name) => (
              <ImagePreview key={name} src={`/tmp/${name}.png`} alt={name} host={null} />
            ))}
          </div>
        </Files.Provider>,
      ),
    );
    await open();
  }
  async function open() {
    await act(async () => container.querySelector<HTMLElement>('.image-thumbnail')!.click());
    await frame();
  }
  const dialog = () => document.querySelector<HTMLDialogElement>('dialog.image-lightbox[open]')!;
  const viewer = () => dialog().querySelector<HTMLElement>('.zoom-viewer')!;
  const image = () => viewer().querySelector<HTMLImageElement>('img')!;
  const showing = () => dialog().getAttribute('aria-label');
  /** Where the image is laid out in its pane, and at what scale of its own size. */
  const placed = () => {
    const style = image().style;
    const [x, y] = /translate\((-?[\d.e-]+)px, (-?[\d.e-]+)px\)/
      .exec(style.transform)!
      .slice(1)
      .map(Number);
    const width = parseFloat(style.width);
    // Rounded to a thousandth of a pixel, past which a difference is only arithmetic.
    const round = (value: number) => Math.round(value * 1000) / 1000 + 0;
    return {
      x: round(x),
      y: round(y),
      width: round(width),
      height: round(parseFloat(style.height)),
      scale: width / sizeOf(image()).width,
    };
  };
  const fitted = () => dialog().querySelector('[title^="Fit"]')!.getAttribute('aria-pressed');
  /** The point of the picture, in its own pixels, under a point of the pane. */
  const under = (at: { clientX: number; clientY: number }) => {
    const { x, y, scale } = placed();
    return { x: (at.clientX - x) / scale, y: (at.clientY - y) / scale };
  };
  async function send<T extends Event>(event: T, target: EventTarget = viewer()) {
    await act(async () => {
      target.dispatchEvent(event);
    });
    await frame();
    return event;
  }
  function input<T extends Event>(event: T, fields: Record<string, unknown>) {
    for (const [name, value] of Object.entries(fields))
      Object.defineProperty(event, name, { value });
    return event;
  }
  const wheel = (init: WheelEventInit) =>
    send(new WheelEvent('wheel', { bubbles: true, cancelable: true, ...init }));
  const gesture = (type: string, fields: Record<string, unknown>) =>
    send(input(new Event(type, { bubbles: true, cancelable: true }), fields));
  const pointer = (type: string, fields: Record<string, unknown>) =>
    send(
      input(new MouseEvent(type, { bubbles: true, cancelable: true }), {
        pointerType: 'mouse',
        button: 0,
        pointerId: 1,
        ...fields,
      }),
    );
  const press = (key: string) =>
    send(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }), dialog());
  async function click(label: string) {
    await act(async () =>
      dialog().querySelector<HTMLElement>(`[aria-label="${label}"], [title^="${label}"]`)!.click(),
    );
    await frame();
  }
  /** One slow notch of a mouse wheel on a Mac, in the pixels WebKit reports. */
  const NOTCH = 4.000244140625;

  it('opens fitted to its pane, and never larger than its own size', async () => {
    await enlargeFirst('sheet', 'mark');
    const scale = 1000 / 1900;
    expect(placed().scale).toBeCloseTo(scale);
    expect(placed().x).toBeCloseTo(0);
    expect(placed().y).toBeCloseTo((600 - 720 * scale) / 2);
    expect(fitted()).toBe('true');

    // A picture smaller than the pane is not blown up to fill it.
    await click('Next image');
    expect(placed()).toEqual({ x: 420, y: 252, width: 160, height: 96, scale: 1 });
    expect(fitted()).toBe('true');
  });

  it('shows a picture that reports no size of its own, at the size CSS gives one', async () => {
    await enlargeFirst('bare');
    expect(image().hasAttribute('data-placed')).toBe(true);
    expect([image().style.width, image().style.height]).toEqual(['300px', '150px']);
    expect(fitted()).toBe('true');
    // It zooms like any other.
    await wheel({ deltaY: -12 * NOTCH, clientX: 500, clientY: 300 });
    expect(parseFloat(image().style.width)).toBeGreaterThan(300);
    expect(parseFloat(image().style.height) / parseFloat(image().style.width)).toBeCloseTo(0.5);
    expect(fitted()).toBe('false');
  });

  it('zooms toward the pointer with a mouse wheel, a pinch and Ctrl+scroll', async () => {
    await enlargeFirst('sheet');
    const at = { clientX: 700, clientY: 300 };
    const fit = placed().scale;

    // Twelve notches in one turn of the wheel: the picture now outgrows the pane both ways.
    const turned = await wheel({ deltaY: -12 * NOTCH, ...at });
    const before = under(at);
    expect(placed().scale).toBeCloseTo(fit * Math.exp(0.12 * NOTCH));
    expect(fitted()).toBe('false');
    expect(turned.defaultPrevented).toBe(true);

    await wheel({ deltaY: -3 * NOTCH, ...at });
    expect(placed().scale).toBeCloseTo(fit * Math.exp(0.15 * NOTCH));
    expect(under(at).x).toBeCloseTo(before.x);
    expect(under(at).y).toBeCloseTo(before.y);
    // Turning it back zooms out, around the same point.
    await wheel({ deltaY: 3 * NOTCH, ...at });
    expect(placed().scale).toBeCloseTo(fit * Math.exp(0.12 * NOTCH));
    expect(under(at).x).toBeCloseTo(before.x);

    // A trackpad pinch, as WebKit reports it: the scale since the fingers came down.
    const pinched = placed().scale;
    const start = await gesture('gesturestart', { scale: 1, ...at });
    const change = await gesture('gesturechange', { scale: 1.5, ...at });
    await gesture('gestureend', { scale: 1.5, ...at });
    expect(placed().scale).toBeCloseTo(pinched * 1.5);
    expect(under(at).x).toBeCloseTo(before.x);
    expect(under(at).y).toBeCloseTo(before.y);
    expect([start.defaultPrevented, change.defaultPrevented]).toEqual([true, true]);

    // The same pinch as Chromium reports it, and a scroll with Ctrl or Cmd held.
    const held = await wheel({ deltaY: -10, ctrlKey: true, ...at });
    expect(placed().scale).toBeCloseTo(pinched * 1.5 * Math.exp(0.1));
    expect(under(at).x).toBeCloseTo(before.x);
    expect(held.defaultPrevented).toBe(true);
    await wheel({ deltaY: 10, metaKey: true, ...at });
    expect(placed().scale).toBeCloseTo(pinched * 1.5);
  });

  it('zooms toward the pointer with a Linux touchpad pinch, as the host forwards it', async () => {
    await enlargeFirst('sheet');
    const at = { x: 700, y: 300 };
    const before = under({ clientX: at.x, clientY: at.y });
    const scale = placed().scale;
    // jsdom lays nothing out, so the element under the pointer is the image;
    // the web view is as wide as the page, so its pixels are CSS pixels.
    const replay = pinchReplayer(
      () => image(),
      () => 1000,
    );
    const pinch = async (phase: TouchpadPinch['phase'], by: number) => {
      await act(async () => replay({ phase, scale: by, ...at, width: 1000 }));
      await frame();
    };
    await pinch('begin', 1);
    await pinch('update', 1.25);
    await pinch('update', 1.5);
    await pinch('end', 1.5);
    expect(placed().scale).toBeCloseTo(scale * 1.5);
    expect(under({ clientX: at.x, clientY: at.y }).x).toBeCloseTo(before.x);
    expect(under({ clientX: at.x, clientY: at.y }).y).toBeCloseTo(before.y);
    expect(fitted()).toBe('false');
  });

  it('finishes a Linux touchpad pinch over an image the viewer replaced mid-pinch', async () => {
    await enlargeFirst('sheet', 'mark');
    const at = { x: 500, y: 300, width: 1000 };
    const replay = pinchReplayer(
      () => image(),
      () => 1000,
    );
    await act(async () => replay({ phase: 'begin', scale: 1, ...at }));
    await click('Next image');
    await act(async () => replay({ phase: 'end', scale: 1.2, ...at }));
    await frame();
    // The pinch ended, so Ctrl and the wheel zoom again.
    const scale = placed().scale;
    await wheel({ deltaY: -10, ctrlKey: true, clientX: at.x, clientY: at.y });
    expect(placed().scale).toBeCloseTo(scale * Math.exp(0.1));
  });

  it('pans with a two-finger scroll and a drag, as far as the edges', async () => {
    await enlargeFirst('sheet');
    await click('Actual size');
    // 1900 by 720 in a pane of 1000 by 600, centered.
    expect(placed()).toEqual({ x: -450, y: -60, width: 1900, height: 720, scale: 1 });

    const scrolled = await wheel({ deltaX: 30, deltaY: 20 });
    expect(placed()).toMatchObject({ x: -480, y: -80, scale: 1 });
    expect(scrolled.defaultPrevented).toBe(true);
    // Whole pixels straight down are a scroll too, not a turn of a wheel.
    await wheel({ deltaY: 12 });
    expect(placed()).toMatchObject({ x: -480, y: -92, scale: 1 });

    await pointer('pointerdown', { clientX: 500, clientY: 300 });
    expect(viewer().hasAttribute('data-dragging')).toBe(true);
    await pointer('pointermove', { clientX: 540, clientY: 310 });
    await pointer('pointerup', { clientX: 540, clientY: 310 });
    expect(viewer().hasAttribute('data-dragging')).toBe(false);
    expect(placed()).toMatchObject({ x: -440, y: -82, scale: 1 });

    // No empty space past an edge: the far corner stops in the pane's corner.
    await wheel({ deltaX: 5000, deltaY: 5000 });
    expect(placed()).toMatchObject({ x: 1000 - 1900, y: 600 - 720 });
    await wheel({ deltaX: -9000, deltaY: -9000 });
    expect(placed()).toMatchObject({ x: 0, y: 0 });
  });

  it('starts every image fitted: the next one, the one before, and one opened again', async () => {
    await enlargeFirst('sheet', 'mark');
    const fit = placed();
    await wheel({ deltaY: -20 * NOTCH, clientX: 100, clientY: 100 });
    expect(placed().scale).toBeGreaterThan(fit.scale * 2);

    await click('Next image');
    expect(showing()).toBe('mark');
    expect(placed()).toEqual({ x: 420, y: 252, width: 160, height: 96, scale: 1 });
    await click('Zoom in');
    await click('Zoom in');
    expect(placed().scale).toBeCloseTo(1.5625);

    await click('Previous image');
    expect(showing()).toBe('sheet');
    expect(placed()).toEqual(fit);
    expect(fitted()).toBe('true');

    await click('Zoom in');
    expect(placed().scale).toBeGreaterThan(fit.scale);
    await press('Escape');
    expect(document.querySelector('dialog.image-lightbox')).toBeNull();
    await open();
    expect(placed()).toEqual(fit);
  });

  it('pans a zoomed image with the arrow keys, and steps with them once nothing is cut off', async () => {
    await enlargeFirst('sheet', 'tall');
    // Fitted, there is nothing to pan to: the arrows browse.
    await press('ArrowRight');
    expect(showing()).toBe('tall');
    await press('ArrowLeft');
    expect(showing()).toBe('sheet');

    await press('1');
    expect(placed()).toMatchObject({ x: -450, scale: 1 });
    await press('ArrowRight');
    expect(showing()).toBe('sheet');
    expect(placed().x).toBe(-510);
    await press('ArrowLeft');
    await press('ArrowDown');
    expect(placed()).toMatchObject({ x: -450, y: -120 });

    await press('0');
    expect(fitted()).toBe('true');
    await press('ArrowRight');
    expect(showing()).toBe('tall');
    // Cut off above and below only: up and down pan, left and right still browse.
    await press('1');
    expect(placed()).toEqual({ x: 300, y: -700, width: 400, height: 2000, scale: 1 });
    await press('ArrowDown');
    expect(placed().y).toBe(-760);
    await press('ArrowLeft');
    expect(showing()).toBe('sheet');
    expect(fitted()).toBe('true');
  });

  it('zooms and pans the picture it has: nothing is read or loaded again', async () => {
    await enlargeFirst('sheet');
    const shown = image();
    const src = shown.getAttribute('src');
    readImage.mockClear();
    await wheel({ deltaY: -12 * NOTCH, clientX: 500, clientY: 300 });
    await wheel({ deltaX: 40, deltaY: 25 });
    await click('Zoom in');
    await click('Actual size');
    await click('Fit');
    // The same element with the same source: an animation plays on through every step.
    expect(image()).toBe(shown);
    expect(shown.getAttribute('src')).toBe(src);
    expect(readImage).not.toHaveBeenCalled();
  });
});

it("gives an image's frame the image's own height, and keeps it while the image loads again", async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  let resolve!: (image: { url: string }) => void;
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValueOnce({ url: 'data:image/png;base64,AAAA' })
    .mockImplementationOnce(() => new Promise((done) => (resolve = done)));
  const sized = (frame: HTMLElement) => ({
    sized: frame.hasAttribute('data-sized'),
    height: getComputedStyle(frame).height,
    width: frame.style.getPropertyValue('--image-width'),
    tall: frame.style.getPropertyValue('--image-height'),
  });
  const whole = { sized: false, height: '240px', width: '', tall: '' };
  const wide = { sized: true, height: 'auto', width: '1698', tall: '394' };

  // Shown, but of no known size yet: the whole frame.
  const first = await show(readImage, '/tmp/wide.png');
  const frame = first.querySelector<HTMLElement>('.image-preview > .image-frame')!;
  const picture = frame.querySelector('img')!;
  expect(sized(frame)).toEqual(whole);
  Object.defineProperty(picture, 'naturalWidth', { value: 1698 });
  Object.defineProperty(picture, 'naturalHeight', { value: 394 });
  await act(async () => picture.dispatchEvent(new Event('load')));
  expect(first.querySelector('.image-preview > .image-frame')).toBe(frame);
  expect(sized(frame)).toEqual(wide);
  // An image that stops decoding gives the frame back to its placeholder.
  await act(async () => picture.dispatchEvent(new Event('error')));
  expect(frame.querySelector('.image-error')).not.toBeNull();
  expect(sized(frame)).toEqual(whole);

  // The same image shown again has that height while it is read, and keeps it once shown.
  const again = await show(readImage, '/tmp/wide.png');
  const next = again.querySelector<HTMLElement>('.image-preview > .image-frame')!;
  expect(next.querySelector('[role="status"]')).not.toBeNull();
  expect(sized(next)).toEqual(wide);
  await act(async () => resolve({ url: 'data:image/png;base64,AAAA' }));
  expect(again.querySelector('.image-preview > .image-frame')).toBe(next);
  expect(next.querySelector('img')).not.toBeNull();
  expect(sized(next)).toEqual(wide);
  style.remove();
});

it('keeps the size of the image a preview shows when the file it came from changes', async () => {
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValueOnce({ url: 'data:image/png;base64,AAAA' })
    .mockResolvedValueOnce({ url: 'data:image/png;base64,AAAA' })
    .mockResolvedValue({ url: 'data:image/png;base64,BBBB' });
  const decode = async (container: HTMLElement, width: number, height: number) => {
    const picture = container.querySelector('img')!;
    Object.defineProperty(picture, 'naturalWidth', { value: width });
    Object.defineProperty(picture, 'naturalHeight', { value: height });
    await act(async () => picture.dispatchEvent(new Event('load')));
  };
  const size = (container: HTMLElement) => {
    const frame = container.querySelector<HTMLElement>('.image-preview > .image-frame')!;
    return ['--image-width', '--image-height'].map((name) => frame.style.getPropertyValue(name));
  };
  const first = await show(readImage, '/tmp/changing.png');
  await decode(first, 1698, 394);
  // The same picture again: the size it decodes to is the remembered one.
  const second = await show(readImage, '/tmp/changing.png');
  await decode(second, 1698, 394);
  // The file is written anew, and a third preview reads and decodes the new picture.
  const third = await show(readImage, '/tmp/changing.png');
  await decode(third, 800, 800);
  expect(size(third)).toEqual(['800', '800']);
  // The earlier previews still show the old picture, and render again at its size.
  for (const earlier of [first, second]) {
    await act(async () =>
      earlier
        .querySelector('.image-shot')!
        .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })),
    );
    // Its menu opened, so it rendered again.
    expect(document.querySelector('[role="menuitem"]')).not.toBeNull();
    expect(size(earlier)).toEqual(['1698', '394']);
  }
});

it('loads absolute Windows paths without cwd and uses only the filename in labels', async () => {
  const winPath = 'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png';
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockRejectedValueOnce(new Error('not found'))
    .mockResolvedValue({ path: winPath, url: 'data:image/png;base64,AAAA' });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <ImagePreview src={winPath} alt="File menu" host={null} />
      </Files.Provider>,
    ),
  );
  expect(readImage).toHaveBeenCalledWith(winPath, '', null);
  const placeholder = container.querySelector<HTMLElement>('.image-error');
  expect(placeholder?.textContent).toBe(
    'Could not display File menu (rp-win-real-menu.png). Click to try again.',
  );

  await act(async () => placeholder?.click());
  expect(readImage).toHaveBeenCalledTimes(2);
  expect(container.querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AAAA');
  await act(async () => root.unmount());
});

it('still requires cwd for relative Windows paths', async () => {
  const readImage = vi.fn<FileAccess['readImage']>();
  const container = await show(readImage, 'out%5Cchart.png');
  expect(readImage).not.toHaveBeenCalled();
  expect(container.querySelector('.image-error')).not.toBeNull();
});

it('loads home-relative image paths on macOS, Linux, and Windows without cwd', async () => {
  for (const [src, expected] of [
    ['~/Desktop/shot.png', '~/Desktop/shot.png'],
    ['~%5CPictures%5Cshot.png', '~\\Pictures\\shot.png'],
  ]) {
    const readImage = vi
      .fn<FileAccess['readImage']>()
      .mockResolvedValue({ path: expected, url: 'data:image/png;base64,AAAA' });
    const container = await show(readImage, src);
    expect(readImage).toHaveBeenCalledWith(expected, '', 'f80eac92');
    expect(container.querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AAAA');
  }
});
