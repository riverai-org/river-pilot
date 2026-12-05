import { useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { createPortal } from 'react-dom';
import { useDismiss } from './hooks';
import { placeBeside } from './placement';
import type { Thread } from './types';

/** What a persistent thread's move asks about: Backlog, Retired, or Mark finished, which retires it. */
export type Departure = 'backlog' | 'retired' | 'finished';

/**
 * What the user's move of `thread` to `to` asks about, if anything: a
 * persistent thread leaving Active for Backlog, or leaving Active or Backlog
 * for Retired, by a move or by Mark finished; or a move to Backlog or Retired
 * that takes `standing`, its persistent subthreads (`standingSubthreads`),
 * with it. A move back, and any move of a retired thread, which does not
 * tick, goes ahead without asking.
 */
export function departure(
  thread: Pick<Thread, 'persistent' | 'placement'>,
  to: Thread['placement'] | 'finished',
  standing: readonly unknown[] = [],
): Departure | undefined {
  if (thread.placement === 'retired' || to === 'active') return undefined;
  if (to === 'backlog' && thread.placement === 'backlog') return undefined;
  if (to !== 'finished' && standing.length > 0) return to;
  return thread.persistent ? to : undefined;
}

/**
 * The persistent threads under `id` that are not retired: moving `id` to
 * Backlog or Retired moves every thread under it too (the host's `family`).
 * In Retired they stop ticking; in Backlog they leave Active and keep it.
 */
export function standingSubthreads(threads: readonly Thread[], id: string): Thread[] {
  const family = new Set([id]);
  for (let size = 0; size !== family.size;) {
    size = family.size;
    for (const thread of threads)
      if (thread.parent && family.has(thread.parent)) family.add(thread.id);
  }
  return threads.filter(
    (thread) =>
      thread.id !== id &&
      family.has(thread.id) &&
      thread.persistent &&
      thread.placement !== 'retired',
  );
}

/**
 * Where the confirmation for a move of thread `id` points: at `from`, the
 * control that asked, while it is on screen; else at the thread's row in the
 * thread list, when one is in view; else nowhere, and it opens in the middle
 * of the window.
 */
export function anchorFor(from: Element | null | undefined, id: string): DOMRect | undefined {
  const shown = (element: Element) => {
    const rect = element.getBoundingClientRect();
    const frame = element.closest('nav')?.getBoundingClientRect();
    const inside = !frame || (rect.top >= frame.top && rect.bottom <= frame.bottom);
    return element.isConnected && rect.width > 0 && rect.height > 0 && inside ? rect : undefined;
  };
  if (from) {
    const rect = shown(from);
    if (rect) return rect;
  }
  for (const row of document.querySelectorAll<HTMLElement>('.thread-row[data-thread]')) {
    const rect = row.dataset.thread === id ? shown(row) : undefined;
    if (rect) return rect;
  }
  return undefined;
}

const WORDS: Record<Departure, { verb: string; busy: string; effect: string }> = {
  backlog: {
    verb: 'Move to Backlog',
    busy: 'Moving…',
    effect: 'It keeps waking itself. To stop that, use Stop persisting.',
  },
  retired: {
    verb: 'Retire',
    busy: 'Retiring…',
    effect: 'Persistence turns off, so it stops waking itself.',
  },
  finished: {
    verb: 'Mark finished',
    busy: 'Finishing…',
    effect: 'It retires, so it stops waking itself.',
  },
};

/**
 * A small confirmation beside the control that moves a persistent thread to
 * Backlog or Retired, or retires a thread with persistent subthreads: one
 * line of what the move does to their persistence, then Cancel and the move.
 * Escape and a click outside cancel. Agents move threads through the host,
 * never through here.
 */
export function PlacementConfirm({
  thread,
  departure,
  subthreads = [],
  anchor,
  returnFocus,
  move,
  close,
}: {
  thread: Pick<Thread, 'title' | 'persistent'>;
  departure: Departure;
  /** The titles of the persistent subthreads a retirement takes with it. */
  subthreads?: readonly string[];
  /** Where the control that asked is (`anchorFor`); absent, the middle of the window. */
  anchor?: DOMRect;
  /** What gets focus back when the popover closes, if it is still there. */
  returnFocus?: Element | null;
  /** Makes the move; the popover closes once it is made and shows why if it is refused. */
  move(): Promise<unknown>;
  close(): void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [moving, setMoving] = useState(false);
  /** Why the host refused the move; a new object each time, so focus returns to Cancel each time. */
  const [refusal, setRefusal] = useState<{ text: string }>();
  const cancel = useRef<HTMLButtonElement>(null);
  useDismiss(!moving, box, close);
  // Placed on the element itself before the first paint, so Cancel can take
  // focus at once: a hidden element cannot.
  useLayoutEffect(() => {
    const element = box.current!;
    const update = () => {
      const { width, height } = element.getBoundingClientRect();
      const at = placeBeside({ width, height }, anchor, {
        width: window.innerWidth,
        height: window.innerHeight,
      });
      element.style.left = `${at.left}px`;
      element.style.top = `${at.top}px`;
      element.style.setProperty('--caret', `${at.caret}px`);
      element.dataset.side = at.side;
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(element);
    window.addEventListener('resize', update);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', update);
    };
  }, [anchor]);
  useLayoutEffect(() => cancel.current!.focus({ preventScroll: true }), []);
  // Focus goes back to `returnFocus`, if it is still there, once the popover
  // closes. A layout cleanup, so a confirmation that replaces this one takes
  // focus after it.
  useLayoutEffect(
    () => () => {
      if (returnFocus instanceof HTMLElement && returnFocus.isConnected) returnFocus.focus();
    },
    [returnFocus],
  );
  // A refused move gives its buttons back, and focus to Cancel.
  useLayoutEffect(() => {
    if (refusal) cancel.current!.focus({ preventScroll: true });
  }, [refusal]);
  // Tab stays on the popover's two buttons while it is open, and on the
  // popover itself while a move waits with both buttons off.
  const trap = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'Tab') return;
    event.preventDefault();
    const buttons = [...box.current!.querySelectorAll<HTMLButtonElement>('button:enabled')];
    if (!buttons.length) {
      box.current!.focus({ preventScroll: true });
      return;
    }
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = (at + (event.shiftKey ? -1 : 1) + buttons.length) % buttons.length;
    buttons[next].focus();
  };
  const words = WORDS[departure];
  const one = subthreads.length === 1;
  const others =
    departure === 'backlog'
      ? one
        ? 'Its persistent subthread moves with it and keeps waking itself'
        : `${subthreads.length} persistent subthreads move with it and keep waking themselves`
      : one
        ? 'Its persistent subthread retires with it'
        : `${subthreads.length} persistent subthreads retire with it`;

  return createPortal(
    <div
      ref={box}
      className="placement-confirm"
      role="dialog"
      aria-labelledby="placement-confirm-title"
      aria-describedby="placement-confirm-description"
      aria-busy={moving || undefined}
      tabIndex={-1}
      onKeyDown={trap}
    >
      <p id="placement-confirm-title" className="placement-confirm-title">
        <span>{words.verb}</span> <span className="placement-confirm-thread">{thread.title}</span>
        <span>?</span>
      </p>
      <div id="placement-confirm-description">
        {thread.persistent && <p>{words.effect}</p>}
        {subthreads.length > 0 && (
          <p className="placement-confirm-subthreads" title={subthreads.join(', ')}>
            {others}: {subthreads.join(', ')}
          </p>
        )}
      </div>
      {refusal && <p role="alert">{refusal.text}</p>}
      <div className="placement-confirm-actions">
        <button
          ref={cancel}
          type="button"
          disabled={moving}
          onClick={() => {
            close();
          }}
        >
          Cancel
        </button>
        <button
          type="button"
          className={departure === 'backlog' ? undefined : 'danger'}
          disabled={moving}
          onClick={() => {
            // The button is about to turn off, which would drop focus to the
            // window behind: the popover holds it until the host answers.
            box.current!.focus({ preventScroll: true });
            setMoving(true);
            setRefusal(undefined);
            move().then(close, (failure: unknown) => {
              setMoving(false);
              setRefusal({ text: failure instanceof Error ? failure.message : String(failure) });
            });
          }}
        >
          {moving ? words.busy : words.verb}
        </button>
      </div>
    </div>,
    document.body,
  );
}
