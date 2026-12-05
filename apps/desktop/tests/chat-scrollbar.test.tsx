// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ChatScrollbar } from '../src/ChatScrollbar';

let root: Root;
let container: HTMLDivElement;
let viewport: HTMLDivElement;
let track: HTMLDivElement;
let thumb: HTMLDivElement;
let resize: () => void;
let nextFrame = 0;
const frames = new Map<number, FrameRequestCallback>();
function flush() {
  const pending = [...frames.values()];
  frames.clear();
  for (const callback of pending) callback(0);
}
function pointer(type: string, target: Element, y: number) {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientY: y, button: 0 });
  Object.defineProperty(event, 'pointerId', { value: 1 });
  target.dispatchEvent(event);
}
beforeEach(async () => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'requestAnimationFrame',
    vi.fn((callback: FrameRequestCallback) => {
      frames.set(++nextFrame, callback);
      return nextFrame;
    }),
  );
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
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
  container = document.createElement('div');
  document.body.append(container);
  viewport = document.createElement('div');
  viewport.id = 'chat';
  const content = document.createElement('div');
  viewport.append(content);
  const host = document.createElement('div');
  container.append(viewport, host);
  Object.defineProperties(viewport, {
    clientHeight: { value: 200, configurable: true },
    scrollHeight: { value: 1000, configurable: true },
  });
  root = createRoot(host);
  await act(async () =>
    root.render(
      <ChatScrollbar
        viewport={{ current: viewport }}
        content={{ current: content }}
        controls="chat"
      />,
    ),
  );
  track = host.querySelector('.chat-scrollbar')!;
  thumb = host.querySelector('.chat-scrollbar-thumb')!;
  Object.defineProperty(track, 'clientHeight', { value: 200 });
  track.setPointerCapture = vi.fn();
  track.hasPointerCapture = vi.fn().mockReturnValue(true);
  track.releasePointerCapture = vi.fn();
  resize();
  flush();
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  frames.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('coalesces rapid scrolls and keeps the thumb visible after scrolling stops', () => {
  for (let position = 700; position >= 200; position -= 5) {
    viewport.scrollTop = position;
    viewport.dispatchEvent(new Event('scroll'));
  }
  expect(frames.size).toBe(1);
  flush();
  expect(thumb.style.height).toBe('40px');
  expect(thumb.style.transform).toBe('translateY(40px)');
  expect(track.hidden).toBe(false);
  vi.advanceTimersByTime(10_000);
  expect(track.hidden).toBe(false);
  expect(thumb.style.transform).toBe('translateY(40px)');
  expect(frames.size).toBe(0);
});

it('supports dragging, keyboard navigation, and wheels over the rail', () => {
  viewport.scrollTop = 400;
  pointer('pointerdown', thumb, 100);
  pointer('pointermove', track, 140);
  flush();
  expect(viewport.scrollTop).toBe(600);
  expect(track.getAttribute('aria-valuenow')).toBe('600');
  pointer('pointercancel', track, 140);
  pointer('pointermove', track, 160);
  expect(viewport.scrollTop).toBe(600);
  track.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', cancelable: true }));
  expect(viewport.scrollTop).toBe(0);
  track.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', cancelable: true }));
  expect(viewport.scrollTop).toBe(800);
  track.dispatchEvent(new WheelEvent('wheel', { deltaY: -50, cancelable: true }));
  expect(viewport.scrollTop).toBe(750);
});

it('updates after content growth, hides only without overflow, and clamps overscroll', () => {
  Object.defineProperty(viewport, 'scrollHeight', { value: 200, configurable: true });
  resize();
  flush();
  expect(track.hidden).toBe(true);
  Object.defineProperty(viewport, 'scrollHeight', { value: 2000, configurable: true });
  viewport.scrollTop = -100;
  resize();
  flush();
  expect(track.hidden).toBe(false);
  expect(thumb.style.height).toBe('20px');
  expect(thumb.style.transform).toBe('translateY(0px)');
  expect(track.getAttribute('aria-valuemax')).toBe('1800');
});
