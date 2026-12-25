import { useSyncExternalStore } from 'react';

/**
 * The effort the model picker's slider is on, for the thread's composer to show: over a level
 * while dragged, and `held` on the level released on until the thread's own effort follows.
 */
let preview: { thread: string; level: string; held: boolean } | undefined;
let expiry: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();

function set(next: typeof preview) {
  clearTimeout(expiry);
  preview = next;
  for (const listener of listeners) listener();
}

/** Shows `level` while the slider is dragged over it; none ends the drag, unless a level is held. */
export function setEffortPreview(thread: string, level?: string) {
  if (preview?.held && preview.thread === thread) return;
  if (level ? preview?.thread === thread && preview.level === level : preview?.thread !== thread)
    return;
  set(level ? { thread, level, held: false } : undefined);
}

/** Keeps showing the level chosen until `releaseEffortPreview`, or a few seconds at most. */
export function holdEffortPreview(thread: string, level: string) {
  set({ thread, level, held: true });
  expiry = setTimeout(() => releaseEffortPreview(thread), 4000);
}

/** The thread's own effort has changed, or the choice failed: show it again. */
export function releaseEffortPreview(thread: string) {
  if (preview?.thread === thread) set(undefined);
}

export function useEffortPreview(thread: string): string | undefined {
  const current = useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => preview,
  );
  return current?.thread === thread ? current.level : undefined;
}
