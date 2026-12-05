import { createContext, useContext } from 'react';
import { fileKey } from './workspace';

/**
 * The generation of the live session with the core. It increments on every
 * reconnect to a daemon so subscriptions made against the previous session
 * (document watches, the selected thread) register again.
 */
export const SessionContext = createContext(0);

export function useSession(): number {
  return useContext(SessionContext);
}

/**
 * The recovery-draft key for a document. On this machine it is the
 * machine-qualified path. On another host it is a JSON tuple of host and
 * path: no path begins with `[`, so no host-and-path pair can spell a
 * local key or another pair.
 */
export function fileDraftKey(cwd: string, path: string, host: string | null): string {
  return fileKey(cwd, path, host ?? undefined);
}
