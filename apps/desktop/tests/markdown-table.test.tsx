// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';

const table = '| Rack | Nodes | Result |\n| --- | --- | --- |\n| r113 | np-88 | held |';

let container: HTMLDivElement;
let root: Root;
let resize: () => void;
let frames: Map<number, FrameRequestCallback>;
let widths: { scroll: number; client: number };
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // Every observer hears a resize: an enlarged image watches its pane as a table does.
  const observers = new Set<() => void>();
  resize = () => observers.forEach((callback) => callback());
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private readonly callback: () => void) {
        observers.add(callback);
      }
      observe() {}
      disconnect() {
        observers.delete(this.callback);
      }
    },
  );
  frames = new Map();
  let nextFrame = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    frames.set(++nextFrame, callback);
    return nextFrame;
  });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  widths = { scroll: 400, client: 400 };
  Object.defineProperties(HTMLDivElement.prototype, {
    scrollWidth: { get: () => widths.scroll, configurable: true },
    clientWidth: { get: () => widths.client, configurable: true },
  });
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('offers to expand a table only while it overflows its region', async () => {
  await act(async () => root.render(<Markdown text={table} />));
  expect(container.querySelector('.markdown-table table')).not.toBeNull();
  expect(container.querySelector('.expand-table')).toBeNull();
  expect(container.querySelector('.markdown-table-tools')?.textContent).not.toContain(
    'Scroll horizontally',
  );

  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  const expand = container.querySelector<HTMLButtonElement>('.expand-table');
  expect(expand?.getAttribute('aria-label')).toBe('Expand table');
  expect(expand?.textContent).toContain('Expand table');
  expect(container.querySelector('.markdown-table-tools')?.textContent).toContain(
    'Scroll horizontally',
  );
  expect(container.querySelector('.markdown-table-block')?.classList).toContain('is-overflowing');

  await act(async () => expand!.click());
  const dialog = document.querySelector<HTMLDialogElement>('dialog.table-lightbox');
  expect(dialog).not.toBeNull();
  expect(dialog!.showModal).toHaveBeenCalled();
  expect(dialog!.querySelectorAll('th')).toHaveLength(3);
  expect(dialog!.querySelector('td')?.textContent).toBe('r113');

  await act(async () =>
    dialog!.querySelector<HTMLButtonElement>('[aria-label="Close table"]')!.click(),
  );
  expect(document.querySelector('dialog.table-lightbox')).toBeNull();

  widths = { scroll: 400, client: 400 };
  await act(async () => resize());
  expect(container.querySelector('.expand-table')).toBeNull();
});

it('gives Escape to the topmost lightbox when an image opens inside an expanded table', async () => {
  const image = `| Chart |\n| --- |\n| ![Chart](data:image/png;base64,AAAA) |`;
  await act(async () => root.render(<Markdown text={image} />));
  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  await act(async () => container.querySelector<HTMLButtonElement>('.expand-table')!.click());
  const table = document.querySelector<HTMLDialogElement>('dialog.table-lightbox')!;
  table.setAttribute('open', '');
  // jsdom lays nothing out; the image lightbox covers the table's box.
  stubBox(table, { left: 24, top: 24, width: 800, height: 600 });
  await act(async () => table.querySelector<HTMLButtonElement>('.image-thumbnail')!.click());
  const picture = document.querySelector<HTMLDialogElement>('dialog.image-lightbox')!;
  picture.setAttribute('open', '');

  const escape = () =>
    act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
  await escape();
  expect(document.querySelector('dialog.image-lightbox')).toBeNull();
  expect(document.querySelector('dialog.table-lightbox')).not.toBeNull();
  await escape();
  expect(document.querySelector('dialog.table-lightbox')).toBeNull();
});

function stubBox(
  element: Element,
  box: { left: number; top: number; width: number; height: number },
) {
  element.getBoundingClientRect = () => DOMRect.fromRect({ x: box.left, y: box.top, ...box });
}

async function frame() {
  const pending = [...frames.values()];
  frames.clear();
  await act(async () => pending.forEach((callback) => callback(performance.now())));
}

