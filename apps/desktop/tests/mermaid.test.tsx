// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';
import { copyText } from '../src/clipboard';
import { renderDiagram } from '../src/mermaidRenderer';

vi.mock('../src/clipboard', () => ({ copyText: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/mermaidRenderer', () => ({ renderDiagram: vi.fn() }));

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  vi.mocked(renderDiagram).mockResolvedValue('<svg><text>Diagram</text></svg>');
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete document.documentElement.dataset.theme;
  vi.useRealTimers();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function render(source: string) {
  await act(async () => root.render(<Markdown text={`\`\`\`mermaid\n${source}\n\`\`\``} />));
}
async function settle() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(150);
    await vi.dynamicImportSettled();
  });
}

it('renders a diagram and copies its source rather than SVG labels', async () => {
  await render('graph TD; A --> B');
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  await settle();
  expect(container.querySelector('img[src^="data:image/svg+xml"]')).not.toBeNull();
  expect(container.querySelector('pre')).toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('.copy-code')!.click());
  expect(copyText).toHaveBeenCalledWith('graph TD; A --> B\n');
});

it('rerenders when the app theme changes', async () => {
  await render('sequenceDiagram\nA->>B: Hello');
  await settle();
  expect(renderDiagram).toHaveBeenLastCalledWith(expect.any(String), false, expect.any(Function));
  await act(async () => {
    document.documentElement.dataset.theme = 'dark';
  });
  await settle();
  expect(renderDiagram).toHaveBeenLastCalledWith(expect.any(String), true, expect.any(Function));
  await act(async () => {
    document.documentElement.dataset.theme = 'light';
  });
  expect(container.querySelector('pre, [role="status"]')).toBeNull();
  await settle();
  expect(renderDiagram).toHaveBeenCalledTimes(2);
});

it('coalesces streamed updates and ignores stale render results', async () => {
  let resolve: (svg: string) => void = () => {};
  vi.mocked(renderDiagram).mockReturnValueOnce(
    new Promise((done) => {
      resolve = done;
    }),
  );
  await render('graph TD; Before --> After');
  await settle();
  const active = vi.mocked(renderDiagram).mock.calls[0][2];
  await render('graph TD; C -->');
  await render('graph TD; C --> D');
  expect(active()).toBe(false);
  await act(async () => resolve('<svg><text>Stale</text></svg>'));
  expect(container.textContent).not.toContain('Stale');
  await settle();
  expect(renderDiagram).toHaveBeenCalledTimes(2);
  expect(renderDiagram).toHaveBeenLastCalledWith(
    'graph TD; C --> D\n',
    false,
    expect.any(Function),
  );
});

it('shows the source and error, then recovers after an edit', async () => {
  vi.mocked(renderDiagram).mockRejectedValueOnce(new Error('Invalid diagram syntax'));
  await render('invalid diagram');
  await settle();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Invalid diagram syntax',
  );
  expect(container.querySelector('pre code')?.textContent).toBe('invalid diagram\n');
  await render('graph TD; Valid --> Recovered');
  await settle();
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(container.querySelector('img[src^="data:image/svg+xml"]')).not.toBeNull();
});

it('restores a completed diagram immediately after remount without rerendering it', async () => {
  const source = 'graph TD; Reopen --> Ready';
  await render(source);
  await settle();
  const src = container.querySelector('img')?.getAttribute('src');
  await act(async () => root.render(null));
  await render(source);
  expect(container.querySelector('img')?.getAttribute('src')).toBe(src);
  expect(container.querySelector('pre, [role="status"]')).toBeNull();
  await settle();
  expect(renderDiagram).toHaveBeenCalledTimes(1);
});

