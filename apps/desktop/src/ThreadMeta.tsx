import { useSyncExternalStore } from 'react';
import type { Thread } from './types';

export interface ThreadMetaText {
  text: string;
}

/** How long ago, as short as a sidebar row allows: "now", "6m", "3h", "Yesterday", "Nov 12". */
export function shortAge(at: string, now: number): string {
  const then = new Date(at);
  const minutes = Math.floor((now - then.getTime()) / 60_000);
  if (minutes < 1) return 'now';
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 24 * 60) return `${Math.floor(minutes / 60)}h`;
  const yesterday = new Date(now);
  yesterday.setDate(yesterday.getDate() - 1);
  return then.toDateString() === yesterday.toDateString()
    ? 'Yesterday'
    : then.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

/**
 * What a sidebar row says to the right of its title: the one fact that goes
 * with the thread's state. A thread whose shape says it all says nothing, and neither does a working one, because the window
 * is not told when its turn started.
 */
export function threadMeta(
  thread: Pick<Thread, 'status' | 'delegation' | 'sleep' | 'lastUsedAt'>,
  now: number,
): ThreadMetaText | undefined {
  const { status } = thread;
  // The diamond and the square already say a thread needs the user or stopped,
  // and the tooltip says which; the title keeps the width instead.
  if (
    status === 'waiting' ||
    status === 'failed' ||
    status === 'disconnected' ||
    status === 'killed'
  )
    return undefined;
  if (thread.delegation === 'finished') return { text: 'Finished' };
  if (status === 'idle' && !thread.sleep && thread.lastUsedAt)
    return { text: shortAge(thread.lastUsedAt, now) };
  return undefined;
}

const MINUTE = 60_000;
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;

function subscribe(listener: () => void) {
  listeners.add(listener);
  timer ??= setInterval(() => listeners.forEach((each) => each()), MINUTE / 4);
  return () => {
    listeners.delete(listener);
    if (listeners.size) return;
    clearInterval(timer);
    timer = undefined;
  };
}

const thisMinute = () => Math.floor(Date.now() / MINUTE) * MINUTE;

/** The row's meta. One shared clock moves the ages, so a minute passing repaints only these spans. */
export function ThreadMeta({ thread, onClick }: { thread: Thread; onClick?: () => void }) {
  const meta = threadMeta(thread, useSyncExternalStore(subscribe, thisMinute));
  if (!meta) return null;
  return (
    <span className="thread-meta" onClick={onClick}>
      {meta.text}
    </span>
  );
}
