import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import { useEscapePreview } from './hooks';
import { WORKSPACE_FRAME_INTERACT } from './pagePreview';
import { PIN_STROKE_PATH } from './StatusDock';
import { storedPreference } from './storedPreference';

export interface OutlineHeading {
  id: string;
  text: string;
  /** Normalized depth starting at 0 for the highest heading level present. */
  depth: number;
  level: number;
}

/** Minimum headings required before the auto-outline rail appears. */
export const MIN_OUTLINE_HEADINGS = 3;

/** Pointer-bridge grace delay before closing the hover outline popover. */
export const OUTLINE_PREVIEW_HIDE_DELAY_MS = 100;

/** Duration of the hover outline popover open/close transition. */
export const OUTLINE_PREVIEW_EXIT_MS = 150;

const OUTLINE_POPOVER_WIDTH = 204;
const OUTLINE_POPOVER_GAP = 8;
const OUTLINE_POPOVER_EDGE = 8;
const OUTLINE_POPOVER_MIN_HEIGHT = 120;
const TABBABLE_SELECTOR =
  'a[href], button:not(:disabled), input:not([type="hidden"]):not(:disabled), textarea:not(:disabled), select:not(:disabled), [tabindex]:not([tabindex="-1"])';

type PreviewPhase = 'closed' | 'entering' | 'open' | 'closing';

interface PopoverLayout {
  left: number;
  top: number;
  width: number;
  maxHeight: number;
  bridgeLeft: number;
  bridgeTop: number;
  bridgeWidth: number;
  bridgeHeight: number;
}

function samePopoverLayout(a: PopoverLayout | null, b: PopoverLayout): boolean {
  return (
    !!a &&
    a.left === b.left &&
    a.top === b.top &&
    a.width === b.width &&
    a.maxHeight === b.maxHeight &&
    a.bridgeLeft === b.bridgeLeft &&
    a.bridgeTop === b.bridgeTop &&
    a.bridgeWidth === b.bridgeWidth &&
    a.bridgeHeight === b.bridgeHeight
  );
}

function isFocusableCandidate(element: HTMLElement, exclude: HTMLElement | null): boolean {
  if (exclude?.contains(element)) return false;
  if (element.closest('[hidden], [inert]')) return false;
  if (element.getAttribute('aria-hidden') === 'true') return false;
  for (let node: HTMLElement | null = element; node; node = node.parentElement) {
    const style = getComputedStyle(node);
    if (style.display === 'none' || style.visibility === 'hidden') return false;
  }
  return true;
}

function focusNextTabbableAfter(
  anchor: HTMLElement | null,
  scroller: HTMLElement | null,
  exclude: HTMLElement | null,
): boolean {
  const candidates: HTMLElement[] = [];
  if (scroller && scroller.tabIndex >= 0) candidates.push(scroller);
  if (scroller) {
    candidates.push(...scroller.querySelectorAll<HTMLElement>(TABBABLE_SELECTOR));
  }
  if (anchor) {
    const all = [...document.querySelectorAll<HTMLElement>(TABBABLE_SELECTOR)];
    const index = all.indexOf(anchor);
    if (index >= 0) candidates.push(...all.slice(index + 1));
  }
  const seen = new Set<HTMLElement>();
  for (const candidate of candidates) {
    if (seen.has(candidate)) continue;
    seen.add(candidate);
    if (!isFocusableCandidate(candidate, exclude)) continue;
    candidate.focus();
    if (document.activeElement === candidate) return true;
  }
  return false;
}

function prefersReducedMotion(): boolean {
  return window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
}

