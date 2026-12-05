import { type ReactNode, memo, useEffect, useMemo, useState } from 'react';
import { formatDuration } from './Trace';
import { localTimestamp, Timestamp } from './Timestamp';
import type { Item } from './types';
import { messageOf } from './userMessage';

/**
 * "Last step · Elapsed" for the latest request. A thread whose model is idle,
 * waiting only on background tool calls, is not working: it shows no Elapsed.
 * A settled request shows how long it took instead. `children` (the running
 * tools) lead the line: it ends at the message box's right edge, so what comes
 * and goes at its start moves nothing after it.
 */
export const ActivityTiming = memo(function ActivityTiming({
  items,
  live = true,
  waitingOnTools = false,
  silent,
  children,
}: {
  items: Item[];
  live?: boolean;
  waitingOnTools?: boolean;
  /** Shown instead of Elapsed while the thread's host does not answer. */
  silent?: string | null;
  children?: ReactNode;
}) {
  const timing = useMemo(() => requestTiming(items), [items]);
  if (!timing) return null;
  const took = Date.parse(timing.lastStepAt) - Date.parse(timing.startedAt);
  return (
    <div className="activity-timing" aria-label="Request timing">
      {children}
      <span className="last-step" title="Most recent message or activity start or completion">
        Last step <Timestamp at={timing.lastStepAt} format="time" />
      </span>
      {live && silent ? (
        <>
          <span aria-hidden="true">·</span>
          <span className="owner-silent">{silent}</span>
        </>
      ) : live ? (
        !waitingOnTools && <Elapsed startedAt={timing.startedAt} />
      ) : took >= 1000 ? (
        <>
          <span aria-hidden="true">·</span>
          <span title={`Since request · ${localTimestamp(timing.startedAt)}`}>
            Took {formatDuration(took)}
          </span>
        </>
      ) : null}
    </div>
  );
});

function Elapsed({ startedAt }: { startedAt: string }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <>
      <span aria-hidden="true">·</span>
      <span title={`Since request · ${localTimestamp(startedAt)}`}>
        Elapsed {formatDuration(Math.max(0, now - Date.parse(startedAt))) || '0s'}
      </span>
    </>
  );
}

export function requestTiming(
  items: Item[],
): { startedAt: string; lastStepAt: string } | undefined {
  const request = items.findLastIndex(
    (item) => item.kind === 'user' && ['text', 'notice'].includes(messageOf(item).type),
  );
  const start = request >= 0 ? request : 0;
  const startedAt = items[start]?.at;
  if (!startedAt || !Number.isFinite(Date.parse(startedAt))) return undefined;
  let lastStepAt = startedAt;
  for (let index = start; index < items.length; index++) {
    for (const at of [items[index].at, items[index].doneAt]) {
      if (at && Date.parse(at) > Date.parse(lastStepAt)) lastStepAt = at;
    }
  }
  return { startedAt, lastStepAt };
}
