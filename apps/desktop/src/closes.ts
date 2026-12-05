import { isLinkError, refusedAsRepeat } from './linkError';

export interface CloseHooks {
  /** Sends the close. */
  send(): Promise<unknown>;
  /** The host refused the close with `error`. */
  refused(error: unknown): void;
  /** The host answered, closed or refused. */
  settled(): void;
}

/**
 * Closes a thread once `ready`, one call at a time, until its host answers.
 * Closing is idempotent and the host checks the thread can still close, so
 * a close a dropped link or a refused repeat left unanswered goes again
 * after a backoff doubling up to 15 s, or on `retry`, however long that
 * takes, and says nothing meanwhile.
 */
export function closeSender(hooks: CloseHooks, ready: Promise<unknown>) {
  let settled = false;
  let inFlight = false;
  let attempts = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const settle = () => {
    settled = true;
    clearTimeout(timer);
    hooks.settled();
  };
  const send = () => {
    if (settled || inFlight) return;
    inFlight = true;
    clearTimeout(timer);
    timer = undefined;
    hooks.send().then(
      () => {
        inFlight = false;
        if (!settled) settle();
      },
      (error: unknown) => {
        inFlight = false;
        if (settled) return;
        if (isLinkError(error) || refusedAsRepeat(error)) {
          attempts += 1;
          timer = setTimeout(send, Math.min(15_000, 500 * 2 ** attempts));
          return;
        }
        settle();
        hooks.refused(error);
      },
    );
  };
  void ready.then(send, send);
  return {
    /** Sends now if a retry is waiting. */
    retry: () => (timer === undefined ? undefined : send()),
    /** Stops sending, as a closing window does. */
    dispose() {
      settled = true;
      clearTimeout(timer);
    },
  };
}