function measurePopoverLayout(
  button: HTMLElement | null,
  shell: HTMLElement | null,
): PopoverLayout {
  const viewportWidth = window.innerWidth || 1280;
  const viewportHeight = window.innerHeight || 800;
  const buttonRect = button?.getBoundingClientRect();
  const shellRect = shell?.getBoundingClientRect();

  const width = Math.min(
    OUTLINE_POPOVER_WIDTH,
    Math.max(160, viewportWidth - OUTLINE_POPOVER_EDGE * 2),
  );
  const anchorLeft =
    buttonRect && buttonRect.width > 0 ? buttonRect.left : (shellRect?.left ?? 0) + 6;
  const left = Math.max(
    OUTLINE_POPOVER_EDGE,
    Math.min(anchorLeft, viewportWidth - width - OUTLINE_POPOVER_EDGE),
  );

  const buttonBottom = buttonRect ? buttonRect.bottom : OUTLINE_POPOVER_EDGE;
  const rawTop = buttonBottom + OUTLINE_POPOVER_GAP;
  const paneBottom =
    shellRect && shellRect.height > 0
      ? Math.min(shellRect.bottom - 10, viewportHeight - OUTLINE_POPOVER_EDGE)
      : viewportHeight - OUTLINE_POPOVER_EDGE;
  const maxBottom = Math.max(OUTLINE_POPOVER_EDGE + OUTLINE_POPOVER_MIN_HEIGHT, paneBottom);
  const top = Math.max(
    OUTLINE_POPOVER_EDGE,
    Math.min(rawTop, maxBottom - OUTLINE_POPOVER_MIN_HEIGHT),
  );
  const maxHeight = Math.max(OUTLINE_POPOVER_MIN_HEIGHT, maxBottom - top);

  const bridgeLeft = buttonRect && buttonRect.width > 0 ? Math.min(left, buttonRect.left) : left;
  const bridgeRight =
    buttonRect && buttonRect.width > 0 ? Math.max(left + width, buttonRect.right) : left + width;
  const bridgeTop = Math.max(0, buttonBottom - 1);
  const bridgeHeight = Math.max(OUTLINE_POPOVER_GAP + 2, top - bridgeTop + 1);

  return {
    left,
    top,
    width,
    maxHeight,
    bridgeLeft,
    bridgeTop,
    bridgeWidth: Math.max(width, bridgeRight - bridgeLeft),
    bridgeHeight,
  };
}

/** Collects navigable h1–h3 headings inside `root`, skipping headings inside tables or code blocks. */
export function collectHeadings(root: HTMLElement): OutlineHeading[] {
  for (const stale of root.querySelectorAll<HTMLElement>('[data-outline-id]')) {
    delete stale.dataset.outlineId;
  }
  const nodes = [...root.querySelectorAll<HTMLElement>('h1, h2, h3')].filter(
    (heading) => !heading.closest('table, pre, .document-outline'),
  );
  const raw: { node: HTMLElement; text: string; level: number }[] = [];
  for (const node of nodes) {
    const text = (node.textContent ?? '').replace(/\s+/g, ' ').trim();
    if (!text) continue;
    const level = Number(node.tagName.slice(1));
    raw.push({ node, text, level });
  }
  if (raw.length === 0) return [];
  const minLevel = Math.min(...raw.map((entry) => entry.level));
  return raw.map((entry, index) => {
    const id = `doc-heading-${index}`;
    entry.node.dataset.outlineId = id;
    return {
      id,
      text: entry.text,
      level: entry.level,
      depth: Math.max(0, entry.level - minLevel),
    };
  });
}

function sameHeadings(a: readonly OutlineHeading[], b: readonly OutlineHeading[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].id !== b[i].id || a[i].text !== b[i].text || a[i].depth !== b[i].depth) return false;
  }
  return true;
}

/**
 * Whether the outline rail shows, for every document on this device: hiding it
 * in one document hides it in all of them, across thread switches and restarts.
 */
export const outlineShown = storedPreference('river-pilot-document-outline', (saved) =>
  saved === 'hidden' ? 'hidden' : 'shown',
);

/**
 * Wraps any rendered Markdown preview (Brief, Plan, Markdown file, or opened Reply) with a
 * responsive auto-generated Outline rail on wide viewports when the document has ≥3 headings.
 */
