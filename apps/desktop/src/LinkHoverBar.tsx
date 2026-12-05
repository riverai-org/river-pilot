import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  copyLinkPath,
  copyLinkReference,
  copyLinkUrl,
  externalBrowserClickLabel,
  openLinkDefaultBrowser,
} from './linkActions';
import { placeAboveWithSide } from './placement';
import { report } from './report';

/** Delay before showing the hover bar on cold hover; matches `ThreadTooltip`. */
const SHOW_DELAY_MS = 150;
/** Warm window after hiding during which hovering another link shows immediately. */
const WARM_WINDOW_MS = 200;
/** Short grace when leaving a link so slight diagonal entry reaches the bar, while moving away dismisses snappily. */
const ANCHOR_LEAVE_MS = 65;
/** Short grace when leaving the bar itself (e.g. moving back down onto the link vs away). */
const BAR_LEAVE_MS = 50;
/** Tight vertical spacing between the hovered link line and the hover bar (covered by `::before` bridge). */
const HOVER_BAR_GAP_PX = 4;

interface HoverState {
  anchor: HTMLElement;
  copyValue: string;
  copyKind: 'url' | 'path' | 'reference';
  dest?: string;
  host?: string;
  externalUrl?: string;
  threadId?: string;
  /** Index into `anchor.getClientRects()` for multi-line wrapped links, preserved across scroll. */
  rectIndex?: number;
}

function closestRectIndex(anchor: HTMLElement, pointerY?: number): number | undefined {
  if (pointerY === undefined) return undefined;
  const rects = anchor.getClientRects?.();
  if (!rects || rects.length <= 1) return undefined;
  let bestIndex: number | undefined;
  let bestDist = Infinity;
  for (let i = 0; i < rects.length; i++) {
    const rect = rects[i];
    if (rect.width <= 0 || rect.height <= 0) continue;
    const dist =
      pointerY < rect.top
        ? rect.top - pointerY
        : pointerY > rect.bottom
          ? pointerY - rect.bottom
          : 0;
    if (dist < bestDist) {
      bestDist = dist;
      bestIndex = i;
    }
  }
  return bestIndex;
}

function anchorRect(anchor: HTMLElement, rectIndex?: number): DOMRect {
  if (rectIndex !== undefined) {
    const rect = anchor.getClientRects?.()[rectIndex];
    if (rect && rect.width > 0 && rect.height > 0) return rect;
  }
  return anchor.getBoundingClientRect();
}

function positionBar(bar: HTMLElement, current: HoverState) {
  const rect = anchorRect(current.anchor, current.rectIndex);
  const side = placeAboveWithSide(bar, rect, HOVER_BAR_GAP_PX);
  bar.dataset.side = side;
  const barRect = bar.getBoundingClientRect();
  const gap =
    side === 'above'
      ? Math.max(0, Math.ceil(rect.top - barRect.bottom))
      : Math.max(0, Math.ceil(barRect.top - rect.bottom));
  bar.style.setProperty('--link-hover-bridge', `${gap}px`);
}

function readHoverTarget(element: HTMLElement, pointerY?: number): HoverState | undefined {
  const copyValue = element.dataset.linkCopy;
  if (!copyValue) return undefined;
  const rawKind = element.dataset.linkCopyKind;
  const copyKind =
    rawKind === 'path' || rawKind === 'reference' || rawKind === 'url' ? rawKind : 'url';
  return {
    anchor: element,
    copyValue,
    copyKind,
    dest: element.dataset.linkDest || undefined,
    host: element.dataset.linkHost || undefined,
    externalUrl: element.dataset.linkExternalUrl || undefined,
    threadId: element.dataset.linkThread || undefined,
    rectIndex: closestRectIndex(element, pointerY),
  };
}

/**
 * Single delegated top-layer hover bar for chat/document links (`popover="manual"`).
 * Renders minimal, non-redundant controls without mutating link DOM or shifting layout:
 * - Literal URLs / visible-path chips show only the action icon(s) (`[Copy]`, plus `[↗]` for web).
 * - Labeled links show the compact destination (`domain/path` or resolved path) alongside actions.
 */
