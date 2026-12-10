import { useState } from 'react';
import { act } from './api';
import { isQuotaCooldown } from './noticeKind';
import type { Thread } from './types';

export function ResumeThread({ thread, fail }: { thread: Thread; fail(error: unknown): void }) {
  const [resuming, setResuming] = useState(false);
  if (!canRestore(thread)) return null;
  return (
    <button
      className="resume-thread"
      aria-label="Resume thread"
      title="Resume unfinished work from the saved conversation"
      disabled={resuming}
      onClick={() => {
        setResuming(true);
        void resumeClicked(thread.id)
          .catch(fail)
          .finally(() => setResuming(false));
      }}
    >
      {resuming ? 'Resuming…' : 'Resume'}
    </button>
  );
}

/** Resume, beside the composer or on the thread's stopped notice: resumes the thread. */
export function resumeClicked(id: string) {
  return resumeThread(id);
}

export function canRestore(thread: Thread): boolean {
  const quota = isQuotaCooldown(thread);
  return (
    (thread.status === 'disconnected' || quota) &&
    thread.placement !== 'retired' &&
    !thread.hold &&
    (quota || !thread.sleep) &&
    !thread.setup &&
    thread.delegation !== 'finished'
  );
}

const pendingResumes = new Map<string, Promise<unknown>>();

export function resumeThread(id: string): Promise<unknown> {
  const pending = pendingResumes.get(id);
  if (pending) return pending;
  const request = act({
    action: 'resume',
    id,
    request: crypto.randomUUID(),
  }).finally(() => pendingResumes.delete(id));
  pendingResumes.set(id, request);
  return request;
}

export async function restoreThreads(
  threads: Thread[],
  restored: (id: string) => void,
): Promise<string[]> {
  const results = await Promise.allSettled(
    threads.map(async (thread) => {
      await resumeThread(thread.id);
      restored(thread.id);
    }),
  );
  return results.flatMap((result, index) =>
    result.status === 'rejected' ? [`${threads[index].title}: ${String(result.reason)}`] : [],
  );
}
