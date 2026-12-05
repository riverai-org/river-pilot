import { useSyncExternalStore } from 'react';

/**
 * A display preference saved on this device (like UI zoom), readable
 * anywhere and observable from React.
 */
export function storedPreference<T extends string>(
  key: string,
  parse: (saved: string | null) => T,
) {
  const listeners = new Set<() => void>();
  const get = () => parse(localStorage.getItem(key));
  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => listeners.delete(listener);
  };
  return {
    get,
    set(value: T) {
      localStorage.setItem(key, value);
      for (const listener of listeners) listener();
    },
    use: () => useSyncExternalStore(subscribe, get),
  };
}