export const DocumentReaderLayout = memo(function DocumentReaderLayout({
  scroller,
  contentKey,
  children,
}: {
  scroller: RefObject<HTMLElement | null>;
  /** Changes when the document source updates, prompting a fresh heading scan. */
  contentKey?: string | number;
  children: ReactNode;
}) {
  const [headings, setHeadings] = useState<OutlineHeading[]>([]);
  const [activeId, setActiveId] = useState<string>('');
  const [wide, setWide] = useState(false);
  const [previewPhase, setPreviewPhase] = useState<PreviewPhase>('closed');
  const [popoverLayout, setPopoverLayout] = useState<PopoverLayout | null>(null);
  const popoverId = useId();
  const shellRef = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const reopenRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLElement>(null);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout>>(undefined);
  const layoutFrameRef = useRef<number>(0);
  const previewMountedRef = useRef(false);
  const pointerOverRef = useRef(false);
  const focusWithinRef = useRef(false);
  const suppressFocusOpenRef = useRef(false);
  const pointerDownOnReopenRef = useRef(false);
  const pointerDownInPopoverRef = useRef(false);
  const pendingFocusRef = useRef(false);
  const raf = useRef<number>(0);

  const isOpen = outlineShown.use() === 'shown';
  const hasOutline = headings.length >= MIN_OUTLINE_HEADINGS;
  const canPreview = hasOutline && wide && !isOpen;

  const [prevCanPreview, setPrevCanPreview] = useState(canPreview);
  if (prevCanPreview !== canPreview) {
    setPrevCanPreview(canPreview);
    if (!canPreview && previewPhase !== 'closed') {
      setPreviewPhase('closed');
    }
  }

  const effectivePhase: PreviewPhase = canPreview ? previewPhase : 'closed';
  const previewActive = effectivePhase === 'entering' || effectivePhase === 'open';
  const previewMounted = effectivePhase !== 'closed';
  const previewVisualOpen = effectivePhase === 'open';

  useLayoutEffect(() => {
    previewMountedRef.current = previewMounted;
  }, [previewMounted]);

  const clearHideTimer = useCallback(() => {
    if (hideTimerRef.current !== undefined) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = undefined;
    }
  }, []);

  const closePreviewImmediate = useCallback(() => {
    clearHideTimer();
    cancelAnimationFrame(layoutFrameRef.current);
    layoutFrameRef.current = 0;
    pointerOverRef.current = false;
    focusWithinRef.current = false;
    setPreviewPhase('closed');
  }, [clearHideTimer]);

  const closePreviewAnimated = useCallback(() => {
    clearHideTimer();
    setPreviewPhase((phase) => {
      if (phase === 'closed' || phase === 'closing') return phase;
      if (phase === 'open' && !prefersReducedMotion()) return 'closing';
      return 'closed';
    });
  }, [clearHideTimer]);

  const updatePopoverLayout = useCallback(() => {
    const shell = shellRef.current;
    if (shell && shell.clientWidth === 0) {
      closePreviewImmediate();
      return;
    }
    const next = measurePopoverLayout(reopenRef.current, shell);
    setPopoverLayout((previous) => (samePopoverLayout(previous, next) ? previous : next));
  }, [closePreviewImmediate]);

  const schedulePopoverLayoutUpdate = useCallback(() => {
    if (layoutFrameRef.current) return;
    let ran = false;
    const id = requestAnimationFrame(() => {
      ran = true;
      layoutFrameRef.current = 0;
      if (previewMountedRef.current) updatePopoverLayout();
    });
    if (!ran) layoutFrameRef.current = id;
  }, [updatePopoverLayout]);

  const markWorkspaceActive = useCallback(() => {
    if (shellRef.current?.closest('.document-pane')) {
      window.dispatchEvent(new Event(WORKSPACE_FRAME_INTERACT));
    }
  }, []);

  const openPreview = useCallback(() => {
    clearHideTimer();
    if (!canPreview) return;
    const next = measurePopoverLayout(reopenRef.current, shellRef.current);
    setPopoverLayout((previous) => (samePopoverLayout(previous, next) ? previous : next));
    setPreviewPhase((phase) => {
      if (phase === 'open' || phase === 'closing' || prefersReducedMotion()) return 'open';
      return 'entering';
    });
  }, [canPreview, clearHideTimer]);

  const schedulePreviewHide = useCallback(() => {
    clearHideTimer();
    if (!canPreview || focusWithinRef.current) return;
    hideTimerRef.current = setTimeout(() => {
      hideTimerRef.current = undefined;
      if (!pointerOverRef.current && !focusWithinRef.current) {
        closePreviewAnimated();
      }
    }, OUTLINE_PREVIEW_HIDE_DELAY_MS);
  }, [canPreview, clearHideTimer, closePreviewAnimated]);

  const setOpen = (next: boolean) => {
    pendingFocusRef.current = true;
    outlineShown.set(next ? 'shown' : 'hidden');
  };

  const pinOutline = () => {
    pointerDownOnReopenRef.current = false;
    closePreviewImmediate();
    setOpen(true);
  };

  const dismissPreviewOnEscape = useCallback(() => {
    clearHideTimer();
    pointerOverRef.current = false;
    focusWithinRef.current = false;
    if (popoverRef.current?.contains(document.activeElement)) {
      suppressFocusOpenRef.current = true;
      reopenRef.current?.focus({ preventScroll: true });
      suppressFocusOpenRef.current = false;
    }
    closePreviewAnimated();
  }, [clearHideTimer, closePreviewAnimated]);

  useEscapePreview(previewActive, dismissPreviewOnEscape);

  useEffect(() => {
    if (!canPreview) {
      clearHideTimer();
      pointerOverRef.current = false;
      focusWithinRef.current = false;
    }
  }, [canPreview, clearHideTimer]);

  useEffect(
    () => () => {
      clearHideTimer();
      cancelAnimationFrame(layoutFrameRef.current);
    },
    [clearHideTimer],
  );

  useEffect(() => {
    if (effectivePhase !== 'entering') return;
    // Flush initial closed styles on the newly mounted popover so WebKit always
    // interpolates cleanly from `data-state="closed"` to `data-state="open"`.
    popoverRef.current?.getBoundingClientRect();
    const frame = requestAnimationFrame(() => {
      setPreviewPhase((phase) => (phase === 'entering' ? 'open' : phase));
    });
    return () => cancelAnimationFrame(frame);
  }, [effectivePhase]);

  useEffect(() => {
    if (effectivePhase !== 'closing') return;
    const timer = setTimeout(() => {
      setPreviewPhase((phase) => (phase === 'closing' ? 'closed' : phase));
    }, OUTLINE_PREVIEW_EXIT_MS);
    return () => clearTimeout(timer);
  }, [effectivePhase]);

  useEffect(() => {
    if (!previewMounted) return;
    const onResize = () => schedulePopoverLayoutUpdate();
    // Only remeasure when an ancestor of the anchor scrolls; unrelated scrollers (chat, sidebar,
    // document body, or the popover list itself) never move the trigger button.
    const onScroll = (event: Event) => {
      const target = event.target;
      const anchor = reopenRef.current;
      if (
        target === document ||
        target === window ||
        (target instanceof Node && anchor && target.contains(anchor))
      ) {
        schedulePopoverLayoutUpdate();
      }
    };
    const onWindowBlur = () => closePreviewImmediate();
    window.addEventListener('resize', onResize);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('blur', onWindowBlur);

    // Track position-only layout shifts (pane mirroring, sidebar toggles, splitter drags)
    // that move `.document-pane` without firing `window.resize`.
    const appShell = shellRef.current?.closest('.app');
    let appMutationObserver: MutationObserver | undefined;
    if (appShell) {
      appMutationObserver = new MutationObserver(schedulePopoverLayoutUpdate);
      appMutationObserver.observe(appShell, {
        attributes: true,
        attributeFilter: [
          'style',
          'data-mirror',
          'data-left',
          'data-right',
          'data-pane',
          'data-layout',
          'data-sheet',
        ],
      });
    }
    const anchorResizeObserver = new ResizeObserver(schedulePopoverLayoutUpdate);
    if (reopenRef.current) anchorResizeObserver.observe(reopenRef.current);
    if (appShell) anchorResizeObserver.observe(appShell);

    return () => {
      cancelAnimationFrame(layoutFrameRef.current);
      layoutFrameRef.current = 0;
      window.removeEventListener('resize', onResize);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('blur', onWindowBlur);
      appMutationObserver?.disconnect();
      anchorResizeObserver.disconnect();
    };
  }, [previewMounted, schedulePopoverLayoutUpdate, closePreviewImmediate]);

  useEffect(() => {
    if (!pendingFocusRef.current) return;
    pendingFocusRef.current = false;
    if (isOpen) {
      toggleRef.current?.focus({ preventScroll: true });
    } else {
      // Collapsing moves focus onto the rail button without popping the hover preview right back open.
      suppressFocusOpenRef.current = true;
      reopenRef.current?.focus({ preventScroll: true });
      suppressFocusOpenRef.current = false;
    }
  }, [isOpen]);

  useEffect(() => {
    const shell = shellRef.current;
    const root = scroller.current;
    if (!shell || !root) return;
    const measure = () => {
      // Skip hidden tabs (`display: none`) so background tabs neither rerender nor flash on switch,
      // while closing any portaled preview popover that belonged to the hidden tab.
      if (shell.clientWidth === 0 || root.clientWidth === 0) {
        closePreviewImmediate();
        return;
      }
      setWide(shell.clientWidth >= 1020);
      const style = getComputedStyle(root);
      const pad = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
      const available = Math.max(0, root.clientWidth - pad);
      if (available > 0) root.style.setProperty('--doc-available-width', `${available}px`);
      if (previewMountedRef.current) schedulePopoverLayoutUpdate();
    };
    const frame = requestAnimationFrame(measure);
    const observer = new ResizeObserver(measure);
    observer.observe(shell);
    observer.observe(root);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      root.style.removeProperty('--doc-available-width');
    };
  }, [scroller, closePreviewImmediate, schedulePopoverLayoutUpdate]);

  const scan = useCallback(() => {
    const root = scroller.current;
    if (!root) return;
    const found = collectHeadings(root);
    setHeadings((previous) => (sameHeadings(previous, found) ? previous : found));
    setActiveId((previous) => {
      if (found.length === 0) return '';
      if (found.some((entry) => entry.id === previous)) return previous;
      return found[0].id;
    });
  }, [scroller]);

  useEffect(() => {
    const root = scroller.current;
    if (!root) return;
    const frame = requestAnimationFrame(scan);
    const observer = new MutationObserver(() => {
      cancelAnimationFrame(raf.current);
      raf.current = requestAnimationFrame(scan);
    });
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    return () => {
      cancelAnimationFrame(frame);
      cancelAnimationFrame(raf.current);
      observer.disconnect();
    };
  }, [scroller, contentKey, scan]);

  useEffect(() => {
    const root = scroller.current;
    if (!root || !hasOutline) return;
    let pending = 0;
    const updateActive = () => {
      pending = 0;
      const nodes = root.querySelectorAll<HTMLElement>('[data-outline-id]');
      if (nodes.length === 0) return;
      // When scrolled all the way to the bottom, highlight the last heading even if it sits below the threshold.
      if (
        root.scrollHeight > root.clientHeight + 2 &&
        root.scrollTop + root.clientHeight >= root.scrollHeight - 2
      ) {
        const last = nodes[nodes.length - 1]?.dataset.outlineId ?? headings.at(-1)?.id ?? '';
        setActiveId((previous) => (previous === last ? previous : last));
        return;
      }
      const rootTop = root.getBoundingClientRect().top;
      const threshold = rootTop + 56;
      let current = headings[0]?.id ?? '';
      for (const node of nodes) {
        if (node.getBoundingClientRect().top <= threshold) {
          current = node.dataset.outlineId ?? current;
        } else {
          break;
        }
      }
      setActiveId((previous) => (previous === current ? previous : current));
    };
    const onScroll = () => {
      if (!pending) pending = requestAnimationFrame(updateActive);
    };
    const initial = requestAnimationFrame(updateActive);
    root.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      cancelAnimationFrame(initial);
      if (pending) cancelAnimationFrame(pending);
      root.removeEventListener('scroll', onScroll);
    };
  }, [scroller, hasOutline, headings]);

  const jumpTo = (id: string) => {
    const root = scroller.current;
    if (!root) return;
    const target = root.querySelector<HTMLElement>(`[data-outline-id="${id}"]`);
    if (!target) return;
    const offset =
      target.getBoundingClientRect().top - root.getBoundingClientRect().top + root.scrollTop - 16;
    const reduced = prefersReducedMotion();
    if (typeof root.scrollTo === 'function') {
      root.scrollTo({ top: Math.max(0, offset), behavior: reduced ? 'auto' : 'smooth' });
    } else {
      root.scrollTop = Math.max(0, offset);
    }
    setActiveId(id);
  };

  const handlePreviewBlur = (event: FocusEvent<HTMLElement>) => {
    pointerDownOnReopenRef.current = false;
    pointerDownInPopoverRef.current = false;
    const next = event.relatedTarget;
    if (
      next instanceof Node &&
      (reopenRef.current?.contains(next) || popoverRef.current?.contains(next))
    ) {
      return;
    }
    focusWithinRef.current = false;
    if (!pointerOverRef.current) {
      clearHideTimer();
      closePreviewAnimated();
    }
  };

  const handleReopenKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === 'Tab' && !event.shiftKey && previewActive) {
      const first = popoverRef.current?.querySelector<HTMLButtonElement>(
        '.document-outline-list button',
      );
      if (first) {
        event.preventDefault();
        first.focus();
      }
    }
  };

  const handlePopoverKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key !== 'Tab') return;
    const buttons = popoverRef.current?.querySelectorAll<HTMLButtonElement>(
      '.document-outline-list button',
    );
    if (!buttons || buttons.length === 0) return;
    if (event.shiftKey && document.activeElement === buttons[0]) {
      event.preventDefault();
      reopenRef.current?.focus();
    } else if (!event.shiftKey && document.activeElement === buttons[buttons.length - 1]) {
      focusWithinRef.current = false;
      closePreviewAnimated();
      event.preventDefault();
      if (!focusNextTabbableAfter(reopenRef.current, scroller.current, popoverRef.current)) {
        suppressFocusOpenRef.current = true;
        reopenRef.current?.focus({ preventScroll: true });
        suppressFocusOpenRef.current = false;
      }
    }
  };

  const renderOutlineList = (inPopover: boolean) => (
    <ol className="document-outline-list">
      {headings.map((heading) => (
        <li key={heading.id} data-depth={heading.depth}>
          <button
            type="button"
            className={activeId === heading.id ? 'active' : undefined}
            aria-current={activeId === heading.id ? 'location' : undefined}
            title={heading.text}
            onPointerDown={
              inPopover
                ? () => {
                    pointerDownInPopoverRef.current = true;
                  }
                : undefined
            }
            onMouseDown={
              inPopover
                ? (event) => {
                    pointerDownInPopoverRef.current = true;
                    event.preventDefault();
                  }
                : undefined
            }
            onClick={(event) => {
              if (inPopover) {
                const fromPointer = pointerDownInPopoverRef.current || event.detail > 0;
                pointerDownInPopoverRef.current = false;
                if (fromPointer) {
                  focusWithinRef.current = false;
                  if (
                    document.activeElement instanceof HTMLElement &&
                    popoverRef.current?.contains(document.activeElement)
                  ) {
                    document.activeElement.blur();
                  }
                }
              }
              jumpTo(heading.id);
            }}
          >
            {heading.text}
          </button>
        </li>
      ))}
    </ol>
  );

  const reopenLabel = previewActive ? 'Pin outline open' : 'Show outline';

  return (
    <div
      ref={shellRef}
      data-wide={wide ? '' : undefined}
      className={`document-reader-shell${hasOutline ? ' has-outline' : ''}${hasOutline && isOpen ? ' outline-open' : ''}`}
    >
      {hasOutline && (
        <div
          className="document-outline-slot"
          data-open={isOpen ? 'true' : 'false'}
          data-find-skip=""
        >
          {isOpen ? (
            <nav className="document-outline" aria-label="Document outline" data-find-skip="">
              <div className="document-outline-header">
                <span>Outline</span>
                <button
                  ref={toggleRef}
                  type="button"
                  className="document-outline-toggle"
                  aria-label="Hide outline"
                  title="Hide outline"
                  onClick={() => setOpen(false)}
                >
                  <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
                    <path
                      d="M7.5 2.5 4 6l3.5 3.5"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.4"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
              </div>
              {renderOutlineList(false)}
            </nav>
          ) : (
            <div className="document-outline-rail" data-find-skip="">
              <button
                ref={reopenRef}
                type="button"
                className="document-outline-reopen"
                aria-label={reopenLabel}
                title={reopenLabel}
                aria-expanded={previewActive}
                aria-controls={previewMounted ? popoverId : undefined}
                data-preview={previewActive ? 'open' : undefined}
                onClick={pinOutline}
                onPointerDown={() => {
                  pointerDownOnReopenRef.current = true;
                }}
                onMouseEnter={() => {
                  pointerOverRef.current = true;
                  openPreview();
                }}
                onMouseLeave={() => {
                  pointerDownOnReopenRef.current = false;
                  pointerOverRef.current = false;
                  schedulePreviewHide();
                }}
                onFocus={() => {
                  const fromPointer = pointerDownOnReopenRef.current;
                  pointerDownOnReopenRef.current = false;
                  if (suppressFocusOpenRef.current || fromPointer) return;
                  focusWithinRef.current = true;
                  openPreview();
                }}
                onBlur={handlePreviewBlur}
                onKeyDown={handleReopenKeyDown}
              >
                {previewActive ? (
                  <svg
                    viewBox="0 0 24 24"
                    width="14"
                    height="14"
                    aria-hidden="true"
                    data-outline-icon="pin"
                  >
                    <path
                      d={PIN_STROKE_PATH}
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.9"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                ) : (
                  <svg
                    viewBox="0 0 16 16"
                    width="14"
                    height="14"
                    aria-hidden="true"
                    data-outline-icon="outline"
                  >
                    <path
                      d="M3 4h10M3 8h7M3 12h9"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.4"
                      strokeLinecap="round"
                    />
                  </svg>
                )}
              </button>
            </div>
          )}
        </div>
      )}
      {previewMounted &&
        popoverLayout &&
        createPortal(
          <>
            {previewActive && (
              <div
                aria-hidden="true"
                className="document-outline-bridge"
                style={{
                  left: `${popoverLayout.bridgeLeft}px`,
                  top: `${popoverLayout.bridgeTop}px`,
                  width: `${popoverLayout.bridgeWidth}px`,
                  height: `${popoverLayout.bridgeHeight}px`,
                }}
                onMouseEnter={() => {
                  pointerOverRef.current = true;
                  openPreview();
                }}
                onMouseLeave={() => {
                  pointerOverRef.current = false;
                  schedulePreviewHide();
                }}
              />
            )}
            <nav
              ref={popoverRef}
              id={popoverId}
              className="document-outline-popover"
              aria-label="Document outline preview"
              data-state={previewVisualOpen ? 'open' : 'closed'}
              data-find-skip=""
              inert={!previewActive}
              style={{
                left: `${popoverLayout.left}px`,
                top: `${popoverLayout.top}px`,
                width: `${popoverLayout.width}px`,
                maxHeight: `${popoverLayout.maxHeight}px`,
              }}
              onMouseEnter={() => {
                pointerOverRef.current = true;
                openPreview();
              }}
              onMouseLeave={() => {
                pointerDownInPopoverRef.current = false;
                pointerOverRef.current = false;
                schedulePreviewHide();
              }}
              onPointerDown={markWorkspaceActive}
              onClick={markWorkspaceActive}
              onFocus={() => {
                if (pointerDownInPopoverRef.current) return;
                focusWithinRef.current = true;
                clearHideTimer();
                markWorkspaceActive();
              }}
              onBlur={handlePreviewBlur}
              onKeyDown={handlePopoverKeyDown}
            >
              <div className="document-outline-header">
                <span>Outline</span>
              </div>
              {renderOutlineList(true)}
            </nav>
          </>,
          document.body,
        )}
      {children}
    </div>
  );
});
