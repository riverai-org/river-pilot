import { useSyncExternalStore } from 'react';
import { act } from './api';
import { isLinkError } from './linkError';
import { cancelled, notCreated } from './provisional';

/**
 * Where the window sends an error. An error from agent or thread work goes
 * to that thread's agent, which wakes and handles it: the user would only
 * paste it there. Any other error, or one the agent could not take, goes to
 * the debug log, never to the status bar. A dead link is never reported: the
 * status bar's host chip already shows it, and the call retries when it returns.
 *
 * The status bar's one line is for notices only (`showNotice`): how
 * something the user asked for went differently, never an error.
 */

/** The sender an error's peer event names (`errors::SENDER`). */
export const RIVER_PILOT_SENDER = 'river-pilot';

const DEBUG_LOG_LIMIT = 200;
const debugLog: string[] = [];

declare global {
  interface Window {
    __riverPilotDebugLog?: string[];
  }
}

function recordDebug(text: string) {
  debugLog.push(text);
  if (debugLog.length > DEBUG_LOG_LIMIT) debugLog.shift();
  if (typeof window !== 'undefined') window.__riverPilotDebugLog = debugLog;
  console.debug('[river-pilot]', text);
}

export function errorText(error: unknown): string {
  return String(error)
    .replace(/^Error: /, '')
    .replace(/^\[missing\] /, '');
}

/** Whether `error` is no failure at all: a dead link, a call never sent, a wait given up. */
function nothingFailed(error: unknown): boolean {
  return isLinkError(error) || notCreated(error) || cancelled(error);
}

/** Sends `error` to `threadId`'s agent, or writes it to the debug log. */
export function report(error: unknown, threadId?: string): Promise<void> {
  // A call for a thread its host never created was not sent, and a wait its
  // owner gave up ended: nothing failed.
  if (nothingFailed(error)) return Promise.resolve();
  const text = errorText(error);
  if (!threadId) {
    recordDebug(text);
    return Promise.resolve();
  }
  return act({ action: 'report_error', id: threadId, error: text }).then(
    () => {},
    () => recordDebug(text),
  );
}

/** Writes an error that has no thread, such as a UI or host error, to the debug log. */
export function reportUnscoped(error: unknown) {
  if (!nothingFailed(error)) recordDebug(errorText(error));
}

/** Recent errors written to the debug log, oldest first. */
export function debugErrors(): readonly string[] {
  return debugLog;
}

/** Clears the in-memory debug log. */
export function clearDebugErrors() {
  debugLog.length = 0;
}

const listeners = new Set<() => void>();
let notice: string | undefined;

function setNotice(next: string | undefined) {
  notice = next;
  listeners.forEach((notify) => notify());
}

/**
 * Says, on the status bar's line, how something the user asked for went
 * differently from what they asked: a link to a question already answered,
 * say. It stays until dismissed or replaced, through a link's sync.
 */
export function showNotice(text: string) {
  setNotice(text);
}

/** Clears the status bar's notice. */
export function dismissNotice() {
  setNotice(undefined);
}

/** The notice the status bar shows now. */
export function latestNotice(): string | undefined {
  return notice;
}

export function useNotice(): string | undefined {
  return useSyncExternalStore(subscribe, latestNotice, latestNotice);
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => {
    listeners.delete(notify);
  };
}
