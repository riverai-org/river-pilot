import { type ReactNode, type RefObject, useLayoutEffect, useRef } from 'react';
import { animateHeight } from './heightMotion';
import type { Item, Thread } from './types';

export type SlotStatus =
  'none' | 'working' | 'compacting' | 'retry' | 'answer' | 'delegating' | 'waits';

/**
 * What the status slot under the transcript says. A message still on its way
 * to the host already counts as the next turn's request, so Working shows in
 * the same frame as the optimistic message.
 */
export function slotStatus({
  status,
  items,
  compacting,
  retry,
  sending,
  waits,
}: {
  status: Thread['status'];
  items: Item[];
  compacting: boolean;
  retry: boolean;
  sending: boolean;
  waits: boolean;
}): SlotStatus {
  if (status === 'running' && compacting) return 'compacting';
  if (status === 'running' && retry) return 'retry';
  const activeEntry = items.some(
    (item) =>
      ['tool', 'reasoning', 'approval', 'question', 'error'].includes(item.kind) &&
      (item.state === 'running' || item.state === 'pending'),
  );
  if (sending) return status === 'running' && activeEntry ? 'none' : 'working';
  if (status === 'delegating' && waits) return 'waits';
  if (!['running', 'waiting', 'delegating'].includes(status) || activeEntry) return 'none';
  const last = items.findLast((item) => item.kind !== 'assistant' || item.text.trim());
  const hasWork = last && ['reasoning', 'tool', 'compaction', 'assistant'].includes(last.kind);
  if (status === 'running' && hasWork) return 'none';
  return status === 'delegating' ? 'delegating' : status === 'waiting' ? 'answer' : 'working';
}

/**
 * One reserved line at the bottom of the transcript. A new status replaces
 * the old one in place; the slot changes height only when its content does,
 * such as an expanded Waiting on list, and then animates.
 */
export function StatusSlot({
  status,
  children,
  timing,
}: {
  status: SlotStatus;
  children: ReactNode;
  timing: ReactNode;
}) {
  const slot = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  useAnimatedHeight(slot, body);
  return (
    <div className="status-slot" ref={slot}>
      <div className="status-slot-body" ref={body}>
        <div className="status-layers">
          <div
            className="status-layer"
            data-status-current={status === 'none' ? undefined : status}
          >
            {status !== 'none' && children}
          </div>
        </div>
        {timing}
      </div>
    </div>
  );
}

function useAnimatedHeight(
  outer: RefObject<HTMLElement | null>,
  inner: RefObject<HTMLElement | null>,
) {
  useLayoutEffect(() => {
    const element = outer.current;
    const content = inner.current;
    if (!element || !content) return;
    let height = content.offsetHeight;
    let animation: Animation | undefined;
    const observer = new ResizeObserver(() => {
      const next = content.offsetHeight;
      if (next === height) return;
      const from = animation?.playState === 'running' ? element.offsetHeight : height;
      height = next;
      animation?.cancel();
      animation = animateHeight(element, from, next);
    });
    observer.observe(content);
    return () => {
      observer.disconnect();
      animation?.cancel();
    };
  }, [outer, inner]);
}

const labels: Record<Exclude<SlotStatus, 'none' | 'retry' | 'waits'>, string> = {
  working: 'Working',
  compacting: 'Compacting context…',
  answer: 'Waiting for your answer',
  delegating: 'Waiting on threads',
};

/** The status line while the thread's host does not answer: a fact, not a live shimmer. */
export function SilentLine({ text }: { text: string }) {
  return (
    <div className="trace activity-line owner-silent" role="status">
      <span>{text}</span>
    </div>
  );
}

export function StatusLine({ status }: { status: keyof typeof labels }) {
  return (
    <div className="trace activity-line" role="status">
      <span className="shimmer">{labels[status]}</span>
    </div>
  );
}
