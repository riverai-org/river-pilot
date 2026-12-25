import { invoke, type InvokeArgs, type InvokeOptions } from '@tauri-apps/api/core';
import { threadReferences, valuesAt } from './threadRefs';
import type { Action } from './types';

/**
 * Threads this window shows before their host confirmed creating them. A
 * new thread opens at once, and its host hears of it only through its
 * `create`. Every call that can name a thread goes out through
 * `hostInvoke`, which reads the fields the registry of thread references
 * lists for the call (`threadRefs.ts`) and sends nothing naming a
 * thread its host has not confirmed: one still being created, one whose
 * create the host refused, or one the window dropped unconfirmed (dead).
 * A thread leaves this registry only when its host confirms it. What must reach the host once it does (a send, a
 * reading position, the selection, an export) waits on `confirmed`, each
 * wait owned by what started it and dropped the moment that gives up.
 */

/** The host refused to create the thread, or the window dropped it unconfirmed. */
export class NotCreated extends Error {
  constructor(
    /** The thread that was not created. */
    readonly threadId: string,
    cause?: unknown,
  ) {
    super(`Thread ${threadId} was not created`, { cause });
    this.name = 'NotCreated';
  }
}

/** Whether `error`, or an error it wraps, says its thread was never created: nothing to report. */
export function notCreated(error: unknown): boolean {
  return caused(error, NotCreated);
}

/**
 * A wait for a thread's host that its owner gave up: a dialog closed, a drag
 * ended, a newer copy replaced it. Nothing failed, and nothing reports it.
 */
export class Cancelled extends Error {
  constructor(threadId: string) {
    super(`The wait for thread ${threadId} was cancelled`);
    this.name = 'Cancelled';
  }
}

/** Whether `error`, or what caused it, is a `Cancelled` wait. */
export function cancelled(error: unknown): boolean {
  return caused(error, Cancelled);
}

function caused(error: unknown, kind: typeof NotCreated | typeof Cancelled): boolean {
  let current = error;
  for (let depth = 0; depth < 8 && current instanceof Error; depth++) {
    if (current instanceof kind) return true;
    current = current.cause;
  }
  return false;
}

/** One wait for a thread: settled by the thread's fate, or dropped when its owner aborts. */
interface Waiter {
  settle(dead?: NotCreated): void;
}

interface Held {
  /**
   * The waits for this thread, each its own: one whose owner aborts leaves
   * the set at once, so nothing it captured outlives it, whatever becomes of
   * the create.
   */
  waiters: Set<Waiter>;
  /** Never to be created: nothing for it is sent, and nothing waiting for it goes. */
  dead?: NotCreated;
}

const held = new Map<string, Held>();

/** Holds every host call naming thread `id` until its host confirms it. */
export function hold(id: string) {
  if (held.has(id)) return;
  held.set(id, { waiters: new Set() });
}

/** How many waits are pending on threads' hosts: none is kept once its owner gives up. */
export function waitCount(): number {
  let count = 0;
  for (const entry of held.values()) count += entry.waiters.size;
  return count;
}

function settleAll(entry: Held, dead?: NotCreated) {
  const waiters = [...entry.waiters];
  entry.waiters.clear();
  for (const waiter of waiters) waiter.settle(dead);
}

/**
 * The host has thread `id`: everything that waited for it goes, and calls
 * naming it are sent from now on. This holds for a dead one too, as a row
 * the host sends for a create the window gave up on.
 */
export function confirm(id: string) {
  const entry = held.get(id);
  if (!entry) return;
  held.delete(id);
  settleAll(entry);
}

function kill(id: string, cause?: unknown) {
  const entry = held.get(id);
  if (!entry || entry.dead) return;
  entry.dead = new NotCreated(id, cause);
  settleAll(entry, entry.dead);
}

/** The host refused to create thread `id`: it is dead (`hostInvoke`). */
export function refuse(id: string, cause: unknown) {
  kill(id, cause);
}

/**
 * The window dropped thread `id` before its host confirmed it, as Discard
 * does: it is dead, so no late callback (a reading position saved as its
 * view goes, a send that waited) reaches the host for it.
 */
export function forget(id: string) {
  kill(id);
}

/**
 * Resolves once thread `id`'s host has it: at once for a thread this window
 * holds nothing for. Rejects with `NotCreated` for a dead one, and with
 * `Cancelled` as soon as `signal` aborts, keeping nothing of the wait; the
 * create goes on for everything else. Every wait has an owner, whose
 * `signal` is required: a dialog, a drag, a pane, a pending message.
 */
