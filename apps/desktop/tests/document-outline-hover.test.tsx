// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DocumentReaderLayout,
  OUTLINE_PREVIEW_EXIT_MS,
  OUTLINE_PREVIEW_HIDE_DELAY_MS,
  outlineShown,
} from '../src/DocumentOutline';
import { useEscape, useEscapeBeneath } from '../src/hooks';
import { WORKSPACE_FRAME_INTERACT } from '../src/pagePreview';

const SAMPLE_HTML = `
  <h2>1. Architecture</h2>
  <p>Overview paragraph.</p>
  <h3>1.1 Components</h3>
  <p>Component details.</p>
  <h2>2. Rollout Plan</h2>
  <p>Rollout steps.</p>
  <h2>3. Verification</h2>
  <p>Validation checklist.</p>
`;

let resizeCallbacks: Set<() => void>;
let reducedMotion = false;
let roots: { root: Root; container: HTMLElement }[] = [];

function Harness({
  markdownHtml = SAMPLE_HTML,
  scrollerTabIndex = 0,
  trailingButton = false,
}: {
  markdownHtml?: string;
  scrollerTabIndex?: number;
  trailingButton?: boolean;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  return (
    <div className="app" data-mirror="false">
      <div className="transcript-scroll" />
      <div className="clipped-pane" style={{ overflow: 'hidden' }}>
        <DocumentReaderLayout scroller={scroller} contentKey={markdownHtml}>
          <div
            className="document-body"
            ref={scroller}
            tabIndex={scrollerTabIndex}
            dangerouslySetInnerHTML={{ __html: markdownHtml }}
          />
        </DocumentReaderLayout>
      </div>
      {trailingButton && (
        <button type="button" className="after-pane-button">
          Next control
        </button>
      )}
    </div>
  );
}

function mountWide(
  props: {
    markdownHtml?: string;
    /** The outline preference the document opens with. */
    outline?: 'shown' | 'hidden';
    scrollerTabIndex?: number;
    trailingButton?: boolean;
  } = {},
) {
  const { outline, ...harness } = props;
  if (outline) outlineShown.set(outline);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  roots.push({ root, container });

  act(() => {
    root.render(<Harness {...harness} />);
  });

  const shell = container.querySelector<HTMLDivElement>('.document-reader-shell')!;
  const body = container.querySelector<HTMLDivElement>('.document-body')!;
  let width = 1200;
  Object.defineProperty(shell, 'clientWidth', { get: () => width, configurable: true });
  Object.defineProperty(body, 'clientWidth', { get: () => width, configurable: true });
  vi.spyOn(shell, 'getBoundingClientRect').mockReturnValue({
    x: 420,
    y: 72,
    left: 420,
    top: 72,
    right: 1620,
    bottom: 872,
    width: 1200,
    height: 800,
    toJSON: () => ({}),
  });

  act(() => {
    resizeCallbacks.forEach((cb) => cb());
  });

  return {
    container,
    root,
    shell,
    body,
    setWidth(next: number) {
      width = next;
      act(() => {
        resizeCallbacks.forEach((cb) => cb());
      });
    },
  };
}

function collapseOutline(container: HTMLElement): HTMLButtonElement {
  const toggle = container.querySelector<HTMLButtonElement>('.document-outline-toggle')!;
  act(() => {
    toggle.click();
  });
  const reopen = container.querySelector<HTMLButtonElement>('.document-outline-reopen')!;
  vi.spyOn(reopen, 'getBoundingClientRect').mockReturnValue({
    x: 426,
    y: 84,
    left: 426,
    top: 84,
    right: 450,
    bottom: 108,
    width: 24,
    height: 24,
    toJSON: () => ({}),
  });
  return reopen;
}

function mouseEnter(el: Element) {
  act(() => {
    el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    el.dispatchEvent(new MouseEvent('mouseenter', { bubbles: false }));
  });
}

function mouseLeave(el: Element, relatedTarget: EventTarget | null = document.body) {
  act(() => {
    el.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget }));
    el.dispatchEvent(new MouseEvent('mouseleave', { bubbles: false, relatedTarget }));
  });
}

