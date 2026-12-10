import type { Thread } from './types';

export type ThreadNoticeKind = 'moved' | 'retired' | 'sleeping' | 'stopped';

/**
 * The states the notice strip names, highest first. A thread in several shows
 * the first:
 *
 * 1. `moved`: this copy is read-only, so nothing else can be acted on here.
 * 2. `retired`: Restore comes before any other way of bringing it back.
 * 3. `sleeping`: Resume is not offered to a sleeping thread.
 * 4. `stopped`: an interrupted turn, which Resume continues.
 */
export const NOTICE_PRIORITY: readonly ThreadNoticeKind[] = [
  'moved',
  'retired',
  'sleeping',
  'stopped',
];

export type NoticeFacts = Pick<
  Thread,
  'status' | 'placement' | 'hold' | 'sleep' | 'setup' | 'movedTo' | 'delegation' | 'persistent'
>;

/**
 * Whether a persistent thread is paused in quota cooldown after a terminal
 * quota error (`status === 'failed'` with `persistent.retryAfter` and no
 * non-tick sleep reminder), so explicit Resume can clear the cooldown and try
 * again immediately.
 */
export function isQuotaCooldown(thread: Pick<Thread, 'status' | 'persistent' | 'sleep'>): boolean {
  return (
    thread.status === 'failed' &&
    Boolean(thread.persistent?.retryAfter) &&
    (!thread.sleep || Boolean(thread.sleep.tick))
  );
}

const applies: Record<ThreadNoticeKind, (thread: NoticeFacts) => boolean> = {
  moved: (thread) => !!thread.movedTo,
  retired: (thread) => thread.placement === 'retired',
  // A persistent thread's armed tick is its safety net, not a sleep; a
  // pending sleep starts after the reply, so the thread is still working.
  sleeping: (thread) =>
    !!thread.sleep && !thread.sleep.pending && !(thread.persistent && thread.sleep.tick),
  // The threads `canRestore` in SessionRestore offers Resume to, less the
  // retired ones the rule above already took.
  stopped: (thread) => {
    const quota = isQuotaCooldown(thread);
    return (
      (thread.status === 'disconnected' || quota) &&
      !thread.hold &&
      (quota || !thread.sleep) &&
      !thread.setup &&
      thread.delegation !== 'finished'
    );
  },
};

/**
 * The one state the strip at the top of a thread shows, or `null` for a
 * thread with nothing to say.
 */
export function threadNotice(thread: NoticeFacts): ThreadNoticeKind | null {
  return NOTICE_PRIORITY.find((kind) => applies[kind](thread)) ?? null;
}