function geometry(dialog: HTMLDialogElement) {
  const { left, top, width, height } = dialog.style;
  return { left, top, width, height };
}

it('expands a table over the pane that holds it and follows the pane as it moves or resizes', async () => {
  await act(async () =>
    root.render(
      <section data-lightbox-scope="">
        <Markdown text={table} />
      </section>,
    ),
  );
  const pane = container.querySelector('section')!;
  stubBox(pane, { left: 300, top: 40, width: 900, height: 700 });
  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  await act(async () => container.querySelector<HTMLButtonElement>('.expand-table')!.click());
  const dialog = document.querySelector<HTMLDialogElement>('dialog.table-lightbox')!;
  expect(dialog.hasAttribute('data-bounded')).toBe(true);
  expect(geometry(dialog)).toEqual({ left: '312px', top: '52px', width: '876px', height: '676px' });

  stubBox(pane, { left: 200, top: 40, width: 600, height: 500 });
  await frame();
  expect(geometry(dialog)).toEqual({ left: '212px', top: '52px', width: '576px', height: '476px' });

  // Mirroring the layout moves the pane without resizing it.
  stubBox(pane, { left: 0, top: 40, width: 600, height: 500 });
  await frame();
  expect(geometry(dialog)).toEqual({ left: '12px', top: '52px', width: '576px', height: '476px' });
});

it('closes a lightbox whose pane is hidden instead of leaving an empty modal', async () => {
  await act(async () =>
    root.render(
      <section data-lightbox-scope="">
        <Markdown text={table} />
      </section>,
    ),
  );
  const pane = container.querySelector('section')!;
  stubBox(pane, { left: 300, top: 40, width: 900, height: 700 });
  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  await act(async () => container.querySelector<HTMLButtonElement>('.expand-table')!.click());
  expect(document.querySelector('dialog.table-lightbox')).not.toBeNull();

  stubBox(pane, { left: 0, top: 0, width: 0, height: 0 });
  await frame();
  expect(document.querySelector('dialog.table-lightbox')).toBeNull();
  expect(frames.size).toBe(0);
});

it('expands a table outside any pane to the whole window', async () => {
  await act(async () => root.render(<Markdown text={table} />));
  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  await act(async () => container.querySelector<HTMLButtonElement>('.expand-table')!.click());
  const dialog = document.querySelector<HTMLDialogElement>('dialog.table-lightbox')!;
  expect(dialog.hasAttribute('data-bounded')).toBe(false);
  expect(geometry(dialog)).toEqual({ left: '', top: '', width: '', height: '' });
});

it('enlarges an image over its pane, and inside the expanded table that holds it', async () => {
  const image = 'data:image/png;base64,AAAA';
  await act(async () =>
    root.render(
      <section data-lightbox-scope="">
        <Markdown text={`![Chart](${image})\n\n| Chart |\n| --- |\n| ![Chart](${image}) |`} />
      </section>,
    ),
  );
  stubBox(container.querySelector('section')!, { left: 300, top: 40, width: 900, height: 700 });
  await act(async () => container.querySelector<HTMLButtonElement>('.image-thumbnail')!.click());
  const alone = document.querySelector<HTMLDialogElement>('dialog.image-lightbox')!;
  expect(geometry(alone)).toEqual({ left: '312px', top: '52px', width: '876px', height: '676px' });
  await act(async () =>
    alone.querySelector<HTMLButtonElement>('[aria-label="Close image preview"]')!.click(),
  );

  widths = { scroll: 900, client: 400 };
  await act(async () => resize());
  await act(async () => container.querySelector<HTMLButtonElement>('.expand-table')!.click());
  const expanded = document.querySelector<HTMLDialogElement>('dialog.table-lightbox')!;
  stubBox(expanded, { left: 312, top: 52, width: 876, height: 676 });
  await act(async () => expanded.querySelector<HTMLButtonElement>('.image-thumbnail')!.click());
  const nested = document.querySelector<HTMLDialogElement>('dialog.image-lightbox')!;
  expect(geometry(nested)).toEqual({ left: '324px', top: '64px', width: '852px', height: '652px' });
});
