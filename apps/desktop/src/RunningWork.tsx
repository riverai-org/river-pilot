import {
  type CSSProperties,
  type RefObject,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';
import { act } from './api';
import { ThreadTitles } from './hooks';
import { workingLabel } from './ThreadIndicator';
import { useSpinner } from './threadSpinner';
import { duration, toolLabel, useNow } from './Trace';
import type { Item, Thread } from './types';

/** The thread's running tool calls, in call order. */
export function runningCalls(thread: Thread, items: Item[]): Item[] {
  const ids = new Set(thread.runningTools ?? []);
  return items.filter((item) => item.kind === 'tool' && ids.has(item.id));
}

/**
 * "N tools running", a chip with a spinner at the start of the timing
 * line under the message box. Highlighted when a running call is out of view;
 * opens a list of the running calls with Jump and Stop.
 */
export function RunningWork({
  thread,
  items,
  scroller,
  fail,
  showItem,
}: {
  thread: Thread;
  items: Item[];
  scroller: RefObject<HTMLElement | null>;
  fail(error: unknown): void;
  /** Shows a call the transcript has not rendered at all, reading the rows back to it. */
  showItem(id: string): void;
}) {
  const calls = runningCalls(thread, items);
  const titles = useContext(ThreadTitles);
  const [open, setOpen] = useState(false);
  const visible = useVisibleCalls(scroller, calls);
  const now = useNow(open);
  const root = useRef<HTMLSpanElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const place = usePlacement(open, trigger, popover);
  const spinner = useSpinner();
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!root.current?.contains(target) && !popover.current?.contains(target)) setOpen(false);
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', escape);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('keydown', escape);
    };
  }, [open]);
  const count = calls.length;
  if (!count) return null;
  const hidden = calls.filter((item) => !visible.has(item.id)).length;
  const jump = (id: string) => {
    setOpen(false);
    revealCall(scroller.current, id, showItem);
  };
  return (
    <span className="running-work" ref={root}>
      <button
        ref={trigger}
        type="button"
        className={`running-count${hidden ? ' out-of-view' : ''}`}
        aria-expanded={open}
        aria-haspopup="dialog"
        title={hidden ? `${hidden} out of view` : 'Show running tool calls'}
        onClick={() => {
          setOpen(!open);
        }}
      >
        <span ref={spinner} className="running-spinner" aria-hidden="true" />
        {thread.waitingOnTools
          ? workingLabel(thread)
          : `${count} ${count === 1 ? 'tool' : 'tools'} running`}
      </button>
      {open &&
        createPortal(
          <div
            ref={popover}
            className="running-popover"
            role="dialog"
            aria-label="Running tool calls"
            style={place}
          >
            {calls.map((item) => {
              const label = toolLabel(item, titles);
              return (
                <div key={item.id} className="running-row" data-running-call={item.id}>
                  <span className="running-title" title={label}>
                    {label}
                  </span>
                  <span className="trace-time">{duration([item], now)}</span>
                  <button
                    type="button"
                    onClick={() => {
                      jump(item.id);
                    }}
                  >
                    Jump
                  </button>
                  <StopButton
                    label={`Stop ${label}`}
                    stop={() => act({ action: 'cancel_tool', id: thread.id, call: item.id })}
                    fail={fail}
                  />
                </div>
              );
            })}
          </div>,
          document.body,
        )}
    </span>
  );
}

const GAP = 6;
const MARGIN = 8;
const MAX_HEIGHT = 260;

/**
 * Where the running-tool menu sits: fixed to the window, right-aligned to
 * its trigger, above it when there is room and below it otherwise, and never
 * taller than the space on that side.
 */
function usePlacement(
  open: boolean,
  trigger: RefObject<HTMLElement | null>,
  popover: RefObject<HTMLElement | null>,
): CSSProperties {
  const [place, setPlace] = useState<CSSProperties>({ visibility: 'hidden' });
  useLayoutEffect(() => {
    if (!open) return;
    const update = () => {
      const anchor = trigger.current?.getBoundingClientRect();
      const menu = popover.current;
      if (!anchor || !menu) return;
      const natural = Math.min(MAX_HEIGHT, menu.scrollHeight + 2);
      const above = anchor.top - GAP - MARGIN;
      const below = window.innerHeight - anchor.bottom - GAP - MARGIN;
      const up = above >= natural || above >= below;
      const width = Math.min(460, window.innerWidth - 2 * MARGIN);
      setPlace({
        position: 'fixed',
        width,
        left: Math.max(MARGIN, Math.min(anchor.right - width, window.innerWidth - MARGIN - width)),
        maxHeight: Math.max(0, Math.min(MAX_HEIGHT, up ? above : below)),
        ...(up ? { bottom: window.innerHeight - anchor.top + GAP } : { top: anchor.bottom + GAP }),
      });
    };
    update();
    window.addEventListener('resize', update);
    document.addEventListener('scroll', update, true);
    return () => {
      window.removeEventListener('resize', update);
      document.removeEventListener('scroll', update, true);
      setPlace({ visibility: 'hidden' });
    };
  }, [open, trigger, popover]);
  return place;
}

