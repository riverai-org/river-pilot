import { useSyncExternalStore } from 'react';
import { answerSnapshot } from './outbox';
import { report } from './report';
import type { Item } from './types';

/**
 * The note of each form's unsent answer: one store that every card of the form
 * and the dock read and write, so the note typed in one shows in all, and every
 * reply sends the note as it stands when it is sent. It is kept in this window's
 * storage under the form's key; another window's write arrives as a `storage`
 * event. A note held empty is the user's clear.
 *
 * A note the host refused comes back once per refusal, into a form that holds no
 * note: a persistent marker names the refusal brought back, so an edit or a clear
 * made since wins across remounts, restarts and cards shown side by side.
 */
const listeners = new Set<() => void>();

/** Where a form's unsent note is kept. */
export const formNoteKey = (item: Pick<Item, 'threadId' | 'id'>) =>
  `river-pilot:question:${item.threadId}:${item.id}:note`;
/** Which refusal of the form's answer last brought its note back. */
const restoredKey = (item: Pick<Item, 'threadId' | 'id'>) => `${formNoteKey(item)}:restored`;

function changed() {
  for (const listener of listeners) listener();
}

function fromAnotherWindow(event: StorageEvent) {
  if (event.key === null || event.key.endsWith(':note')) changed();
}

function subscribe(listener: () => void) {
  if (!listeners.size) window.addEventListener('storage', fromAnotherWindow);
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (!listeners.size) window.removeEventListener('storage', fromAnotherWindow);
  };
}

function held(item: Item): string | null {
  return item.request?.form ? localStorage.getItem(formNoteKey(item)) : null;
}

function write(edit: () => void) {
  try {
    edit();
  } catch (error) {
    void report(error);
  }
  changed();
}

/** The form's note as its box shows it: empty for none, and for a question not asked as a form. */
export function useFormNote(item: Item): string {
  return useSyncExternalStore(subscribe, () => held(item) ?? '');
}

/** Saves what the user typed as the form's note; an empty note is kept, as the user's clear. */
export function setFormNote(item: Item, text: string) {
  write(() => localStorage.setItem(formNoteKey(item), text));
}

/**
 * Brings back the note of a form's answer the host refused (`refusal`, its
 * outbox id), once, and only into a form that holds no note.
 */
export function restoreFormNote(item: Item, refusal: string, note: string | undefined) {
  if (!item.request?.form || localStorage.getItem(restoredKey(item)) === refusal) return;
  write(() => {
    localStorage.setItem(restoredKey(item), refusal);
    if (note && held(item) === null) localStorage.setItem(formNoteKey(item), note);
  });
}

/**
 * The note a reply to the form sends now, trimmed; none when it is empty, and for
 * a question not asked as a form. Every reply reads it here, after bringing back
 * the note of an answer the host refused.
 */
export function formNoteToSend(item: Item): string | undefined {
  const outgoing = answerSnapshot(item.threadId, item.id);
  if (outgoing?.state === 'refused') restoreFormNote(item, outgoing.id, outgoing.note);
  return held(item)?.trim() || undefined;
}

/**
 * Lets go of the note a reply the outbox took sent: only while it still holds what
 * was sent, so one typed or cleared since stays.
 */
export function settleFormNote(item: Item, sent: string | undefined) {
  if (held(item) === null || (held(item)?.trim() || undefined) !== sent) return;
  write(() => localStorage.removeItem(formNoteKey(item)));
}

/** Forgets a form's note and marker once its question is resolved. */
export function forgetFormNote(item: Pick<Item, 'threadId' | 'id'>) {
  if (
    localStorage.getItem(formNoteKey(item)) === null &&
    localStorage.getItem(restoredKey(item)) === null
  )
    return;
  write(() => {
    localStorage.removeItem(formNoteKey(item));
    localStorage.removeItem(restoredKey(item));
  });
}
