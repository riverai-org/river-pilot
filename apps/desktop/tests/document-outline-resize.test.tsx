// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  clampOutlineWidth,
  DocumentReaderLayout,
  maxOutlineWidth,
  OUTLINE_CONTENT_MIN_WIDTH,
  OUTLINE_DEFAULT_WIDTH,
  OUTLINE_DIVIDER_WIDTH,
  OUTLINE_MAX_WIDTH,
  OUTLINE_MIN_WIDTH,
  OUTLINE_WIDE_MIN_WIDTH,
  outlineShown,
  outlineWidth,
} from '../src/DocumentOutline';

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

const SHORT_HTML = `
  <h2>Only One Heading</h2>
  <p>Short body.</p>
`;

let resizeCallbacks: Set<() => void>;
let roots: { root: Root; container: HTMLElement }[] = [];

function pointer(
  type: string,
  clientX: number,
  init: { pointerId?: number; button?: number; isPrimary?: boolean } = {},
) {
  const event = new MouseEvent(type, {
    bubbles: true,
    cancelable: true,
    button: init.button ?? 0,
    clientX,
  });
  Object.defineProperties(event, {
    pointerId: { value: init.pointerId ?? 1 },
    isPrimary: { value: init.isPrimary ?? true },
  });
  return event;
}

function Harness({ markdownHtml = SAMPLE_HTML }: { markdownHtml?: string }) {
  const scroller = useRef<HTMLDivElement>(null);
  return (
    <DocumentReaderLayout scroller={scroller} contentKey={markdownHtml}>
      <div
        className="document-body"
        ref={scroller}
        tabIndex={0}
        dangerouslySetInnerHTML={{ __html: markdownHtml }}
      />
    </DocumentReaderLayout>
  );
}

function mountLayout(
  options: { width?: number; markdownHtml?: string; outline?: 'shown' | 'hidden' } = {},
) {
  if (options.outline) {
    act(() => {
      outlineShown.set(options.outline!);
    });
  }
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  roots.push({ root, container });

  act(() => {
    root.render(<Harness markdownHtml={options.markdownHtml ?? SAMPLE_HTML} />);
  });

  const shell = container.querySelector<HTMLDivElement>('.document-reader-shell')!;
  const body = container.querySelector<HTMLDivElement>('.document-body')!;
  let width = options.width ?? 1400;
  Object.defineProperty(shell, 'clientWidth', { get: () => width, configurable: true });
  Object.defineProperty(body, 'clientWidth', { get: () => width, configurable: true });

  act(() => {
    resizeCallbacks.forEach((cb) => cb());
  });

  return {
    container,
    root,
    shell,
    body,
    divider: () => container.querySelector<HTMLDivElement>('.document-outline-divider'),
    slot: () => container.querySelector<HTMLDivElement>('.document-outline-slot'),
    setWidth(next: number) {
      width = next;
      act(() => {
        resizeCallbacks.forEach((cb) => cb());
      });
    },
  };
}

beforeEach(() => {
  localStorage.clear();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: false }));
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
  document.querySelectorAll('.resize-shield').forEach((el) => el.remove());
  localStorage.clear();
  vi.unstubAllGlobals();
});

