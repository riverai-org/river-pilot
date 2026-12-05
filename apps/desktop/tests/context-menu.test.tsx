// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ContextMenu } from '../src/ContextMenu';
import { ContextWindowMenu } from '../src/ContextWindowMenu';
import { defaultConfig, type Thread } from '../src/types';

const viewport = { width: 1000, height: 600 };
let natural = { width: 240, height: 360 };
let resize: () => void;
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('innerWidth', viewport.width);
  vi.stubGlobal('innerHeight', viewport.height);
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
  natural = { width: 240, height: 360 };
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    const maxHeight = parseFloat(this.style.maxHeight) || Infinity;
    return new DOMRect(
      parseFloat(this.style.left) || 0,
      parseFloat(this.style.top) || 0,
      natural.width,
      Math.min(natural.height, maxHeight),
    );
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function open(x: number, y: number) {
  await act(async () =>
    root.render(
      <ContextMenu x={x} y={y}>
        <button role="menuitem">Rename…</button>
      </ContextMenu>,
    ),
  );
  return container.querySelector<HTMLElement>('[role="menu"]')!;
}

function expectInsideViewport(menu: HTMLElement) {
  const rect = menu.getBoundingClientRect();
  expect(rect.left).toBeGreaterThanOrEqual(0);
  expect(rect.top).toBeGreaterThanOrEqual(0);
  expect(rect.right).toBeLessThanOrEqual(viewport.width);
  expect(rect.bottom).toBeLessThanOrEqual(viewport.height);
}

it('opens at the pointer when the menu fits', async () => {
  const menu = await open(100, 50);
  expect(menu.getBoundingClientRect()).toMatchObject({ left: 100, top: 50 });
});

it('opens upward from a pointer near the bottom edge', async () => {
  const menu = await open(100, 580);
  expectInsideViewport(menu);
  expect(menu.getBoundingClientRect().bottom).toBe(580);
});

it('opens leftward from a pointer near the right edge', async () => {
  const menu = await open(900, 50);
  expectInsideViewport(menu);
  expect(menu.getBoundingClientRect().right).toBe(900);
});

it('clamps a menu taller than the viewport so it scrolls', async () => {
  natural = { width: 240, height: 900 };
  const menu = await open(100, 300);
  expectInsideViewport(menu);
  expect(parseFloat(menu.style.maxHeight)).toBeLessThan(viewport.height);
});

it('flips again when an expanded submenu makes the menu taller', async () => {
  const thread = { id: 't1', model: '', contextWindow: null } as unknown as Thread;
  natural = { width: 240, height: 120 };
  await act(async () =>
    root.render(
      <ContextMenu x={100} y={400}>
        <ContextWindowMenu config={defaultConfig} thread={thread} choose={vi.fn()} />
      </ContextMenu>,
    ),
  );
  const menu = container.querySelector<HTMLElement>('.context-menu')!;
  expect(menu.getBoundingClientRect().top).toBe(400);
  natural = { width: 240, height: 360 };
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!.click();
    resize();
  });
  expectInsideViewport(menu);
  expect(menu.getBoundingClientRect().bottom).toBe(400);
});
