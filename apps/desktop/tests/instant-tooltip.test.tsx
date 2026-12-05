// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { InstantTooltip } from '../src/InstantTooltip';

let root: Root;
let container: HTMLDivElement;
let anchorRect: DOMRect;
const tooltip = () => document.getElementById('instant-tooltip')!;
const time = () => container.querySelector('time')!;
const shown = () => tooltip().hasAttribute('data-open');
const over = (target: Element) =>
  target.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
const elsewhere = () => container.querySelector('span')!;

function Page({
  text = 'Fri, Nov 6, 10:53 AM PST',
  present = true,
  describedBy,
}: {
  text?: string;
  present?: boolean;
  describedBy?: string;
}) {
  return (
    <>
      <p>
        Ends at{' '}
        {present && (
          <time data-tooltip={text} tabIndex={0} aria-describedby={describedBy}>
            18:53 UTC
          </time>
        )}{' '}
        <span>then</span>
      </p>
      <InstantTooltip />
    </>
  );
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.stubGlobal('innerWidth', 1024);
  vi.stubGlobal('innerHeight', 768);
  Object.assign(HTMLElement.prototype, {
    showPopover(this: HTMLElement) {
      this.setAttribute('data-open', '');
    },
    hidePopover(this: HTMLElement) {
      this.removeAttribute('data-open');
    },
  });
  anchorRect = new DOMRect(100, 200, 60, 16);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.tagName === 'TIME' ? anchorRect : new DOMRect(0, 0, 150, 24);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  act(() => root.render(<Page />));
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
  Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('shows the text at once, centered 8px above its element, until the pointer moves on', () => {
  over(time());
  expect(shown()).toBe(true);
  expect(tooltip().textContent).toBe('Fri, Nov 6, 10:53 AM PST');
  expect([tooltip().style.left, tooltip().style.top]).toEqual(['55px', '168px']);
  expect(time().getAttribute('aria-describedby')).toBe('instant-tooltip');

  over(elsewhere());
  expect(shown()).toBe(false);
  expect(time().hasAttribute('aria-describedby')).toBe(false);
});

it('flips below an element at the top of the window and stays inside its edges', () => {
  anchorRect = new DOMRect(2, 4, 30, 16);
  over(time());
  expect([tooltip().style.left, tooltip().style.top]).toEqual(['8px', '28px']);
  over(elsewhere());
  anchorRect = new DOMRect(1000, 400, 20, 16);
  over(time());
  expect([tooltip().style.left, tooltip().style.top]).toEqual(['866px', '368px']);
});

it("keeps a focused element's tooltip while the pointer moves elsewhere; Escape dismisses it", () => {
  act(() => time().focus());
  expect(shown()).toBe(true);
  over(elsewhere());
  expect(shown()).toBe(true);
  expect(time().getAttribute('aria-describedby')).toBe('instant-tooltip');
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  expect(shown()).toBe(false);
  over(time());
  expect(shown()).toBe(true);
  over(elsewhere());
  act(() => time().blur());
  expect(shown()).toBe(false);
});

it('follows its element as the page re-renders, and hides once the element is gone', async () => {
  over(time());
  await act(async () => root.render(<Page text="Fri, Nov 6, 8:53 PM GMT+2" />));
  expect(tooltip().textContent).toBe('Fri, Nov 6, 8:53 PM GMT+2');
  expect(shown()).toBe(true);
  await act(async () => root.render(<Page present={false} />));
  expect(shown()).toBe(false);
});

it('hides when the pointer leaves the window, and moves with its element on scroll', () => {
  over(time());
  document.body.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: null }));
  expect(shown()).toBe(false);

  over(time());
  anchorRect = new DOMRect(100, 120, 60, 16);
  window.dispatchEvent(new Event('scroll'));
  expect(tooltip().style.top).toBe('88px');
});

it('adds and removes only its own ID in an existing description list', () => {
  act(() => root.render(<Page describedBy="note" />));
  over(time());
  expect(time().getAttribute('aria-describedby')).toBe('note instant-tooltip');
  over(elsewhere());
  expect(time().getAttribute('aria-describedby')).toBe('note');
});

it('drops its description when its element loses the tooltip text but stays', async () => {
  await act(async () => root.render(<Page describedBy="note" />));
  over(time());
  await act(async () => root.render(<Page describedBy="note" text="" />));
  expect(shown()).toBe(false);
  expect(time().getAttribute('aria-describedby')).toBe('note');
});