describe('DocumentReaderLayout expanded outline resize', () => {
  it('clamps widths against explicit bounds and minimum content width, and parses saved preferences safely', () => {
    expect(maxOutlineWidth()).toBe(OUTLINE_MAX_WIDTH);
    expect(maxOutlineWidth(1400)).toBe(OUTLINE_MAX_WIDTH);
    expect(maxOutlineWidth(OUTLINE_WIDE_MIN_WIDTH)).toBe(
      OUTLINE_WIDE_MIN_WIDTH - OUTLINE_CONTENT_MIN_WIDTH - OUTLINE_DIVIDER_WIDTH,
    );
    expect(maxOutlineWidth(500)).toBe(OUTLINE_MIN_WIDTH);

    expect(clampOutlineWidth(Number.NaN)).toBe(OUTLINE_DEFAULT_WIDTH);
    expect(clampOutlineWidth(50)).toBe(OUTLINE_MIN_WIDTH);
    expect(clampOutlineWidth(900)).toBe(OUTLINE_MAX_WIDTH);
    expect(clampOutlineWidth(460, OUTLINE_WIDE_MIN_WIDTH)).toBe(
      OUTLINE_WIDE_MIN_WIDTH - OUTLINE_CONTENT_MIN_WIDTH - OUTLINE_DIVIDER_WIDTH,
    );
    expect(clampOutlineWidth(285.6, 1400)).toBe(286);

    expect(outlineWidth.get()).toBe(String(OUTLINE_DEFAULT_WIDTH));
    localStorage.setItem('river-pilot-document-outline-width', 'not-a-number');
    expect(outlineWidth.get()).toBe(String(OUTLINE_DEFAULT_WIDTH));
    localStorage.setItem('river-pilot-document-outline-width', '40');
    expect(outlineWidth.get()).toBe(String(OUTLINE_MIN_WIDTH));
    localStorage.setItem('river-pilot-document-outline-width', '999');
    expect(outlineWidth.get()).toBe(String(OUTLINE_MAX_WIDTH));
    localStorage.setItem('river-pilot-document-outline-width', '312');
    expect(outlineWidth.get()).toBe('312');
  });

  it('renders the resize divider only when wide, open, and having enough headings', () => {
    const short = mountLayout({ markdownHtml: SHORT_HTML });
    expect(short.divider()).toBeNull();

    const hidden = mountLayout({ outline: 'hidden' });
    expect(hidden.divider()).toBeNull();

    const narrow = mountLayout({ width: OUTLINE_WIDE_MIN_WIDTH - 1, outline: 'shown' });
    expect(narrow.divider()).toBeNull();

    narrow.setWidth(1400);
    const divider = narrow.divider();
    expect(divider).not.toBeNull();
    expect(divider!.getAttribute('role')).toBe('separator');
    expect(divider!.getAttribute('aria-orientation')).toBe('vertical');
    expect(divider!.getAttribute('aria-label')).toBe('Resize outline');
    expect(divider!.getAttribute('aria-valuemin')).toBe(String(OUTLINE_MIN_WIDTH));
    expect(divider!.getAttribute('aria-valuemax')).toBe(String(OUTLINE_MAX_WIDTH));
    expect(divider!.getAttribute('aria-valuenow')).toBe(String(OUTLINE_DEFAULT_WIDTH));
    expect(narrow.shell.style.getPropertyValue('--outline-width')).toBe(
      `${OUTLINE_DEFAULT_WIDTH}px`,
    );
  });

  it('drags to resize live, clamps min/max and content min, ignores non-primary pointers, and persists across remount and collapse/reopen', () => {
    const first = mountLayout({ width: 1400, outline: 'shown' });
    const divider = first.divider()!;

    // Secondary button and non-primary pointers do not initiate drag.
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', 200, { button: 2 }));
      divider.dispatchEvent(pointer('pointerdown', 200, { isPrimary: false }));
    });
    expect(divider.hasAttribute('data-dragging')).toBe(false);
    expect(document.querySelector('.resize-shield')).toBeNull();

    // Drag wider by +120 px (200 -> 320).
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', 200));
    });
    expect(divider.hasAttribute('data-dragging')).toBe(true);
    expect(first.shell.hasAttribute('data-outline-resizing')).toBe(true);
    expect(document.querySelector('.resize-shield')).not.toBeNull();

    // Moves from another pointerId are ignored.
    act(() => {
      window.dispatchEvent(pointer('pointermove', 380, { pointerId: 2 }));
    });
    expect(first.shell.style.getPropertyValue('--outline-width')).toBe('200px');

    act(() => {
      window.dispatchEvent(pointer('pointermove', 320));
    });
    expect(first.shell.style.getPropertyValue('--outline-width')).toBe('320px');
    expect(divider.getAttribute('aria-valuenow')).toBe('320');

    act(() => {
      window.dispatchEvent(pointer('pointerup', 320));
    });
    expect(divider.hasAttribute('data-dragging')).toBe(false);
    expect(first.shell.hasAttribute('data-outline-resizing')).toBe(false);
    expect(document.querySelector('.resize-shield')).toBeNull();
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('320');

    // Drag past lower bound clamps to OUTLINE_MIN_WIDTH.
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', 320));
      window.dispatchEvent(pointer('pointermove', 10));
      window.dispatchEvent(pointer('pointerup', 10));
    });
    expect(first.shell.style.getPropertyValue('--outline-width')).toBe(`${OUTLINE_MIN_WIDTH}px`);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe(
      String(OUTLINE_MIN_WIDTH),
    );

    // Drag past upper bound clamps to OUTLINE_MAX_WIDTH.
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', OUTLINE_MIN_WIDTH));
      window.dispatchEvent(pointer('pointermove', 900));
      window.dispatchEvent(pointer('pointerup', 900));
    });
    expect(first.shell.style.getPropertyValue('--outline-width')).toBe(`${OUTLINE_MAX_WIDTH}px`);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe(
      String(OUTLINE_MAX_WIDTH),
    );

    // Drag to a custom width (310 px), collapse & reopen, and remount: width persists.
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', OUTLINE_MAX_WIDTH));
      window.dispatchEvent(pointer('pointermove', 310));
      window.dispatchEvent(pointer('pointerup', 310));
    });
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('310');

    const toggle = first.container.querySelector<HTMLButtonElement>('.document-outline-toggle')!;
    act(() => {
      toggle.click();
    });
    expect(first.divider()).toBeNull();
    const reopen = first.container.querySelector<HTMLButtonElement>('.document-outline-reopen')!;
    act(() => {
      reopen.click();
    });
    expect(first.divider()).not.toBeNull();
    expect(first.shell.style.getPropertyValue('--outline-width')).toBe('310px');

    // Remounting a fresh layout restores the persisted width immediately.
    const second = mountLayout({ width: 1400 });
    expect(second.shell.style.getPropertyValue('--outline-width')).toBe('310px');
    expect(second.divider()!.getAttribute('aria-valuenow')).toBe('310');
  });

  it('clamps dynamically to minimum content width when the viewport narrows without overwriting the saved preference', () => {
    outlineWidth.set('460');
    const view = mountLayout({ width: 1400, outline: 'shown' });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('460px');

    // Narrow to the wide breakpoint (1020 px): content min (640 px) + 1 px divider caps outline at 379 px.
    const narrowMax = OUTLINE_WIDE_MIN_WIDTH - OUTLINE_CONTENT_MIN_WIDTH - OUTLINE_DIVIDER_WIDTH;
    view.setWidth(OUTLINE_WIDE_MIN_WIDTH);
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(view.divider()!.getAttribute('aria-valuemax')).toBe(String(narrowMax));
    expect(view.divider()!.getAttribute('aria-valuenow')).toBe(String(narrowMax));
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('460');

    // Trying to drag further right while clamped does not overwrite the saved 460 px preference.
    const divider = view.divider()!;
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', narrowMax));
      window.dispatchEvent(pointer('pointermove', narrowMax + 80));
      window.dispatchEvent(pointer('pointerup', narrowMax + 80));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('460');

    // No-op keyboard adjustments (ArrowRight / End while already clamped) also preserve saved 460 px.
    act(() => {
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('460');

    // Widening back restores the saved 460 px preference.
    view.setWidth(1400);
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('460px');
    expect(view.divider()!.getAttribute('aria-valuemax')).toBe(String(OUTLINE_MAX_WIDTH));

    // Shrinking the shell mid-drag re-clamps live and on release even without another pointermove.
    act(() => {
      view.divider()!.dispatchEvent(pointer('pointerdown', 460));
      window.dispatchEvent(pointer('pointermove', 440));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('440px');
    view.setWidth(OUTLINE_WIDE_MIN_WIDTH);
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(view.divider()!.getAttribute('aria-valuenow')).toBe(String(narrowMax));
    act(() => {
      window.dispatchEvent(pointer('pointerup', 440));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(view.divider()!.getAttribute('aria-valuenow')).toBe(String(narrowMax));
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe(String(narrowMax));

    // Shrinking the shell while holding pointerdown with no horizontal drag movement (including same-X moves)
    // reconciles display without overwriting the saved width.
    view.setWidth(1400);
    act(() => {
      outlineWidth.set('460');
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('460px');
    act(() => {
      view.divider()!.dispatchEvent(pointer('pointerdown', 460));
    });
    view.setWidth(OUTLINE_WIDE_MIN_WIDTH);
    act(() => {
      window.dispatchEvent(pointer('pointermove', 460));
      window.dispatchEvent(pointer('pointerup', 460));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${narrowMax}px`);
    expect(view.divider()!.getAttribute('aria-valuenow')).toBe(String(narrowMax));
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('460');
    view.setWidth(1400);
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('460px');
  });

  it('resets width to default on double-click and supports keyboard resizing', () => {
    outlineWidth.set('340');
    const view = mountLayout({ width: 1400, outline: 'shown' });
    const divider = view.divider()!;
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('340px');

    act(() => {
      divider.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${OUTLINE_DEFAULT_WIDTH}px`);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe(
      String(OUTLINE_DEFAULT_WIDTH),
    );

    act(() => {
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe('216px');
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('216');

    act(() => {
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${OUTLINE_MIN_WIDTH}px`);

    act(() => {
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(`${OUTLINE_MAX_WIDTH}px`);

    act(() => {
      divider.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
    });
    expect(view.shell.style.getPropertyValue('--outline-width')).toBe(
      `${OUTLINE_MAX_WIDTH - 16}px`,
    );
  });

  it('cleans up drag state across pointercancel, blur, lostpointercapture, collapse, narrow resize, and unmount', () => {
    const view = mountLayout({ width: 1400, outline: 'shown' });
    const divider = view.divider()!;

    for (const end of ['pointercancel', 'blur', 'lostpointercapture'] as const) {
      act(() => {
        divider.dispatchEvent(pointer('pointerdown', 200));
        window.dispatchEvent(pointer('pointermove', 250));
      });
      expect(divider.hasAttribute('data-dragging')).toBe(true);
      expect(document.querySelector('.resize-shield')).not.toBeNull();

      act(() => {
        if (end === 'blur') window.dispatchEvent(new Event('blur'));
        else if (end === 'lostpointercapture') divider.dispatchEvent(pointer(end, 250));
        else window.dispatchEvent(pointer(end, 250));
      });
      expect(divider.hasAttribute('data-dragging')).toBe(false);
      expect(view.shell.hasAttribute('data-outline-resizing')).toBe(false);
      expect(document.querySelector('.resize-shield')).toBeNull();
    }

    // Collapsing mid-drag aborts cleanly without persisting the uncommitted drag width.
    act(() => {
      outlineWidth.set('220');
    });
    act(() => {
      divider.dispatchEvent(pointer('pointerdown', 220));
      window.dispatchEvent(pointer('pointermove', 340));
    });
    expect(document.querySelector('.resize-shield')).not.toBeNull();
    act(() => {
      outlineShown.set('hidden');
    });
    expect(document.querySelector('.resize-shield')).toBeNull();
    expect(view.shell.hasAttribute('data-outline-resizing')).toBe(false);
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('220');

    // Narrowing mid-drag aborts cleanly.
    act(() => {
      outlineShown.set('shown');
    });
    act(() => {
      view.divider()!.dispatchEvent(pointer('pointerdown', 220));
      window.dispatchEvent(pointer('pointermove', 300));
    });
    expect(document.querySelector('.resize-shield')).not.toBeNull();
    view.setWidth(800);
    expect(document.querySelector('.resize-shield')).toBeNull();
    expect(localStorage.getItem('river-pilot-document-outline-width')).toBe('220');

    // Unmounting mid-drag removes the resize shield cleanly.
    view.setWidth(1400);
    act(() => {
      view.divider()!.dispatchEvent(pointer('pointerdown', 220));
      window.dispatchEvent(pointer('pointermove', 300));
    });
    expect(document.querySelector('.resize-shield')).not.toBeNull();
    act(() => {
      view.root.unmount();
    });
    expect(document.querySelector('.resize-shield')).toBeNull();
  });
});
