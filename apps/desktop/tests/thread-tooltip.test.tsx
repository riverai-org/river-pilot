// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SidebarTooltips, THREAD_TOOLTIP_DELAY_MS, useThreadTooltips } from '../src/ThreadTooltip';

let root: Root;
let container: HTMLDivElement;
const button = (id = 'one') => container.querySelector<HTMLButtonElement>(`#${id}`)!;
const open = () => container.querySelector<HTMLElement>('[data-open]');
const advance = (ms: number) => act(() => vi.advanceTimersByTime(ms));
function enter(id = 'one', relatedTarget: EventTarget | null = null) {
  button(id).dispatchEvent(new MouseEvent('mouseover', { bubbles: true, relatedTarget }));
}
function leave(id = 'one', relatedTarget: EventTarget | null = null) {
  button(id).dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget }));
}
function rows() {
  return ['one', 'two'].map((id) => (
    <div key={id}>
      <button id={id} className="thread-select" aria-describedby={`tooltip-${id}`}>
        <strong>{id}</strong>
      </button>
      <div id={`tooltip-${id}`} popover="manual" role="tooltip">
        {id}
      </div>
    </div>
  ));
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.useFakeTimers();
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
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('sidebar')) return new DOMRect(0, 50, 280, 718);
    if (this.tagName === 'NAV') return new DOMRect(0, 80, 276, 600);
    if (this.tagName === 'BUTTON') return new DOMRect(8, 100, 264, 28);
    return new DOMRect(
      Number.parseFloat(this.style.left),
      Number.parseFloat(this.style.top),
      Number.parseFloat(this.style.width),
      Math.min(160, Number.parseFloat(this.style.maxHeight)),
    );
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  act(() =>
    root.render(
      <aside className="sidebar">
        <SidebarTooltips>{rows()}</SidebarTooltips>
      </aside>,
    ),
  );
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
  Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('opens at 250 ms, not before, 8px right of the sidebar and centered on the row', () => {
  enter();
  advance(149);
  expect(open()).toBeNull();
  advance(THREAD_TOOLTIP_DELAY_MS - 150);
  expect(open()).toBeNull();
  advance(1);
  expect(open()?.textContent).toBe('one');
  expect(open()?.style.left).toBe('288px');
  expect(open()?.style.width).toBe('320px');
  expect(open()?.style.top).toBe('34px');
});

it('moves immediately between adjacent rows while warm, including a small gap', () => {
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  leave();
  expect(open()).toBeNull();
  advance(40);
  enter('two');
  expect(open()?.textContent).toBe('two');
  leave('two', button());
  enter('one', button('two'));
  expect(open()?.textContent).toBe('one');
});

it('waits again after leaving the warm window', () => {
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  leave();
  advance(THREAD_TOOLTIP_DELAY_MS);
  enter('two');
  expect(open()).toBeNull();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.textContent).toBe('two');
});

it('cancels a brief hover without warming the next row', () => {
  enter();
  advance(100);
  leave();
  enter('two');
  advance(150);
  expect(open()).toBeNull();
  advance(100);
  expect(open()?.textContent).toBe('two');
});

it('does not reset the timer when moving into a row child', () => {
  enter();
  advance(200);
  button()
    .querySelector('strong')!
    .dispatchEvent(
      new MouseEvent('mouseover', {
        bubbles: true,
        relatedTarget: button(),
      }),
    );
  advance(50);
  expect(open()?.textContent).toBe('one');
});

it.each(['keydown', 'scroll', 'pointerdown', 'resize', 'blur'])(
  'dismisses on %s and resets warmth',
  (type) => {
    enter();
    advance(THREAD_TOOLTIP_DELAY_MS);
    const target = type === 'scroll' ? container.querySelector('nav')! : window;
    target.dispatchEvent(new Event(type));
    expect(open()).toBeNull();
    enter('two');
    expect(open()).toBeNull();
    advance(THREAD_TOOLTIP_DELAY_MS);
    expect(open()?.textContent).toBe('two');
  },
);

it.each(['keydown', 'scroll'])('cancels pending hover on %s', (type) => {
  enter();
  advance(100);
  window.dispatchEvent(new Event(type));
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBeNull();
});

it.each([100, THREAD_TOOLTIP_DELAY_MS])(
  'ignores sibling scrolls during hover at %i ms but dismisses when the anchor scrolls',
  (elapsed) => {
    const nav = container.querySelector('nav')!;
    const sibling = document.createElement('div');
    nav.append(sibling);
    enter();
    advance(elapsed);
    sibling.dispatchEvent(new Event('scroll'));
    advance(THREAD_TOOLTIP_DELAY_MS - elapsed);
    expect(open()?.textContent).toBe('one');
    button().parentElement!.dispatchEvent(new Event('scroll'));
    expect(open()).toBeNull();
  },
);

it.each([100, THREAD_TOOLTIP_DELAY_MS])(
  'ignores scrolling outside the anchor popover at %i ms but dismisses its own scrolling',
  (elapsed) => {
    const popover = button().parentElement!;
    popover.setAttribute('popover', 'auto');
    popover.showPopover();
    const tooltip = container.querySelector<HTMLElement>('#tooltip-one')!;
    enter();
    advance(elapsed);
    container.querySelector('nav')!.dispatchEvent(new Event('scroll'));
    advance(THREAD_TOOLTIP_DELAY_MS - elapsed);
    expect(tooltip.hasAttribute('data-open')).toBe(true);
    popover.dispatchEvent(new Event('scroll'));
    expect(tooltip.hasAttribute('data-open')).toBe(false);
    expect(popover.hasAttribute('data-open')).toBe(true);
  },
);