it('bounds retained renders and keeps recently reopened diagrams', async () => {
  const source = 'graph TD; Keep --> Recent';
  await render(source);
  await settle();
  for (let i = 0; i < 63; i++) {
    await render(`graph TD; Entry${i} --> End`);
    await settle();
  }
  await render(source);
  await settle();
  await render('graph TD; New --> Entry');
  await settle();
  const count = vi.mocked(renderDiagram).mock.calls.length;
  await render(source);
  expect(container.querySelector('pre, [role="status"]')).toBeNull();
  await settle();
  expect(renderDiagram).toHaveBeenCalledTimes(count);
  const shown = container.querySelector('img')?.getAttribute('src');
  await render('graph TD; Entry0 --> End');
  expect(container.querySelector('img')?.getAttribute('src')).toBe(shown);
  await settle();
  expect(renderDiagram).toHaveBeenCalledTimes(count + 1);
});

it('does not render cancelled work after unmount', async () => {
  await render('graph TD; Cancelled --> Work');
  await act(async () => root.render(null));
  await settle();
  expect(renderDiagram).not.toHaveBeenCalled();
});

it('keeps one fixed-height box from the first frame, and the last diagram while an edit renders', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  vi.mocked(renderDiagram)
    .mockResolvedValueOnce('<svg><text>First</text></svg>')
    .mockResolvedValueOnce('<svg><text>Second</text></svg>');
  await render('graph TD; Fixed --> Box');
  const box = container.querySelector<HTMLElement>('.mermaid-diagram')!;
  expect(getComputedStyle(box).height).toBe('320px');
  expect(box.tabIndex).toBe(0);
  expect([box.getAttribute('role'), box.getAttribute('aria-label')]).toEqual([
    'region',
    'Mermaid diagram',
  ]);
  expect(box.querySelector('pre')).toBeNull();
  await settle();
  expect(container.querySelector('.mermaid-diagram')).toBe(box);
  expect(getComputedStyle(box).height).toBe('320px');
  const first = box.querySelector('img')!.getAttribute('src');
  await render('graph TD; Fixed --> Box --> Grown');
  expect(container.querySelector('.mermaid-diagram')).toBe(box);
  expect(box.querySelector('img')?.getAttribute('src')).toBe(first);
  expect(box.querySelector('pre, [role="status"]')).toBeNull();
  await settle();
  expect(box.querySelector('img')?.getAttribute('src')).not.toBe(first);
  style.remove();
});