export function LinkHoverBar() {
  const barRef = useRef<HTMLDivElement>(null);
  const shownBar = useRef<HTMLDivElement | null>(null);
  const [state, setState] = useState<HoverState>();
  const [copied, setCopied] = useState(false);
  const modalDialog = state?.anchor.closest('dialog[open]') ?? null;

  const stateRef = useRef<HoverState | undefined>(undefined);
  useLayoutEffect(() => {
    stateRef.current = state;
  }, [state]);

  const overAnchor = useRef<HTMLElement | undefined>(undefined);
  const overBar = useRef(false);
  const showTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const hideTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const copiedTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const lastHiddenAt = useRef(0);

  useEffect(() => {
    const clearTimers = () => {
      clearTimeout(showTimer.current);
      clearTimeout(hideTimer.current);
    };
    const hideNow = () => {
      clearTimers();
      overAnchor.current = undefined;
      if (stateRef.current) {
        lastHiddenAt.current = Date.now();
        setState(undefined);
        setCopied(false);
      }
    };
    const scheduleHide = (delay = ANCHOR_LEAVE_MS) => {
      clearTimeout(showTimer.current);
      clearTimeout(hideTimer.current);
      hideTimer.current = setTimeout(() => {
        if (!overBar.current && !overAnchor.current) hideNow();
      }, delay);
    };
    const scheduleShow = (target: HTMLElement, pointerY?: number) => {
      const next = readHoverTarget(target, pointerY);
      if (!next) return;
      clearTimeout(hideTimer.current);
      if (stateRef.current?.anchor === target && stateRef.current.rectIndex === next.rectIndex) {
        return;
      }
      const warm = !!stateRef.current || Date.now() - lastHiddenAt.current < WARM_WINDOW_MS;
      clearTimeout(showTimer.current);
      if (warm) {
        setCopied(false);
        setState(next);
      } else {
        showTimer.current = setTimeout(() => {
          if (overAnchor.current === target && target.isConnected) {
            setCopied(false);
            setState(readHoverTarget(target, pointerY));
          }
        }, SHOW_DELAY_MS);
      }
    };

    const onMouseOver = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (barRef.current?.contains(target)) {
        overBar.current = true;
        overAnchor.current = undefined;
        clearTimeout(hideTimer.current);
        return;
      }
      const wasOverBar = overBar.current;
      overBar.current = false;
      const link = target.closest<HTMLElement>('[data-link-copy]');
      if (link) {
        const nextIndex = closestRectIndex(link, event.clientY);
        if (
          link === overAnchor.current &&
          !wasOverBar &&
          nextIndex === stateRef.current?.rectIndex
        ) {
          return;
        }
        overAnchor.current = link;
        scheduleShow(link, event.clientY);
      } else {
        const hadAnchor = !!overAnchor.current;
        overAnchor.current = undefined;
        if (stateRef.current && (hadAnchor || wasOverBar)) {
          scheduleHide(wasOverBar ? BAR_LEAVE_MS : ANCHOR_LEAVE_MS);
        }
      }
    };

    const onMouseMove = (event: MouseEvent) => {
      const current = stateRef.current;
      if (!current || current.rectIndex === undefined || overAnchor.current !== current.anchor) {
        return;
      }
      const nextIndex = closestRectIndex(current.anchor, event.clientY);
      if (nextIndex !== undefined && nextIndex !== current.rectIndex) {
        setState({ ...current, rectIndex: nextIndex });
      }
    };

    const onMouseOut = (event: MouseEvent) => {
      const related = event.relatedTarget;
      if (related instanceof Element && barRef.current?.contains(related)) {
        overBar.current = true;
        overAnchor.current = undefined;
        clearTimeout(hideTimer.current);
        return;
      }
      const wasOverBar =
        overBar.current ||
        (event.target instanceof Element && barRef.current?.contains(event.target));
      if (event.target instanceof Element && barRef.current?.contains(event.target)) {
        overBar.current = false;
      }
      if (!related) {
        overAnchor.current = undefined;
        overBar.current = false;
        if (stateRef.current) scheduleHide(wasOverBar ? BAR_LEAVE_MS : ANCHOR_LEAVE_MS);
      }
    };

    const onPointerDown = (event: PointerEvent) => {
      if (event.target instanceof Element && barRef.current?.contains(event.target)) return;
      hideNow();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && stateRef.current) hideNow();
    };
    const onScrollOrResize = () => {
      const current = stateRef.current;
      const bar = barRef.current;
      if (!current || !bar) return;
      if (!current.anchor.isConnected) {
        hideNow();
        return;
      }
      positionBar(bar, current);
    };

    document.addEventListener('mouseover', onMouseOver);
    document.addEventListener('mousemove', onMouseMove);
    document.addEventListener('mouseout', onMouseOut);
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('scroll', onScrollOrResize, true);
    window.addEventListener('resize', onScrollOrResize);
    window.addEventListener('blur', hideNow);
    return () => {
      clearTimers();
      clearTimeout(copiedTimer.current);
      document.removeEventListener('mouseover', onMouseOver);
      document.removeEventListener('mousemove', onMouseMove);
      document.removeEventListener('mouseout', onMouseOut);
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('scroll', onScrollOrResize, true);
      window.removeEventListener('resize', onScrollOrResize);
      window.removeEventListener('blur', hideNow);
    };
  }, []);

  useEffect(() => {
    const bar = barRef.current;
    if (!bar || !state || !state.anchor.isConnected) {
      if (shownBar.current) {
        if (shownBar.current.isConnected) shownBar.current.hidePopover?.();
        shownBar.current = null;
      }
      return;
    }
    if (shownBar.current && shownBar.current !== bar) {
      if (shownBar.current.isConnected) shownBar.current.hidePopover?.();
      shownBar.current = null;
    }
    if (shownBar.current !== bar) {
      shownBar.current = bar;
      bar.showPopover?.();
    }
    positionBar(bar, state);
  }, [state, copied, modalDialog]);

  const handleCopy = () => {
    if (!state) return;
    const { threadId } = state;
    const done = () => {
      setCopied(true);
      clearTimeout(copiedTimer.current);
      copiedTimer.current = setTimeout(() => setCopied(false), 1200);
    };
    const onError = (error: unknown) => {
      void report(error, threadId);
    };
    if (state.copyKind === 'path') {
      void copyLinkPath(state.copyValue, null).then(done, onError);
    } else if (state.copyKind === 'reference') {
      void copyLinkReference(state.copyValue, null).then(done, onError);
    } else {
      void copyLinkUrl(state.copyValue, null).then(done, onError);
    }
  };

  const handleExternal = () => {
    if (!state?.externalUrl) return;
    const { externalUrl: url, threadId } = state;
    setState(undefined);
    void openLinkDefaultBrowser(url).catch((error: unknown) => {
      void report(error, threadId);
    });
  };

  const content = (
    <div
      ref={barRef}
      popover="manual"
      className="link-hover-bar"
      role="tooltip"
      onMouseEnter={() => {
        overBar.current = true;
        overAnchor.current = undefined;
        clearTimeout(hideTimer.current);
      }}
      onMouseLeave={() => {
        overBar.current = false;
        clearTimeout(hideTimer.current);
        hideTimer.current = setTimeout(() => {
          if (!overBar.current && !overAnchor.current) {
            lastHiddenAt.current = Date.now();
            setState(undefined);
            setCopied(false);
          }
        }, BAR_LEAVE_MS);
      }}
    >
      {state && (
        <>
          {state.dest && <span className="link-hover-dest">{state.dest}</span>}
          {state.host && <span className="link-hover-host">{state.host}</span>}
          <button
            type="button"
            className="link-hover-action"
            aria-label={
              state.copyKind === 'path'
                ? 'Copy path'
                : state.copyKind === 'reference'
                  ? 'Copy reference'
                  : 'Copy URL'
            }
            title={
              copied
                ? 'Copied'
                : state.copyKind === 'path'
                  ? 'Copy path'
                  : state.copyKind === 'reference'
                    ? 'Copy reference'
                    : 'Copy URL'
            }
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              handleCopy();
            }}
          >
            {copied ? <CheckIcon /> : <MiniCopyIcon />}
          </button>
          {state.externalUrl && (
            <button
              type="button"
              className="link-hover-action"
              aria-label="Open in default browser"
              title={`Open in default browser (${externalBrowserClickLabel()})`}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                handleExternal();
              }}
            >
              <ExternalBrowserIcon />
            </button>
          )}
        </>
      )}
    </div>
  );

  return modalDialog ? createPortal(content, modalDialog) : content;
}

function MiniCopyIcon() {
  return (
    <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden="true">
      <rect x="5" y="5" width="8" height="8" rx="1.5" />
      <path d="M3 11V3.5A1.5 1.5 0 0 1 4.5 2H11" strokeLinecap="round" />
    </svg>
  );
}

function CheckIcon() {
  return (
    <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden="true">
      <path d="M3.5 8.5 6.5 11.5 12.5 4.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

export function ExternalBrowserIcon() {
  return (
    <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden="true">
      <path d="M6.5 3.5h6v6" strokeLinecap="round" strokeLinejoin="round" />
      <path d="M12.5 3.5 6 10" strokeLinecap="round" />
      <path d="M11 9.5v2a1 1 0 0 1-1 1H4.5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1h2" strokeLinecap="round" />
    </svg>
  );
}