it('supports keyboard focus and dismisses on blur', () => {
  button().dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.textContent).toBe('one');
  button().dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
  expect(open()).toBeNull();
});

it.each([
  [0, 8],
  [730, 600],
])('clamps a row at y=%i to the viewport at y=%i without covering the row', (rowTop, top) => {
  button().getBoundingClientRect = () => new DOMRect(8, rowTop, 264, 28);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.style.top).toBe(`${top}px`);
  expect(open()?.getBoundingClientRect().left).toBeGreaterThan(
    button().getBoundingClientRect().right,
  );
});

it('keeps check links reachable across the hover gap and dismisses after leaving', () => {
  button().className = 'pr-status-token';
  const tooltip = container.querySelector<HTMLElement>('#tooltip-one')!;
  tooltip.setAttribute('data-interactive', '');
  const link = document.createElement('a');
  link.href = 'https://github.com/owner/repo/actions/runs/1';
  tooltip.append(link);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  leave();
  advance(100);
  link.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBe(tooltip);
  link.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  expect(open()).toBe(tooltip);
  link.dispatchEvent(new MouseEvent('mouseout', { bubbles: true }));
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBeNull();
});

it('keeps keyboard focus inside check tooltips and closes on Escape', () => {
  button().className = 'pr-status-token';
  const tooltip = container.querySelector<HTMLElement>('#tooltip-one')!;
  tooltip.setAttribute('data-interactive', '');
  const link = document.createElement('a');
  tooltip.append(link);
  button().dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
  advance(THREAD_TOOLTIP_DELAY_MS);
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab' }));
  button().dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: link }));
  link.dispatchEvent(new FocusEvent('focusin', { bubbles: true, relatedTarget: button() }));
  expect(open()).toBe(tooltip);
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  expect(open()).toBeNull();
});

it('caps tooltip height to the viewport', () => {
  vi.stubGlobal('innerHeight', 120);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.style.maxHeight).toBe('104px');
  expect(open()?.style.top).toBe('8px');
});

it('keeps the tooltip on the right when both sides have room', () => {
  vi.stubGlobal('innerWidth', 1200);
  container.querySelector<HTMLElement>('.sidebar')!.getBoundingClientRect = () =>
    new DOMRect(500, 50, 280, 718);
  button().getBoundingClientRect = () => new DOMRect(508, 100, 264, 28);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.style.left).toBe('788px');
  expect(open()?.style.width).toBe('320px');
});

it('flips left only when the right side lacks room', () => {
  vi.stubGlobal('innerWidth', 800);
  container.querySelector<HTMLElement>('.sidebar')!.getBoundingClientRect = () =>
    new DOMRect(400, 50, 280, 718);
  button().getBoundingClientRect = () => new DOMRect(408, 100, 264, 28);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.style.left).toBe('72px');
  expect(open()?.style.width).toBe('320px');
  expect(open()?.getBoundingClientRect().right).toBeLessThan(button().getBoundingClientRect().left);
});

it('shrinks on the right in a narrow window with no space left of the sidebar', () => {
  vi.stubGlobal('innerWidth', 500);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()?.style.left).toBe('288px');
  expect(open()?.style.width).toBe('204px');
  expect(open()?.getBoundingClientRect().right).toBe(492);
});

it('does not open when neither side has space outside the row', () => {
  vi.stubGlobal('innerWidth', 280);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBeNull();
});

function ChipTooltips({ active = true }: { active?: boolean }) {
  const container = useRef<HTMLElement>(null);
  useThreadTooltips(container, active);
  return <section ref={container}>{rows()}</section>;
}

it.each([
  [400, 672],
  [700, 372],
])('anchors a history chip at x=%i rather than its container', (left, expected) => {
  act(() => root.render(<ChipTooltips />));
  for (const chip of container.querySelectorAll('button')) chip.className = 'status-link-thread';
  button().getBoundingClientRect = () => new DOMRect(left, 740, 264, 20);
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS - 1);
  expect(open()).toBeNull();
  advance(1);
  expect(open()?.style.left).toBe(`${expected}px`);
  expect(open()?.style.top).toBe('600px');
  leave('one', button('two'));
  enter('two', button());
  expect(open()?.textContent).toBe('two');
});

it('dismisses history tooltips when their board becomes inactive', () => {
  act(() => root.render(<ChipTooltips />));
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).not.toBeNull();
  act(() => root.render(<ChipTooltips active={false} />));
  expect(open()).toBeNull();
  enter();
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBeNull();
});

it('does not open for a removed row or leave a timer after unmount', () => {
  enter();
  act(() => root.render(<SidebarTooltips>{null}</SidebarTooltips>));
  advance(THREAD_TOOLTIP_DELAY_MS);
  expect(open()).toBeNull();
  act(() => root.render(<SidebarTooltips>{rows()}</SidebarTooltips>));
  enter();
  act(() => root.render(null));
  expect(vi.getTimerCount()).toBe(0);
});