export function confirmed(id: string, signal: AbortSignal): Promise<void> {
  const entry = held.get(id);
  if (!entry) return Promise.resolve();
  if (entry.dead) return Promise.reject(entry.dead);
  if (signal.aborted) return Promise.reject(new Cancelled(id));
  return new Promise<void>((resolve, reject) => {
    const abort = () => {
      entry.waiters.delete(waiter);
      reject(new Cancelled(id));
    };
    const waiter: Waiter = {
      settle(dead) {
        signal.removeEventListener('abort', abort);
        if (dead) reject(dead);
        else resolve();
      },
    };
    entry.waiters.add(waiter);
    signal.addEventListener('abort', abort, { once: true });
  });
}

/**
 * Every thread `command` names with `args`, at the paths the registry of
 * thread references lists for it (`threadRefs.ts`): only fields that
 * are thread references, never free text such as a message's prompt.
 */
export function threadsNamed(command: string, args: unknown): string[] {
  return threadReferences(command, args).flatMap((path) => valuesAt(args, path));
}

/** The unconfirmed or dead thread `command` names, if any; see `hostInvoke`. */
export function heldThread(command: string, args: unknown): string | undefined {
  if (!held.size) return undefined;
  return threadsNamed(command, args).find((id) => held.has(id));
}

/**
 * Resolves once the host has confirmed every thread of `ids`, as an action
 * the user asked for does before it goes: deleting a thread still being
 * created, putting it to sleep. Rejects with `NotCreated` when one of them
 * never will be, and with `Cancelled` when `signal` aborts (`confirmed`).
 */
export function confirmedAll(
  ids: Iterable<string | null | undefined>,
  signal: AbortSignal,
): Promise<void> {
  const waiting = unconfirmed([...ids]);
  if (!waiting.length) return Promise.resolve();
  return Promise.all(waiting.map((id) => confirmed(id, signal))).then(() => {});
}

const latest = new Map<string, AbortController>();

/**
 * `confirmedAll` for a one-shot action the user asked for, owned by
 * `signal`'s owner and by `key`: it ends when `signal` aborts, or when a
 * newer wait under the same key replaces it (`Cancelled`), so repeating it
 * while the thread is being created keeps one wait, the last. Copying,
 * waking, choosing a model: what the user asked last is what goes.
 */
export function confirmedLatest(
  key: string,
  ids: readonly (string | null | undefined)[],
  signal: AbortSignal,
): Promise<void> {
  // A newer one replaces it even when it need not wait itself.
  latest.get(key)?.abort();
  latest.delete(key);
  const waiting = unconfirmed(ids);
  if (!waiting.length) return Promise.resolve();
  if (signal.aborted) return Promise.reject(new Cancelled(waiting[0]));
  const slot = new AbortController();
  latest.set(key, slot);
  const end = () => slot.abort();
  signal.addEventListener('abort', end, { once: true });
  const done = () => {
    signal.removeEventListener('abort', end);
    if (latest.get(key) === slot) latest.delete(key);
  };
  return confirmedAll(ids, slot.signal).then(done, (error: unknown) => {
    done();
    throw error;
  });
}

/** The threads of `ids` this window holds unconfirmed or dead: what `confirmedAll` waits for. */
export const unconfirmed = (ids: readonly (string | null | undefined)[]) =>
  [...new Set(ids)].filter((id): id is string => !!id && held.has(id));

/** `confirmedAll` for every thread `action` names: adding one to a warp, moving a warp beside it. */
export const confirmedAction = (action: Action, signal: AbortSignal) =>
  confirmedAll(threadsNamed('act', { action }), signal);

const TESTING = import.meta.env.VITE_DESKTOP_TEST === '1';

declare global {
  interface Window {
    /** Under test, every call `hostInvoke` sent, in order. */
    __riverPilotInvokes?: { command: string; args?: InvokeArgs }[];
  }
}

/**
 * `invoke`, for every call that can name a thread: one naming a thread its
 * host has not confirmed (held or dead) is not sent, and fails with
 * `NotCreated`, which nothing reports.
 */
export function hostInvoke<T>(
  command: string,
  ...rest: [args?: InvokeArgs, options?: InvokeOptions]
): Promise<T> {
  const thread = heldThread(command, rest[0]);
  if (thread !== undefined) return Promise.reject(new NotCreated(thread));
  if (TESTING) (window.__riverPilotInvokes ??= []).push({ command, args: rest[0] });
  return invoke<T>(command, ...rest);
}

/** What a dialog acting on a thread says when that thread will never be created, or else why it failed. */
export function actionFailure(error: unknown): string {
  return notCreated(error)
    ? 'River Pilot couldn’t create this thread, so this can’t be done for it.'
    : String(error);
}

/**
 * Why a create failed, as the thread's composer says it: the error's own
 * message, never a stack or an object's dump.
 */
export function createFailure(error: unknown): string {
  const text =
    error instanceof Error ? error.message : typeof error === 'string' ? error : undefined;
  return text?.replace(/^Error: /, '').trim() || 'The host refused to create it.';
}