/**
 * Scrolls a tool call's cell into view. A folded span holding the call opens,
 * and the cell is shown when its items arrive, however long a span read from
 * turn rows takes; closing the span stops the wait. A call in no rendered
 * span, older than the rows read, goes to `showItem`.
 */
function revealCall(scroller: HTMLElement | null, id: string, showItem: (id: string) => void) {
  if (!scroller) return;
  const find = () => scroller.querySelector<HTMLElement>(`[data-call-id="${CSS.escape(id)}"]`);
  const show = (cell: HTMLElement) => {
    for (let details = cell.closest('details:not([open])'); details;) {
      (details as HTMLDetailsElement).open = true;
      details = details.parentElement?.closest('details:not([open])') ?? null;
    }
    cell.scrollIntoView({ block: 'center', behavior: 'smooth' });
  };
  const cell = find();
  if (cell) return show(cell);
  const block = scroller.querySelector<HTMLDetailsElement>(
    `.work-block[data-running-calls~="${CSS.escape(id)}"]`,
  );
  if (!block) return showItem(id);
  const observer = new MutationObserver(() => {
    const cell = find();
    if (!cell) return;
    stop();
    show(cell);
  });
  const closed = () => {
    if (!block.open) stop();
  };
  const stop = () => {
    observer.disconnect();
    block.removeEventListener('toggle', closed);
  };
  observer.observe(block, { childList: true, subtree: true });
  block.open = true;
  block.addEventListener('toggle', closed);
}

/**
 * The running calls whose cells the transcript shows. A call's cell exists
 * only while the span holding it is open, so cells are followed as they come
 * and go, not only when the calls change.
 */
function useVisibleCalls(
  scroller: RefObject<HTMLElement | null>,
  calls: Item[],
): ReadonlySet<string> {
  const [visible, setVisible] = useState<ReadonlySet<string>>(new Set());
  const key = calls.map((item) => item.id).join(' ');
  useEffect(() => {
    const root = scroller.current;
    if (!root || !key) return;
    const seen = new Set<string>();
    const cells = new Map<string, Element>();
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          const id = (entry.target as HTMLElement).dataset.callId;
          if (!id) continue;
          if (entry.isIntersecting) seen.add(id);
          else seen.delete(id);
        }
        setVisible(new Set(seen));
      },
      { root },
    );
    const follow = () => {
      let removed = false;
      for (const id of key.split(' ')) {
        const cell = root.querySelector(`[data-call-id="${CSS.escape(id)}"]`);
        const previous = cells.get(id);
        if (cell === previous) continue;
        if (previous) observer.unobserve(previous);
        if (cell) {
          cells.set(id, cell);
          observer.observe(cell);
        } else {
          cells.delete(id);
          removed = seen.delete(id) || removed;
        }
      }
      if (removed) setVisible(new Set(seen));
    };
    follow();
    // Only a change that adds or removes a call cell can move one; streamed
    // text and other rows leave the cells where they are.
    const holdsCall = (node: Node) =>
      node instanceof Element &&
      (node.matches('[data-call-id]') || node.querySelector('[data-call-id]') !== null);
    const mounts = new MutationObserver((records) => {
      if (records.some((record) => [...record.addedNodes, ...record.removedNodes].some(holdsCall)))
        follow();
    });
    mounts.observe(root, { childList: true, subtree: true });
    return () => {
      mounts.disconnect();
      observer.disconnect();
    };
  }, [scroller, key]);
  return visible;
}

function StopButton({
  label,
  stop,
  fail,
}: {
  label: string;
  stop(): Promise<unknown>;
  fail(error: unknown): void;
}) {
  const [stopping, setStopping] = useState(false);
  return (
    <button
      type="button"
      className="running-stop"
      aria-label={label}
      title={label}
      disabled={stopping}
      onClick={() => {
        setStopping(true);
        void stop().catch((error: unknown) => {
          setStopping(false);
          fail(error);
        });
      }}
    >
      <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
        <rect x="2" y="2" width="8" height="8" rx="1.5" fill="currentColor" />
      </svg>
    </button>
  );
}