beforeEach(() => {
  localStorage.clear();
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  reducedMotion = false;
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: query === '(prefers-reduced-motion: reduce)' ? reducedMotion : false,
  }));
  resizeCallbacks = new Set();
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private readonly cb: () => void) {
        resizeCallbacks.add(cb);
      }
      observe() {}
      disconnect() {
        resizeCallbacks.delete(this.cb);
      }
    },
  );
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    cb(0);
    return 1;
  });
  vi.stubGlobal('cancelAnimationFrame', () => {});
});

afterEach(() => {
  for (const { root, container } of roots) {
    act(() => root.unmount());
    container.remove();
  }
  roots = [];
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('DocumentReaderLayout collapsed outline hover preview', () => {
  it('opens a portaled popover on collapsed hover, switches the icon to pin, and closes after delay on leave', () => {
    const { container } = mountWide();
    const reopen = collapseOutline(container);

    // Collapsing itself must not spuriously open the hover preview even though focus moved to reopen.
    expect(document.activeElement).toBe(reopen);
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(reopen.getAttribute('aria-label')).toBe('Show outline');
    expect(reopen.getAttribute('title')).toBe('Show outline');
    expect(reopen.getAttribute('aria-expanded')).toBe('false');
    expect(reopen.querySelector('[data-outline-icon="outline"]')).not.toBeNull();

    // Hovering the collapsed button opens the popover in document.body (outside overflow: hidden) and shows the pin icon.
    mouseEnter(reopen);
    const popover = document.querySelector<HTMLElement>('.document-outline-popover');
    expect(popover).not.toBeNull();
    expect(popover!.parentElement).toBe(document.body);
    expect(popover!.closest('.clipped-pane')).toBeNull();
    expect(popover!.dataset.state).toBe('open');
    expect(popover!.querySelectorAll('.document-outline-list button')).toHaveLength(4);
    expect(reopen.getAttribute('aria-label')).toBe('Pin outline open');
    expect(reopen.getAttribute('title')).toBe('Pin outline open');
    expect(reopen.getAttribute('aria-expanded')).toBe('true');
    expect(reopen.dataset.preview).toBe('open');
    expect(reopen.querySelector('[data-outline-icon="pin"]')).not.toBeNull();
    expect(document.querySelector('.document-outline-bridge')).not.toBeNull();

    // Leaving starts the 100ms pointer-bridge grace delay before animating out.
    mouseLeave(reopen);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS - 10);
    });
    expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
      'open',
    );

    // Once the 100ms delay elapses, the popover enters its 150ms exit transition and the icon reverts.
    act(() => {
      vi.advanceTimersByTime(10);
    });
    expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
      'closed',
    );
    expect(reopen.getAttribute('aria-label')).toBe('Show outline');
    expect(reopen.querySelector('[data-outline-icon="outline"]')).not.toBeNull();

    // After the 150ms exit duration, the popover unmounts cleanly.
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_EXIT_MS);
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
  });

  it('keeps the popover open across the pointer bridge and lets entries jump to headings with active highlight', () => {
    const { container, body } = mountWide();
    const scrollTo = vi.fn();
    body.scrollTo = scrollTo;
    vi.spyOn(body, 'getBoundingClientRect').mockReturnValue({
      x: 456,
      y: 72,
      left: 456,
      top: 72,
      right: 1620,
      bottom: 872,
      width: 1164,
      height: 800,
      toJSON: () => ({}),
    });
    const targetHeading = body.querySelector<HTMLElement>('[data-outline-id="doc-heading-2"]')!;
    vi.spyOn(targetHeading, 'getBoundingClientRect').mockReturnValue({
      x: 500,
      y: 620,
      left: 500,
      top: 620,
      right: 900,
      bottom: 650,
      width: 400,
      height: 30,
      toJSON: () => ({}),
    });

    const reopen = collapseOutline(container);
    mouseEnter(reopen);
    const bridge = document.querySelector<HTMLElement>('.document-outline-bridge')!;
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;

    // Move pointer from button -> bridge -> popover within the grace window.
    mouseLeave(reopen, bridge);
    act(() => {
      vi.advanceTimersByTime(40);
    });
    mouseEnter(bridge);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS + 50);
    });
    expect(popover.dataset.state).toBe('open');

    mouseLeave(bridge, popover);
    act(() => {
      vi.advanceTimersByTime(40);
    });
    mouseEnter(popover);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS + 50);
    });
    expect(popover.dataset.state).toBe('open');

    // Clicking an entry jumps to that heading and updates active highlight; even if the
    // platform focuses the button on pointer click (WebKitGTK), mouse-leave still closes it.
    const buttons = popover.querySelectorAll<HTMLButtonElement>('.document-outline-list button');
    act(() => {
      buttons[2].dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
      buttons[2].focus();
      buttons[2].dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(scrollTo).toHaveBeenCalledWith({
      top: 620 - 72 - 16,
      behavior: 'smooth',
    });
    expect(buttons[2].classList.contains('active')).toBe(true);
    expect(buttons[2].getAttribute('aria-current')).toBe('location');
    expect(buttons[0].classList.contains('active')).toBe(false);
    expect(popover.contains(document.activeElement)).toBe(false);

    // Leaving the popover closes it cleanly after the delay + exit transition.
    mouseLeave(popover);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS);
    });
    expect(popover.dataset.state).toBe('closed');
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_EXIT_MS);
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
  });

  it('supports re-entering during exit animation without losing the popover', () => {
    const { container } = mountWide();
    const reopen = collapseOutline(container);

    mouseEnter(reopen);
    mouseLeave(reopen);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS + 50);
    });
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    expect(popover.dataset.state).toBe('closed');

    // Re-hovering the button cancels unmount and animates back to open.
    mouseEnter(reopen);
    expect(popover.dataset.state).toBe('open');
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_EXIT_MS + 100);
    });
    expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
      'open',
    );
  });

  it('supports keyboard focus, Tab navigation into popover, and Escape dismissal without unpinning', () => {
    const { container } = mountWide();
    const reopen = collapseOutline(container);

    // Blur first (post-collapse focus was intentionally quiet), then keyboard-focus the button.
    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const popover = document.querySelector<HTMLElement>('.document-outline-popover');
    expect(popover).not.toBeNull();
    expect(popover!.dataset.state).toBe('open');
    expect(reopen.querySelector('[data-outline-icon="pin"]')).not.toBeNull();

    // Tab moves focus from the trigger button into the first heading in the portaled popover.
    act(() => {
      reopen.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    const entries = popover!.querySelectorAll<HTMLButtonElement>('.document-outline-list button');
    expect(document.activeElement).toBe(entries[0]);

    // Shift+Tab on the first heading returns focus to the trigger button while keeping preview open.
    act(() => {
      entries[0].dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'Tab',
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(document.activeElement).toBe(reopen);
    expect(popover!.dataset.state).toBe('open');

    // Tab back into the popover, then press Escape to close and return focus without reopening.
    act(() => {
      reopen.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(entries[0]);

    act(() => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(reopen);
    expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
      'closed',
    );
    expect(reopen.querySelector('[data-outline-icon="outline"]')).not.toBeNull();

    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_EXIT_MS);
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(container.querySelector('.document-outline')).toBeNull();

    // Tabbing past the last heading inside the popover closes it and advances focus to the document body.
    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const reopenedPopover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    const lastEntry = reopenedPopover.querySelectorAll<HTMLButtonElement>(
      '.document-outline-list button',
    )[3];
    act(() => {
      lastEntry.focus();
      lastEntry.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(container.querySelector('.document-body'));
    expect(reopenedPopover.dataset.state).toBe('closed');
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_EXIT_MS);
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
  });

  it('pins and expands cleanly on click without double-rendering, then collapses back cleanly', () => {
    const { container } = mountWide();
    const reopen = collapseOutline(container);

    mouseEnter(reopen);
    expect(document.querySelector('.document-outline-popover')).not.toBeNull();

    // Clicking pins the outline open immediately and removes the hover popover on the same commit.
    act(() => {
      reopen.click();
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(document.querySelector('.document-outline-bridge')).toBeNull();
    expect(container.querySelector('.document-outline')).not.toBeNull();
    expect(container.querySelector<HTMLElement>('.document-outline-slot')?.dataset.open).toBe(
      'true',
    );
    expect(document.activeElement).toBe(container.querySelector('.document-outline-toggle'));

    // Pressing Escape while pinned does not unpin the side panel.
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(container.querySelector('.document-outline')).not.toBeNull();

    // Collapsing again returns cleanly to the resting rail with no preview popover.
    const nextReopen = collapseOutline(container);
    expect(container.querySelector('.document-outline')).toBeNull();
    expect(container.querySelector<HTMLElement>('.document-outline-slot')?.dataset.open).toBe(
      'false',
    );
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(document.activeElement).toBe(nextReopen);
  });

  it('respects prefers-reduced-motion and closes when the pane narrows or tab hides', () => {
    reducedMotion = true;
    const { container, setWidth } = mountWide();
    const reopen = collapseOutline(container);

    mouseEnter(reopen);
    const popover = document.querySelector<HTMLElement>('.document-outline-popover');
    expect(popover?.dataset.state).toBe('open');

    // With reduced motion, leaving unmounts immediately after the grace delay (no 150ms exit hold).
    mouseLeave(reopen);
    act(() => {
      vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS);
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();

    // Hiding the tab (`clientWidth === 0`) closes any open popover while preserving `data-wide`.
    mouseEnter(reopen);
    expect(document.querySelector('.document-outline-popover')).not.toBeNull();
    setWidth(0);
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(container.querySelector('.document-reader-shell')?.hasAttribute('data-wide')).toBe(true);

    // Narrowing below 1020px also dismisses the popover.
    setWidth(1200);
    mouseEnter(reopen);
    expect(document.querySelector('.document-outline-popover')).not.toBeNull();
    setWidth(800);
    expect(document.querySelector('.document-outline-popover')).toBeNull();
  });

  it('never drops focus to document.body when tabbing past the final entry of a prose-only document without scroller tabIndex', () => {
    const { container } = mountWide({ scrollerTabIndex: undefined, trailingButton: true });
    const body = container.querySelector<HTMLDivElement>('.document-body')!;
    body.removeAttribute('tabindex');
    const reopen = collapseOutline(container);

    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    const lastEntry = popover.querySelectorAll<HTMLButtonElement>(
      '.document-outline-list button',
    )[3];
    act(() => {
      lastEntry.focus();
      lastEntry.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(container.querySelector('.after-pane-button'));
    expect(document.activeElement).not.toBe(document.body);
    expect(popover.dataset.state).toBe('closed');
  });

  it('skips hidden inputs and display:none ancestors when advancing focus past the final popover entry', () => {
    const htmlWithHidden = `${SAMPLE_HTML}<input type="hidden" name="token" /><div style="display: none"><button type="button" class="css-hidden-btn">Hidden</button></div><button type="button" class="visible-doc-btn">Visible</button>`;
    const { container } = mountWide({
      markdownHtml: htmlWithHidden,
      scrollerTabIndex: undefined,
      trailingButton: true,
    });
    const body = container.querySelector<HTMLDivElement>('.document-body')!;
    body.removeAttribute('tabindex');
    const reopen = collapseOutline(container);

    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    const lastEntry = popover.querySelectorAll<HTMLButtonElement>(
      '.document-outline-list button',
    )[3];
    act(() => {
      lastEntry.focus();
      lastEntry.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(container.querySelector('.visible-doc-btn'));

    // Also skips a display:none wrapper outside the scroller before reaching a visible trailing button.
    act(() => {
      container.querySelector('.visible-doc-btn')!.remove();
    });
    const hiddenWrapper = document.createElement('div');
    hiddenWrapper.style.display = 'none';
    const hiddenTrailing = document.createElement('button');
    hiddenTrailing.type = 'button';
    hiddenTrailing.className = 'hidden-after-btn';
    hiddenWrapper.append(hiddenTrailing);
    const afterBtn = container.querySelector('.after-pane-button')!;
    afterBtn.parentElement!.insertBefore(hiddenWrapper, afterBtn);

    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const popoverAgain = document.querySelector<HTMLElement>('.document-outline-popover')!;
    const lastEntryAgain = popoverAgain.querySelectorAll<HTMLButtonElement>(
      '.document-outline-list button',
    )[3];
    act(() => {
      lastEntryAgain.focus();
      lastEntryAgain.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    expect(document.activeElement).toBe(afterBtn);
  });

  it('tracks pane resize and app-shell mirror layout shifts without window.resize and ignores unrelated scrollers', async () => {
    const { container, setWidth } = mountWide();
    const reopen = collapseOutline(container);

    let anchorLeft = 426;
    const rectSpy = vi.spyOn(reopen, 'getBoundingClientRect').mockImplementation(() => ({
      x: anchorLeft,
      y: 84,
      left: anchorLeft,
      top: 84,
      right: anchorLeft + 24,
      bottom: 108,
      width: 24,
      height: 24,
      toJSON: () => ({}),
    }));

    act(() => {
      reopen.blur();
      reopen.focus();
    });
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    const bridge = document.querySelector<HTMLElement>('.document-outline-bridge')!;
    expect(popover.style.left).toBe('426px');
    expect(bridge.style.left).toBe('426px');

    // Moving the anchor via pane resize (remaining wide >= 1020px) updates popover and bridge without window.resize.
    anchorLeft = 206;
    setWidth(1140);
    expect(popover.style.left).toBe('206px');
    expect(bridge.style.left).toBe('206px');

    // Position-only move (e.g. toggling data-mirror on .app) also updates both without window.resize.
    anchorLeft = 16;
    const app = container.querySelector<HTMLElement>('.app')!;
    await act(async () => {
      app.dataset.mirror = 'true';
      await Promise.resolve();
    });
    expect(popover.style.left).toBe('16px');
    expect(bridge.style.left).toBe('16px');

    // Unrelated scroll events outside the anchor's ancestor chain do not remeasure the anchor.
    rectSpy.mockClear();
    const unrelatedScroller = container.querySelector<HTMLElement>('.transcript-scroll')!;
    act(() => {
      unrelatedScroller.dispatchEvent(new Event('scroll', { bubbles: false }));
    });
    expect(rectSpy).not.toHaveBeenCalled();
  });

  it('keeps the outline hidden or shown across a remount, as switching threads does, and on reload', () => {
    const first = mountWide();
    expect(first.container.querySelector('.document-outline')).not.toBeNull();
    collapseOutline(first.container);
    expect(first.container.querySelector('.document-outline')).toBeNull();
    expect(localStorage.getItem('river-pilot-document-outline')).toBe('hidden');
    act(() => first.root.unmount());

    const second = mountWide();
    expect(second.container.querySelector('.document-outline')).toBeNull();
    expect(second.container.querySelector('.document-outline-reopen')).not.toBeNull();
    act(() => {
      second.container.querySelector<HTMLButtonElement>('.document-outline-reopen')!.click();
    });
    expect(second.container.querySelector('.document-outline')).not.toBeNull();
    expect(localStorage.getItem('river-pilot-document-outline')).toBe('shown');
    act(() => second.root.unmount());

    const third = mountWide();
    expect(third.container.querySelector('.document-outline')).not.toBeNull();
  });

  it('hides the outline in every open document at once', () => {
    const a = mountWide();
    const b = mountWide();
    collapseOutline(a.container);
    expect(b.container.querySelector('.document-outline')).toBeNull();
    expect(b.container.querySelector('.document-outline-reopen')).not.toBeNull();
  });

  it('closes immediately when the outline preference changes, on window blur, and unmounts cleanly with pending timers', () => {
    const { container, root } = mountWide({ outline: 'hidden' });
    const reopen = container.querySelector<HTMLButtonElement>('.document-outline-reopen')!;

    // Window blur dismisses an open preview immediately.
    mouseEnter(reopen);
    expect(document.querySelector('.document-outline-popover')).not.toBeNull();
    act(() => {
      window.dispatchEvent(new Event('blur'));
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();

    // The preference turning to shown, from another document, closes any active preview.
    mouseEnter(reopen);
    expect(document.querySelector('.document-outline-popover')).not.toBeNull();
    act(() => {
      outlineShown.set('shown');
    });
    expect(document.querySelector('.document-outline-popover')).toBeNull();
    expect(container.querySelector('.document-outline')).not.toBeNull();

    // Unmounting with pending hide/exit timers does not throw when timers fire later.
    act(() => {
      outlineShown.set('hidden');
    });
    const reopenAgain = container.querySelector<HTMLButtonElement>('.document-outline-reopen')!;
    mouseEnter(reopenAgain);
    mouseLeave(reopenAgain);
    act(() => {
      root.unmount();
    });
    expect(() => {
      act(() => {
        vi.advanceTimersByTime(OUTLINE_PREVIEW_HIDE_DELAY_MS + OUTLINE_PREVIEW_EXIT_MS + 50);
      });
    }).not.toThrow();
  });

  it('orders Escape cleanly across dialog > outline preview > workspace sheet, marks closing popover inert, and signals workspace interaction inside .document-pane', () => {
    const overlayClosed = vi.fn();
    const sheetClosed = vi.fn();
    function Overlay({ active }: { active: boolean }) {
      useEscape(active, overlayClosed);
      return null;
    }
    function WorkspaceSheet({ active }: { active: boolean }) {
      useEscapeBeneath(active, sheetClosed);
      return null;
    }

    function WrappedHarness({
      sheetOpen,
      overlayOpen,
    }: {
      sheetOpen: boolean;
      overlayOpen: boolean;
    }) {
      const scroller = useRef<HTMLDivElement>(null);
      return (
        <div className="document-pane">
          <WorkspaceSheet active={sheetOpen} />
          <DocumentReaderLayout scroller={scroller} contentKey={SAMPLE_HTML}>
            <div
              className="document-body"
              ref={scroller}
              tabIndex={0}
              dangerouslySetInnerHTML={{ __html: SAMPLE_HTML }}
            />
          </DocumentReaderLayout>
          <Overlay active={overlayOpen} />
        </div>
      );
    }

    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    roots.push({ root, container });

    act(() => {
      root.render(<WrappedHarness sheetOpen={true} overlayOpen={false} />);
    });
    const shell = container.querySelector<HTMLDivElement>('.document-reader-shell')!;
    const body = container.querySelector<HTMLDivElement>('.document-body')!;
    Object.defineProperty(shell, 'clientWidth', { get: () => 1200, configurable: true });
    Object.defineProperty(body, 'clientWidth', { get: () => 1200, configurable: true });
    act(() => resizeCallbacks.forEach((cb) => cb()));

    const reopen = collapseOutline(container);
    mouseEnter(reopen);
    const popover = document.querySelector<HTMLElement>('.document-outline-popover')!;
    expect(popover.dataset.state).toBe('open');
    expect(popover.hasAttribute('inert')).toBe(false);

    // Clicking a heading inside the portaled popover emits WORKSPACE_FRAME_INTERACT when hosted in `.document-pane`.
    const workspaceEvents = vi.fn();
    window.addEventListener(WORKSPACE_FRAME_INTERACT, workspaceEvents);
    try {
      const entry = popover.querySelector<HTMLButtonElement>('.document-outline-list button')!;
      act(() => {
        entry.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
        entry.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
      });
      expect(workspaceEvents).toHaveBeenCalled();
    } finally {
      window.removeEventListener(WORKSPACE_FRAME_INTERACT, workspaceEvents);
    }

    // 1. With a dialog/menu above the preview inside a workspace sheet, Escape closes the dialog first.
    act(() => {
      root.render(<WrappedHarness sheetOpen={true} overlayOpen={true} />);
    });
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(overlayClosed).toHaveBeenCalledOnce();
    expect(sheetClosed).not.toHaveBeenCalled();
    expect(popover.dataset.state).toBe('open');

    // 2. Once the dialog closes, Escape dismisses the outline preview BEFORE the containing sheet,
    //    and marks the fading popover `inert` so its invisible headings leave Tab order immediately.
    act(() => {
      root.render(<WrappedHarness sheetOpen={true} overlayOpen={false} />);
    });
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(popover.dataset.state).toBe('closed');
    expect(popover.hasAttribute('inert')).toBe(true);
    expect(sheetClosed).not.toHaveBeenCalled();

    // 3. With the preview dismissed, the next Escape closes the containing workspace sheet.
    act(() => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(sheetClosed).toHaveBeenCalledOnce();
  });
});
