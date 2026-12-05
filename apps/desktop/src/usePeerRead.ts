import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useState } from 'react';
import { isLinkError } from './linkError';

export interface PeerRead<T> {
  value?: T;
  /** `offline` when the link to `host` failed the read, `failed` otherwise. */
  error?: 'offline' | 'failed';
  /** The text of a `failed` error, for an expandable detail; never set for `offline`. */
  detail?: string;
  /** Runs `load` again. */
  retry(): void;
}

/**
 * Runs `load`, and again when `host` finishes syncing after a failure or on
 * `retry`, so a read that failed while the link was down recovers when it
 * returns. Pass a stable `load` (`useCallback`); a new one starts over.
 * Every error goes to `console.debug`; a link error never reaches the screen.
 */
export function usePeerRead<T>(
  host: string | null | undefined,
  load: () => Promise<T>,
): PeerRead<T> {
  const [result, setResult] = useState<{ load: () => Promise<T> } & Omit<PeerRead<T>, 'retry'>>();
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((count) => count + 1), []);
  useEffect(() => {
    let active = true;
    let failed = false;
    let synced = false;
    // Listening before the load starts catches a sync that lands while it is in flight.
    const subscription = host
      ? listen<{ host: string }>('river-pilot-peer-synced', ({ payload }) => {
          if (!active || payload.host !== host) return;
          if (failed) retry();
          else synced = true;
        }).catch(() => undefined)
      : Promise.resolve(undefined);
    void subscription.then(load).then(
      (value) => active && setResult({ load, value }),
      (error: unknown) => {
        console.debug('a read from', host ?? 'this machine', 'failed', error);
        if (!active) return;
        if (synced) return retry();
        failed = true;
        setResult(
          isLinkError(error)
            ? { load, error: 'offline' }
            : { load, error: 'failed', detail: String(error) },
        );
      },
    );
    return () => {
      active = false;
      void subscription.then((unlisten) => unlisten?.());
    };
  }, [host, load, attempt, retry]);
  const current = result?.load === load ? result : undefined;
  return { value: current?.value, error: current?.error, detail: current?.detail, retry };
}
