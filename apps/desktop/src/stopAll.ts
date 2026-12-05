import { isLinkError, refusedAsRepeat } from './linkError';
import { busyStatus } from './threadMenu';
import { keepToast, showToast } from './Toast';
import type { QueuedMessage, Thread } from './types';

/**
 * What Stop All Threads would do that the window can see, as the lines of
 * its confirmation, or `null` when it sees nothing to stop. The window does
 * not see all of it (an idle thread's pending peer events or answers), so
 * `null` skips the confirmation, not the stop (`stopAllThreads`). Besides running turns,
 * persistent ticks and the memory agent's dream, a message waiting on a
 * thread whose queue is not paused could start a turn at any moment: one a
 * drain holds starts when the drain ends or River Pilot restarts. Stop All holds
 * such a message too, so its thread alone is reason enough to ask. Like the
 * daemon's Stop All, it counts queued and sending messages, not one being
 * edited.
 */
export function stopAllPlan(all: Thread[], queued: QueuedMessage[]): string[] | null {
  const threads = all.filter((t) => t.placement !== 'retired' && !t.movedTo);
  const running = threads.filter((t) => busyStatus(t.status));
  const ticking = threads.filter((t) => t.persistent && !t.queuePaused && !running.includes(t));
  const acting = [...running, ...ticking].filter((t) => t.delegate);
  const dreaming = threads.filter(
    (t) => t.dreaming && !running.includes(t) && !ticking.includes(t),
  );
  const open = new Set(threads.filter((t) => !t.queuePaused).map((t) => t.id));
  // As the daemon's Stop All counts them: a message being edited starts
  // nothing until it is sent again.
  const waiting = queued.filter(
    (message) => message.state !== 'editing' && open.has(message.threadId),
  ).length;
  if (!running.length && !ticking.length && !dreaming.length && !waiting) return null;
  return [
    running.length
      ? `${running.length} running turn${running.length === 1 ? '' : 's'} will be interrupted`
      : '',
    ticking.length
      ? `${ticking.length} persistent thread${ticking.length === 1 ? '' : 's'} will stop ticking until resumed`
      : '',
    dreaming.length ? 'The memory agent’s dream will stop reading conversations until resumed' : '',
    acting.length
      ? `${acting.length} thread${acting.length === 1 ? '' : 's'} that act for you (${acting.map((t) => t.title).join(', ')}) ${acting.length === 1 ? 'is' : 'are'} included`
      : '',
    waiting ? `${waiting} queued message${waiting === 1 ? ' waits' : 's wait'} until resumed` : '',
  ].filter(Boolean);
}

/** What the daemon's Stop All reports. */
export interface StopAllResult {
  stopped: number;
  paused: number;
  failures: string[];
}

/** What Resume All Stopped Threads reports. */
export interface ResumeAllResult {
  resumed: number;
  failures: string[];
}

/**
 * The failures a Stop All or Resume All reported, as the end of its line.
 * Each names a thread or a linked host and what went wrong: a host away or
 * refusing, or a thread that ended otherwise than asked.
 */
function errors(failures: string[]): string {
  return failures.length
    ? ` · ${failures.length} error${failures.length === 1 ? '' : 's'}: ${failures.join('; ')}`
    : '';
}

/**
 * What the daemon's Stop All did, as one status-bar line: "Nothing is
 * running" only when it stopped and paused nothing and reported no error.
 * A host it did not reach may still be running threads, so with nothing
 * stopped and an error, it says it could not confirm the stop.
 */
export function stopAllResult(result: StopAllResult): string {
  const count = result.stopped + result.paused;
  const missed = errors(result.failures);
  if (!count) return missed ? `Couldn’t confirm Stop All${missed}` : 'Nothing is running';
  return `Stopped ${count} thread${count === 1 ? '' : 's'} · River Pilot ▸ Resume Stopped Threads brings them back${missed}`;
}

/**
 * What the daemon's Resume All did, as one status-bar line: "Nothing was
 * stopped by Stop All" only when it resumed nothing and reported no error.
 * A host it did not reach, or a thread it could not resume, may still hold
 * stopped threads, so with nothing resumed and an error, it says it could
 * not confirm the resume.
 */
export function resumeAllResult(result: ResumeAllResult): string {
  const missed = errors(result.failures);
  if (!result.resumed) {
    return missed ? `Couldn’t confirm Resume All${missed}` : 'Nothing was stopped by Stop All';
  }
  return `Resumed ${result.resumed} thread${result.resumed === 1 ? '' : 's'}${missed}`;
}

/**
 * Stop All Threads: asks the user first when the window can see what it will
 * interrupt (`lines`, from `stopAllPlan`), then always asks the daemon,
 * which stops what the window cannot see too, and says what it did. `null`
 * when the user cancelled. The daemon can take a while (it reaches linked
 * hosts too), so `pending` shows the stop under way the moment it is sent,
 * until the returned function ends it as the daemon answers or fails.
 */
/**
 * What Stop All says when the daemon could not be asked, or its answer was
 * lost: the link dropped, so the stop may or may not have run.
 */
export const STOP_ALL_UNREACHED = 'Couldn’t reach the daemon; Stop All may not have run';

/**
 * Shows `text` above `anchor` and keeps it up while the stop is under way,
 * until another line is shown: a newer status is never replaced, and one
 * that never ends stays in its own place. Returns the function that ends it.
 */
export function pendingToast(text: string, anchor: HTMLElement | null): () => void {
  const shown = showToast(text, anchor);
  const refresh = setInterval(() => {
    if (!keepToast(shown)) clearInterval(refresh);
  }, 1500);
  return () => clearInterval(refresh);
}

export async function stopAllThreads(
  lines: string[] | null,
  confirm: (lines: string[]) => Promise<boolean>,
  stop: () => Promise<StopAllResult>,
  pending: () => () => void,
): Promise<string | null> {
  if (lines && !(await confirm(lines))) return null;
  const settled = pending();
  try {
    return stopAllResult(await stop());
  } catch (error) {
    // The window's link to the daemon dropped: the status bar shows the
    // link, but nothing else would say what became of the stop.
    if (isLinkError(error) || refusedAsRepeat(error)) return STOP_ALL_UNREACHED;
    throw error;
  } finally {
    settled();
  }
}
