import { useCallback, useEffect, useEffectEvent, useSyncExternalStore } from 'react';

/**
 * A document's saves, kept outside the views that edit it. Saves of one
 * document run one at a time in order, and a scheduled save still runs after
 * its view closes. A save reads the document's stored draft when it starts,
 * and its result goes back into that draft, so the draft is the one copy every
 * view of the document reloads when a save ends.
 */
type Document = {
  timer?: ReturnType<typeof setTimeout>;
  scheduled?: () => Promise<unknown>;
  result?: unknown;
  chain: Promise<unknown>;
  running: number;
  listeners: Set<() => void>;
};

const documents = new Map<string, Document>();

function document(key: string) {
  let entry = documents.get(key);
  if (!entry) {
    entry = { chain: Promise.resolve(), running: 0, listeners: new Set() };
    documents.set(key, entry);
  }
  return entry;
}

function changed(key: string, entry: Document) {
  for (const listener of [...entry.listeners]) listener();
  if (!entry.listeners.size && !entry.running && !entry.timer) documents.delete(key);
}

/** Runs `save` after the document's earlier saves; it must handle its own errors. */
export function saveNow(key: string, save: () => Promise<unknown>) {
  const entry = document(key);
  entry.running++;
  changed(key, entry);
  entry.chain = entry.chain
    .then(save)
    .catch((error: unknown) => console.error(error))
    .finally(() => {
      entry.running--;
      changed(key, entry);
    });
}

/** Runs `save` `delay` ms after the latest call for the document, in place of any save scheduled earlier. */
export function saveSoon(key: string, save: () => Promise<unknown>, delay: number) {
  const entry = document(key);
  clearTimeout(entry.timer);
  entry.scheduled = save;
  entry.timer = setTimeout(() => flushSaves(key), delay);
}

/** Runs the document's scheduled save now, after any save in flight, if one is waiting. */
export function flushSaves(key: string) {
  const entry = documents.get(key);
  const save = entry?.scheduled;
  if (!entry || !save) return;
  clearTimeout(entry.timer);
  entry.timer = undefined;
  entry.scheduled = undefined;
  saveNow(key, save);
}

/**
 * Records the saved document a save returned, for every view of it: a save
 * that leaves no draft behind has nothing else to reload.
 */
export function saveReturned(key: string, result: unknown) {
  document(key).result = result;
}

/** The saved document the latest save of `key` returned, while any view of it is open. */
export function lastSaved<T>(key: string) {
  return documents.get(key)?.result as T | undefined;
}

/** Drops the document's scheduled save: an explicit save of the latest draft covers it. */
export function cancelScheduled(key: string) {
  const entry = documents.get(key);
  if (!entry?.scheduled) return;
  clearTimeout(entry.timer);
  entry.timer = undefined;
  entry.scheduled = undefined;
  changed(key, entry);
}

/** Whether a save of the document is running or queued. */
export function savesRunning(key: string) {
  return (documents.get(key)?.running ?? 0) > 0;
}

/** Whether a save of the document is running, queued, or scheduled. */
export function savesPending(key: string) {
  const entry = documents.get(key);
  return !!entry && (entry.running > 0 || entry.scheduled !== undefined);
}

/**
 * Whether another save of the document waits: queued behind the one running,
 * or scheduled. A save that ends keeps the draft for it.
 */
export function savesWaiting(key: string) {
  const entry = documents.get(key);
  return !!entry && (entry.running > 1 || entry.scheduled !== undefined);
}

/** Tells every view of the document that a save changed its stored draft. */
export function draftChanged(key: string) {
  const entry = documents.get(key);
  if (entry) changed(key, entry);
}

function subscribe(key: string, listener: () => void) {
  const entry = document(key);
  entry.listeners.add(listener);
  return () => {
    entry.listeners.delete(listener);
    changed(key, entry);
  };
}

/**
 * Whether a save of the document is running or queued, and a call to
 * `reload` each time one starts or ends, in every view of the document.
 */
export function useDocumentSaves(key: string, reload: () => void) {
  const changedSaves = useEffectEvent(reload);
  useEffect(() => subscribe(key, () => changedSaves()), [key]);
  const listen = useCallback((listener: () => void) => subscribe(key, listener), [key]);
  return useSyncExternalStore(listen, () => (documents.get(key)?.running ?? 0) > 0);
}
