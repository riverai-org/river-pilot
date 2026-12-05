import { useCallback, useEffect, useRef, useState } from 'react';
import { cancelled, confirmedAll, notCreated, unconfirmed } from './provisional';

/**
 * An owner for the calling component's waits for threads' hosts: the signal
 * it returns aborts when the component unmounts, or when `key` changes,
 * ending every wait started with it at once (`provisional.ts`). One asked
 * for after the component has gone is aborted already.
 */
export function useWaitOwner(key?: unknown): () => AbortSignal {
  const owner = useRef<AbortController>(undefined);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
      owner.current?.abort();
      owner.current = undefined;
    };
  }, [key]);
  return useCallback(() => {
    if (!live.current) return AbortSignal.abort();
    return (owner.current ??= new AbortController()).signal;
  }, []);
}

/**
 * Runs what a dialog asks of threads once their host has confirmed them.
 * While it waits, `waiting` is true, nothing has been sent, and the dialog
 * stays dismissable, unlike while what it sent is under way. The dialog owns
 * the wait: closing it aborts the wait at once, so what it asked never runs
 * and nothing it captured is kept, whatever becomes of the create. A create
 * whose answer was lost may never be confirmed, so nothing may hold the
 * dialog, or what it asked, for it. `run` resolves whether `action` ran,
 * which it calls with the dialog's signal for any wait of its own; it
 * rejects with `NotCreated` when a thread never will be created, unless
 * `orNever` runs `action` then too, for an action that handles that thread
 * itself.
 */
export function useAfterConfirmed() {
  const [waiting, setWaiting] = useState(false);
  const owner = useWaitOwner();
  const run = useCallback(
    async (
      ids: readonly (string | null | undefined)[],
      action: (signal: AbortSignal) => Promise<unknown>,
      orNever = false,
    ): Promise<boolean> => {
      const signal = owner();
      if (signal.aborted) return false;
      if (unconfirmed(ids).length) {
        setWaiting(true);
        try {
          await confirmedAll(ids, signal);
        } catch (error) {
          // The dialog closed while it waited.
          if (cancelled(error)) return false;
          if (!orNever || !notCreated(error)) throw error;
        } finally {
          if (!signal.aborted) setWaiting(false);
        }
        if (signal.aborted) return false;
      }
      await action(signal);
      return true;
    },
    [owner],
  );
  return { waiting, run };
}