describe('expanded diagram', () => {
  const diagram = (label: string) =>
    `<svg width="500" height="300" viewBox="0 0 500 300"><text>${label}</text></svg>`;
  let frames: FrameRequestCallback[];
  let resize: () => void;
  let pane: { width: number; height: number };
  beforeEach(() => {
    frames = [];
    pane = { width: 1000, height: 600 };
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    vi.stubGlobal('cancelAnimationFrame', () => {});
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(callback: () => void) {
          resize = callback;
        }
        observe() {}
        disconnect() {}
      },
    );
    HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
      this.open = true;
    };
    HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
      this.open = false;
    };
    Element.prototype.setPointerCapture = vi.fn();
    Object.defineProperties(HTMLDivElement.prototype, {
      clientWidth: { get: () => pane.width, configurable: true },
      clientHeight: { get: () => pane.height, configurable: true },
    });
    Object.defineProperties(HTMLImageElement.prototype, {
      complete: { get: () => true, configurable: true },
      // WebKit reports an SVG image's laid-out size here, not its own.
      naturalWidth: { get: () => 1000, configurable: true },
      naturalHeight: { get: () => 600, configurable: true },
    });
    vi.mocked(renderDiagram).mockResolvedValue(diagram('Diagram'));
  });
  afterEach(() => {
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
  const dialog = () => document.querySelector<HTMLDialogElement>('dialog.diagram-lightbox');
  const image = () => dialog()!.querySelector<HTMLImageElement>('.zoom-viewer img')!;
  const viewer = () => dialog()!.querySelector<HTMLElement>('.zoom-viewer')!;
  const percent = () => dialog()!.querySelector('.zoom-percent')!.textContent;
  const placed = () => {
    const style = image().style;
    const [x, y] = /translate\((-?[\d.]+)px, (-?[\d.]+)px\)/
      .exec(style.transform)!
      .slice(1)
      .map(Number);
    return { width: parseFloat(style.width), height: parseFloat(style.height), x, y };
  };
  let source = '';
  async function expand() {
    // Rendered diagrams are cached across tests, so each test draws its own.
    source = `graph LR; Wide --> Diagram${randomUUID().slice(0, 8)}`;
    await render(source);
    await settle();
    await act(async () => container.querySelector<HTMLButtonElement>('.expand-diagram')!.click());
    await frame();
  }
  async function dispatch(target: EventTarget, event: Event) {
    await act(async () => {
      target.dispatchEvent(event);
    });
    await frame();
  }
  function input<T extends Event>(event: T, fields: Record<string, unknown>) {
    for (const [name, value] of Object.entries(fields))
      Object.defineProperty(event, name, { value });
    return event;
  }
  const pointer = (type: string, fields: Record<string, unknown>) =>
    input(new MouseEvent(type, { bubbles: true, cancelable: true }), {
      pointerType: 'mouse',
      button: 0,
      ...fields,
    });
  const key = (key: string, init: KeyboardEventInit = {}) =>
    new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  async function click(label: string) {
    await act(async () =>
      dialog()!
        .querySelector<HTMLButtonElement>(
          `.zoom-controls [aria-label="${label}"], .zoom-controls [title^="${label}"]`,
        )!
        .click(),
    );
    await frame();
  }

  it('offers the button only for a rendered diagram and opens it fitted to the pane', async () => {
    vi.mocked(renderDiagram).mockRejectedValueOnce(new Error('Invalid diagram syntax'));
    await render('invalid diagram');
    expect(container.querySelector('.expand-diagram')).toBeNull();
    await settle();
    expect(container.querySelector('.expand-diagram')).toBeNull();

    await expand();
    const inline = container.querySelector('.mermaid-diagram img')!.getAttribute('src');
    expect(image().getAttribute('src')).toBe(inline);
    expect(image().hasAttribute('data-placed')).toBe(true);
    expect(percent()).toBe('200%');
    expect(placed()).toEqual({ width: 1000, height: 600, x: 0, y: 0 });
    expect(dialog()!.querySelector('[title^="Fit"]')!.getAttribute('aria-pressed')).toBe('true');

    pane = { width: 500, height: 600 };
    await act(async () => resize());
    await frame();
    expect(percent()).toBe('100%');
    expect(placed()).toEqual({ width: 500, height: 300, x: 0, y: 150 });
  });

  it('zooms with the toolbar and plain keys, and leaves modified keys to UI zoom', async () => {
    await expand();
    await click('Zoom in');
    expect(percent()).toBe('250%');
    expect(dialog()!.querySelector('[title^="Fit"]')!.getAttribute('aria-pressed')).toBe('false');
    await click('Actual size');
    expect(percent()).toBe('100%');
    expect(placed()).toEqual({ width: 500, height: 300, x: 250, y: 150 });
    await click('Zoom out');
    expect(percent()).toBe('80%');
    await click('Fit');
    expect(percent()).toBe('200%');

    await dispatch(viewer(), key('+'));
    expect(percent()).toBe('250%');
    await dispatch(viewer(), key('-'));
    expect(percent()).toBe('200%');
    await dispatch(viewer(), key('1'));
    expect(percent()).toBe('100%');
    await dispatch(viewer(), key('0'));
    expect(percent()).toBe('200%');

    const shortcut = key('=', { metaKey: true });
    await dispatch(viewer(), shortcut);
    expect(shortcut.defaultPrevented).toBe(false);
    expect(percent()).toBe('200%');

    for (let i = 0; i < 4; i++) await dispatch(viewer(), key('+'));
    const before = placed();
    await dispatch(viewer(), key('ArrowRight'));
    expect(placed().x).toBe(before.x - 60);
    await dispatch(viewer(), key('ArrowDown', { shiftKey: true }));
    expect(placed().y).toBe(before.y - 300);
  });

  it('zooms around the pointer on pinch and Ctrl+wheel, and pans on wheel and drag', async () => {
    await expand();
    const at = { clientX: 300, clientY: 200 };
    const imagePoint = () => {
      const { x, y, width } = placed();
      const scale = width / 500;
      return { x: (at.clientX - x) / scale, y: (at.clientY - y) / scale };
    };
    const anchor = imagePoint();
    await dispatch(viewer(), new WheelEvent('wheel', { deltaY: -50, ctrlKey: true, ...at }));
    expect(percent()).toBe(`${Math.round(200 * Math.exp(0.5))}%`);
    expect(imagePoint().x).toBeCloseTo(anchor.x);
    expect(imagePoint().y).toBeCloseTo(anchor.y);

    const panned = placed();
    await dispatch(viewer(), new WheelEvent('wheel', { deltaX: 40, deltaY: 30 }));
    expect(placed()).toMatchObject({ x: panned.x - 40, y: panned.y - 30 });

    await dispatch(viewer(), input(new Event('gesturestart', { cancelable: true }), at));
    const gesture = input(new Event('gesturechange', { cancelable: true }), { scale: 2, ...at });
    await dispatch(viewer(), gesture);
    expect(gesture.defaultPrevented).toBe(true);
    expect(percent()).toBe(`${Math.round(400 * Math.exp(0.5))}%`);
    await dispatch(viewer(), input(new Event('gestureend', { cancelable: true }), at));

    const dragged = placed();
    await dispatch(viewer(), pointer('pointerdown', { pointerId: 1, clientX: 500, clientY: 300 }));
    expect(viewer().hasAttribute('data-dragging')).toBe(true);
    await dispatch(viewer(), pointer('pointermove', { pointerId: 1, clientX: 470, clientY: 280 }));
    await dispatch(viewer(), pointer('pointerup', { pointerId: 1, clientX: 470, clientY: 280 }));
    expect(viewer().hasAttribute('data-dragging')).toBe(false);
    expect(placed()).toMatchObject({ x: dragged.x - 30, y: dragged.y - 20 });
  });

  it('pinches with two touches and ignores the WebKit gesture during them', async () => {
    await expand();
    await click('Actual size');
    const touch = (type: string, pointerId: number, clientX: number) =>
      pointer(type, { pointerId, pointerType: 'touch', clientX, clientY: 300 });
    await dispatch(viewer(), touch('pointerdown', 1, 400));
    await dispatch(viewer(), touch('pointerdown', 2, 600));
    await dispatch(viewer(), input(new Event('gesturestart', { cancelable: true }), {}));
    await dispatch(
      viewer(),
      input(new Event('gesturechange', { cancelable: true }), { scale: 3, clientX: 0, clientY: 0 }),
    );
    expect(percent()).toBe('100%');
    await dispatch(viewer(), touch('pointermove', 2, 800));
    expect(percent()).toBe('200%');
  });

  it('follows a theme change without another render, and closes on Escape or a failed render', async () => {
    await expand();
    await click('Zoom in');
    const before = image().getAttribute('src');
    vi.mocked(renderDiagram).mockResolvedValueOnce(diagram('Dark'));
    await act(async () => {
      document.documentElement.dataset.theme = 'dark';
    });
    await settle();
    expect(renderDiagram).toHaveBeenCalledTimes(2);
    expect(image().getAttribute('src')).not.toBe(before);
    await act(async () => image().dispatchEvent(new Event('load')));
    await frame();
    expect(percent()).toBe('250%');

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(dialog()).toBeNull();

    await act(async () => container.querySelector<HTMLButtonElement>('.expand-diagram')!.click());
    expect(dialog()).not.toBeNull();
    vi.mocked(renderDiagram).mockRejectedValueOnce(new Error('Invalid diagram syntax'));
    await render(`${source} -->`);
    await settle();
    expect(dialog()).toBeNull();
    vi.mocked(renderDiagram).mockResolvedValueOnce(diagram('Fixed'));
    await render(`${source} --> Fixed`);
    await settle();
    expect(container.querySelector('.expand-diagram')).not.toBeNull();
    expect(dialog()).toBeNull();
  });
});
