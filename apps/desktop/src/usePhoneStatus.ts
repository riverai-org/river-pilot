import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { fetchWhenSubscribed } from './subscribed';

/**
 * What Settings → Phones shows from the daemon (`phones`), kept current by
 * `river-pilot-phones`. `undefined` until the first answer; a failed read is
 * reported and leaves what was loaded before.
 */
export function usePhoneStatus<T>(fail: (error: unknown) => void): T | undefined {
  const [status, setStatus] = useState<T>();
  const report = useRef(fail);
  useEffect(() => {
    report.current = fail;
  }, [fail]);
  useEffect(() => {
    let active = true;
    let events = 0;
    let reads = 0;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let stops: Promise<() => void>[] = [];
    // A read's answer stands only while it is the latest read and no event
    // came after it was asked.
    const read = () => {
      const seen = events;
      const asked = ++reads;
      void backend<T>('phones', {})
        .then((current) => {
          if (active && events === seen && reads === asked) setStatus(current);
        })
        .catch((error: unknown) => {
          if (active) report.current(error);
        });
    };
    const release = (pending: Promise<() => void>[]) => {
      for (const stop of pending) void stop.then((unlisten) => unlisten()).catch(() => {});
    };
    // A subscription that fails is reported and tried again; what was
    // loaded stays on screen meanwhile.
    const subscribe = () => {
      const listening = listen<T>('river-pilot-phones', ({ payload }) => {
        events++;
        setStatus(payload);
      });
      // Events missed while the daemon link was down are not replayed.
      const resync = listen('river-pilot-resync', () => read());
      const current = [listening, resync];
      stops = current;
      Promise.all(current).catch((error: unknown) => {
        if (!active) return;
        release(current);
        if (stops === current) stops = [];
        report.current(error);
        retry = setTimeout(subscribe, SUBSCRIBE_RETRY_MS);
      });
      fetchWhenSubscribed(current, read, () => active);
    };
    subscribe();
    return () => {
      active = false;
      if (retry) clearTimeout(retry);
      release(stops);
    };
  }, []);
  return status;
}

/** How long a failed `river-pilot-phones` subscription waits before trying again. */
const SUBSCRIBE_RETRY_MS = 5000;
