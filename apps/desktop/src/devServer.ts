import { invoke } from '@tauri-apps/api/core';
import { useEffect, useRef } from 'react';
import stripAnsi from 'strip-ansi';
import { dispatchBrowserTab } from './linkActions';
import { storedPreference } from './storedPreference';
import { fetchToolOutput, needsToolOutput } from './transcripts';
import type { Item, Thread } from './types';

/**
 * This device's choice of whether a local server an agent starts opens in the browser on its
 * own. On unless turned off in Settings.
 */
const opening = storedPreference('river-pilot-open-dev-servers', (saved) =>
  saved === 'off' ? 'off' : 'on',
);

export const useOpenDevServers = () => opening.use() === 'on';

export function setOpenDevServers(open: boolean) {
  opening.set(open ? 'on' : 'off');
}

const SHELL = new Set(['bash', 'shell']);
/** A whole http(s) URL in a line of output, up to the space or quote that ends it; an IPv6 host keeps its brackets. */
const URL_IN_TEXT = /\bhttps?:\/\/(?:\[[0-9a-f:.]+\])?[^\s'"`<>()[\]{}]*/gi;
/** A host name or address on this machine: `localhost` and its subdomains, `127.x.x.x`, `[::1]`, or the any-address `0.0.0.0`. */
const LOOPBACK_HOST =
  /^(?:localhost|(?:[a-z0-9-]+\.)+localhost|127(?:\.\d{1,3}){3}|\[::1\]|0\.0\.0\.0)$/i;

/** `text` as a URL whose whole host is on this machine, the any-address read as `localhost`. */
function loopbackUrl(text: string): string | undefined {
  let url: URL;
  try {
    url = new URL(text.replace(/[.,;:!?]+$/, ''));
  } catch {
    return;
  }
  if (!LOOPBACK_HOST.test(url.hostname)) return;
  if (url.hostname === '0.0.0.0') url.hostname = 'localhost';
  return url.href;
}
/** Words a server's start-up line has beside its address, as Vite's `Local:` or Rails' `Listening on`. */
const ANNOUNCED =
  /\b(local|loopback|listening|running|ready|started|serving|server|available|open(?:ed)?)\b/i;

/** How many of a thread's newest items are looked at for a call that just ended. */
const LOOKED_AT = 200;

/**
 * The address a finished shell call's server says it is at: the first loopback URL on a line of
 * its output that announces a server, as `➜ Local: http://localhost:5175/`. A call that failed,
 * or output that only mentions an address (a `curl` of one), names none. The any-address is
 * opened as `localhost`.
 */
export function devServerUrl(item: Item): string | undefined {
  const tool = item.tool;
  if (item.kind !== 'tool' || item.state !== 'complete' || !tool || !SHELL.has(tool.name)) return;
  if (tool.exitCode !== 0) return;
  for (const line of stripAnsi(tool.output ?? '').split('\n')) {
    for (const [text] of line.matchAll(URL_IN_TEXT)) {
      const url = loopbackUrl(text);
      if (url && ANNOUNCED.test(line.replace(text, ' '))) return url;
    }
  }
}

/**
 * Opens in the browser the local server a thread's agent starts: once for each address while
 * a turn runs, only for a shell call this transcript saw start and then end (never history),
 * and only where the thread runs on this machine, whose loopback is this browser's. The app
 * has the last word (`dev_server_here`): it opens nothing for a daemon reached over SSH or
 * Iroh or a client-only window, nor an address that no longer answers, as a server the
 * command's shell stopped when the command ended.
 */
export function useDevServerOpener(
  threadId: string,
  /** The host the thread runs on, as `fileHost` gives it: `undefined` for this computer. */
  host: string | undefined,
  items: readonly Item[],
  status: Thread['status'],
) {
  const seen = useRef({ threadId, running: new Set<string>(), opened: new Set<string>() });
  // Leaving the thread unmounts it: an output read still under way then opens nothing.
  useEffect(
    () => () => {
      seen.current.opened = new Set();
    },
    [],
  );
  useEffect(() => {
    if (seen.current.threadId !== threadId)
      seen.current = { threadId, running: new Set(), opened: new Set() };
    const { running, opened } = seen.current;
    const open = (item: Item) => {
      const url = devServerUrl(item);
      if (!url || opened.has(url)) return;
      opened.add(url);
      invoke<boolean>('dev_server_here', { url }).then(
        (here) => {
          if (here) dispatchBrowserTab(url, threadId);
          else opened.delete(url);
        },
        (error: unknown) => {
          opened.delete(url);
          console.debug('checking a local server:', error);
        },
      );
    };
    for (const item of items.slice(-LOOKED_AT)) {
      if (item.kind !== 'tool' || !item.tool || !SHELL.has(item.tool.name)) continue;
      if (item.state === 'running' || item.state === 'pending') {
        running.add(item.id);
        continue;
      }
      if (!running.delete(item.id) || host !== undefined || opening.get() !== 'on') continue;
      // A reread page carries a finished call without its output: read it, once.
      const { tool } = item;
      if (needsToolOutput(item) && item.state === 'complete' && tool.exitCode === 0)
        fetchToolOutput(item).then(
          // Only while the thread and turn it began in last, and opening is still on.
          (output) => {
            if (seen.current.opened === opened && opening.get() === 'on')
              open({ ...item, tool: { ...tool, output } });
          },
          (error: unknown) => console.debug('reading a finished command’s output:', error),
        );
      else open(item);
    }
  }, [items, host, threadId]);
  useEffect(() => {
    // A server started again in a later turn opens again. A turn waiting on an approval or
    // on a helper is still the same turn.
    if (status === 'running' || status === 'waiting' || status === 'delegating') return;
    // A new set: an output read the ended turn left under way then opens nothing.
    seen.current.opened = new Set();
  }, [status]);
}
