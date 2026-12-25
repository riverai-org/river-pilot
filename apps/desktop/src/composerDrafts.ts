import { invoke } from '@tauri-apps/api/core';
import { useCallback, useLayoutEffect, useRef, useSyncExternalStore } from 'react';
import { backend, type ThreadPatch } from './api';
import type { ModelRoute } from './StatusBar';
import type { Attachment, Thread } from './types';
import { knownHostIds, subscribeHosts } from './hosts';
import { confirmed } from './provisional';
import { withPictureLinks, withoutPictureLinks } from './pictureNames';
import { focusElsewhereInPane } from './splitView';
import { readJsonArray } from './storageJson';

/**
 * A thread's unsent composer contents. They live on this machine only:
 * every edit is written to the app's durable compose store shortly after
 * it is typed, and never round-trips through the host.
 */
export interface ComposerDraft {
  text: string;
  attachments: Attachment[];
  /** In memory only: the window already tried to send this new thread's draft. */
  firstSend?: { model: string; delivery: 'steer' };
  /** In memory until the first send or an explicit model change. */
  firstRoute?: { pin: string; host?: string; model?: string; held?: boolean };
}

/** A draft as the compose store keeps it. */
export interface StoredDraft extends ComposerDraft {
  threadId: string;
  rev: number;
  /**
   * The host the thread lives on: `''` when unknown at save time, absent
   * for a draft this process wrote.
   */
  host?: string;
}

/** Unsent composer contents whose thread no longer exists on this host. */
export interface OrphanDraft extends ComposerDraft {
  threadId: string;
}

type Save = (patch: ThreadPatch) => Promise<unknown>;

/** How long typing may pause before the draft is written to disk. */
export const DRAFT_SAVE_MS = 150;

const positions = new Map<
  string,
  {
    text: string;
    start: number;
    end: number;
    direction: 'forward' | 'backward' | 'none';
    top: number;
    left: number;
  }
>();
const stored = new Map<string, StoredDraft>();
const drafts = new Map<string, ComposerDraft>();
const unsaved = new Map<string, { draft: StoredDraft; timer: ReturnType<typeof setTimeout> }>();
const saving = new Map<string, Promise<void>>();
const scrolls = new Map<string, { patch: ThreadPatch; save: Save }>();
/** Each thread's newest reading position owns its wait for the thread's host; a newer one ends it. */
const scrollWaits = new Map<string, AbortController>();
const listeners = new Set<() => void>();
let lastRev = 0;
let version = 0;
/**
 * The hosts this window shows threads of, following `hosts.ts`; `undefined`
 * until the list is loaded, and then nothing is orphaned.
 */
let composeHosts: ReadonlySet<string> | undefined;
subscribeHosts(() => {
  const hosts = knownHostIds();
  // Outbox selectors use this set's identity. A latency sample changes
  // neither draft visibility nor the questions held for delivery.
  if (!hosts.size) return;
  if (hosts.size === composeHosts?.size && [...hosts].every((id) => composeHosts?.has(id))) return;
  composeHosts = hosts;
  changed();
});
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};
const changed = () => {
  version++;
  for (const listener of listeners) listener();
};

/** Monotonic across restarts: the store ignores any save older than its copy. */
function nextRev(): number {
  lastRev = Math.max(Date.now() * 1000, lastRev + 1);
  return lastRev;
}

/** Seeds the composer with the drafts the compose store holds; call before the first render. */
export function loadDrafts(saved: readonly StoredDraft[]) {
  for (const kept of saved) {
    const draft = { ...kept, text: withoutPictureLinks(kept.text, kept.attachments ?? []) };
    stored.set(draft.threadId, draft);
    lastRev = Math.max(lastRev, draft.rev);
  }
}

/** The composer contents for `id` this machine holds, opened or not. */
export function cachedComposerDraft(id: string): ComposerDraft | undefined {
  const draft = drafts.get(id);
  if (draft) return draft;
  const local = stored.get(id);
  return local && { text: local.text, attachments: local.attachments };
}

/**
 * The latest composer contents for `thread`: the local draft if this
 * machine has one, else the draft an older build saved on the host.
 */
export function composerDraft(thread: Pick<Thread, 'id' | 'draft'>): ComposerDraft {
  let draft = drafts.get(thread.id);
  if (!draft) {
    const local = stored.get(thread.id);
    draft = local
      ? { text: local.text, attachments: local.attachments }
      : { text: thread.draft, attachments: [] };
    drafts.set(thread.id, draft);
  }
  return draft;
}

/** Whether `thread` has unsent composer text, for the sidebar. */
export function hasComposerDraft(thread: Pick<Thread, 'id' | 'draft'>): boolean {
  const draft = drafts.get(thread.id) ?? stored.get(thread.id);
  return draft ? draft.text.trim().length > 0 || draft.attachments.length > 0 : !!thread.draft;
}

const presence = new Set<() => void>();
let presenceVersion = 0;
const subscribePresence = (listener: () => void) => {
  presence.add(listener);
  return () => {
    presence.delete(listener);
  };
};

/** Subscribes to draft-presence changes (`hasComposerDraft`) for per-row sidebar selectors. */
export const draftPresenceStore = {
  subscribe: subscribePresence,
};

/** Changes only when a thread gains or loses unsent text, so the sidebar ignores keystrokes. */
export function useDraftPresence() {
  return useSyncExternalStore(subscribePresence, () => presenceVersion);
}

function setDraft(id: string, next: ComposerDraft) {
  const before = drafts.get(id);
  drafts.set(id, next);
  const had = !!before && (before.text.trim().length > 0 || before.attachments.length > 0);
  const has = next.text.trim().length > 0 || next.attachments.length > 0;
  if (had !== has) {
    presenceVersion++;
    for (const listener of presence) listener();
  }
}

export function useComposerDraft(
  thread: Pick<Thread, 'id' | 'draft'>,
  fail: (error: unknown) => void,
) {
  const draft = useSyncExternalStore(subscribe, () => composerDraft(thread));
  const id = thread.id;
  const update = useCallback(
    (change: (current: ComposerDraft) => ComposerDraft) => updateComposerDraft(id, change, fail),
    [id, fail],
  );
  return [draft, update] as const;
}

export function useComposerPosition(id: string, focus: boolean) {
  const composer = useRef<HTMLTextAreaElement>(null);
  useLayoutEffect(() => {
    const element = composer.current;
    if (!element) return;
    const saved = positions.get(id);
    if (focus && !focusElsewhereInPane(element)) element.focus({ preventScroll: true });
    if (saved?.text === element.value) {
      element.setSelectionRange(saved.start, saved.end, saved.direction);
      element.scrollTop = saved.top;
      element.scrollLeft = saved.left;
    } else {
      element.setSelectionRange(element.value.length, element.value.length);
      element.scrollTop = element.scrollHeight;
    }
    return () => {
      positions.set(id, {
        text: element.value,
        start: element.selectionStart,
        end: element.selectionEnd,
        direction: element.selectionDirection,
        top: element.scrollTop,
        left: element.scrollLeft,
      });
    };
  }, [id, focus]);
  return composer;
}

/** Replaces a thread's composer contents and schedules their write to disk. */
export function updateComposerDraft(
  id: string,
  change: (current: ComposerDraft) => ComposerDraft,
  fail: (error: unknown) => void = reportSaveFailure,
) {
  const current = drafts.get(id);
  if (!current) throw new Error(`Composer draft for thread ${id} was edited before it was read`);
  const next = change(current);
  if (next !== current) seedComposerDraft(id, next, fail);
}

function schedule(id: string, draft: ComposerDraft, fail: (error: unknown) => void) {
  const previous = unsaved.get(id);
  if (previous) clearTimeout(previous.timer);
  const entry = {
    draft: { threadId: id, text: draft.text, attachments: draft.attachments, rev: nextRev() },
    timer: setTimeout(() => void flushThread(id).catch(fail), DRAFT_SAVE_MS),
  };
  unsaved.set(id, entry);
}

function reportSaveFailure(error: unknown) {
  console.error('Saving a composer draft failed', error);
}

/** The revision a send clears the stored composer at. */
/** The hosts this window shows threads of, once known: its own and every linked peer. */
export const currentComposeHosts = () => composeHosts;

const HOST_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Whether unsent work saved for `host` belongs on this window's board. A
 * host id this window is linked to does; one it is not linked to is only
 * out of sight. Anything else is how a build from before hosts named the
 * place (`local`, or an ssh label), and that work is never hidden.
 */
export function showsComposeHost(host: string | undefined, hosts: ReadonlySet<string>): boolean {
  return host === undefined || hosts.has(host) || !HOST_ID.test(host);
}

/** Names the hosts this window shows outright, for tests; the host list drives it otherwise. */
export function setComposeHosts(hosts: Iterable<string>) {
  composeHosts = new Set(hosts);
  changed();
}

const hasContent = (draft: ComposerDraft) =>
  draft.text.trim().length > 0 || draft.attachments.length > 0;

/**
 * Drafts with text or attachments whose thread is not in `threadIds`, on a
 * host this window shows: a draft for a host it is not linked to is not
 * orphaned, only out of sight.
 */
export function orphanDrafts(threadIds: ReadonlySet<string>): OrphanDraft[] {
  if (composeHosts === undefined) return [];
  const orphans: OrphanDraft[] = [];
  for (const id of new Set([...stored.keys(), ...drafts.keys()])) {
    if (threadIds.has(id)) continue;
    // A draft this window wrote (stored without a host, or not yet stored)
    // is on a host it shows; one from a store lists its host.
    const shown = showsComposeHost(stored.get(id)?.host, composeHosts);
    const draft = drafts.get(id) ?? stored.get(id);
    if (shown && draft && hasContent(draft))
      orphans.push({ threadId: id, text: draft.text, attachments: draft.attachments });
  }
  return orphans;
}

let orphanCache:
  { version: number; threadIds: ReadonlySet<string>; orphans: OrphanDraft[] } | undefined;

export function useOrphanDrafts(threadIds: ReadonlySet<string>): OrphanDraft[] {
  return useSyncExternalStore(subscribe, () => {
    if (orphanCache?.version !== version || orphanCache.threadIds !== threadIds)
      orphanCache = { version, threadIds, orphans: orphanDrafts(threadIds) };
    return orphanCache.orphans;
  });
}

/**
 * A thread's latest draft once every pending save has landed, with the
 * revision on disk. Wait for the thread's uploads first.
 */
export async function settledDraft(id: string): Promise<StoredDraft | undefined> {
  await flushDrafts(id);
  return stored.get(id);
}

/**
 * Deletes a draft the user dismissed or restored elsewhere, if `rev` is
 * still the newest on disk; returns false and keeps it otherwise.
 */
export async function discardDraft(id: string, rev: number): Promise<boolean> {
  await flushDrafts(id);
  const discarded = await invoke<boolean>('compose_discard_draft', { threadId: id, rev });
  if (!discarded) return false;
  stored.delete(id);
  setDraft(id, { text: '', attachments: [] });
  drafts.delete(id);
  changed();
  return true;
}

export function sendRev(): number {
  return nextRev();
}

/**
 * Empties the composer once its message is safe in the outbox, unless it
 * was edited meanwhile; the store already holds the clear at `rev`.
 */
export function clearSent(id: string, sent: ComposerDraft, rev: number) {
  const known = stored.get(id);
  if (!known || known.rev < rev) stored.set(id, { threadId: id, text: '', attachments: [], rev });
  const current = drafts.get(id);
  if (current?.text !== sent.text) return;
  if (current.attachments !== sent.attachments) {
    // A picture that landed during the automatic send belongs to the next
    // message. Remove only that same attempt's now-durable prompt.
    if (sent.firstSend && current.firstSend === sent.firstSend)
      seedComposerDraft(id, { text: '', attachments: current.attachments });
    return;
  }
  const pendingSave = unsaved.get(id);
  if (pendingSave && pendingSave.draft.rev < rev) {
    clearTimeout(pendingSave.timer);
    unsaved.delete(id);
  }
  setDraft(id, { text: '', attachments: [] });
  changed();
}

/** Keep the desktop's choice separate from the owner's row or create reply. */
export function pinFirstRoute(id: string, pin: string) {
  setDraft(id, { ...composerDraft({ id, draft: '' }), firstRoute: { pin } });
}

export function confirmFirstRoute({ id, host, model }: Thread) {
  const draft = drafts.get(id);
  const route = draft?.firstRoute;
  if (!draft || !route || (route.host === host && route.model === model)) return;
  setDraft(id, { ...draft, firstRoute: { ...route, host, model } });
}

export function clearFirstRoute(id: string, replacement?: string) {
  const draft = drafts.get(id);
  if (!draft?.firstRoute || draft.firstRoute.pin === replacement) return;
  setDraft(id, { ...draft, firstRoute: undefined });
  changed();
}

/** A legacy owner can keep the pin as a bare ID at a different provider. */
export async function confirmsModelRoute(host: string, model: string) {
  const actual = await backend<ModelRoute>('model_route', { host, model }).catch(() => undefined);
  return actual && `${actual.provider}/${actual.model}` === model;
}

export async function checkFirstRoute(id: string) {
  const route = drafts.get(id)?.firstRoute;
  if (!route) return true;
  const { pin, host, model } = route;
  const confirmed = host && model === pin && (await confirmsModelRoute(host, model));
  const draft = drafts.get(id);
  if (!draft?.firstRoute) return false;
  if (draft.firstRoute === route && confirmed) return true;
  setDraft(id, { ...draft, firstRoute: { ...draft.firstRoute, held: true } });
  changed();
  return false;
}

/** Edits and recovered contents keep the destination thread's first route. */
export function seedComposerDraft(id: string, draft: ComposerDraft, fail = reportSaveFailure) {
  const firstRoute = drafts.get(id)?.firstRoute;
  setDraft(id, draft.firstRoute === firstRoute ? draft : { ...draft, firstRoute });
  schedule(id, draft, fail);
  changed();
}

export function rememberScroll(
  id: string,
  save: Save,
  scroll: number,
  scrollAnchor?: Thread['scrollAnchor'],
) {
  scrolls.set(id, { patch: { ...scrolls.get(id)?.patch, id, scroll, scrollAnchor }, save });
}

/**
 * Writes pending composer edits for one thread, or every thread, to disk,
 * in edit order. Reading positions are sent to the host without waiting; a
 * host that cannot be reached loses only those.
 */
export async function flushDrafts(id?: string): Promise<void> {
  const ids = id === undefined ? new Set([...unsaved.keys(), ...saving.keys()]) : [id];
  const scrolled = id === undefined ? [...scrolls.keys()] : scrolls.has(id) ? [id] : [];
  for (const scroll of scrolled) void flushScroll(scroll);
  await Promise.all([...ids].map(flushThread));
}

function flushThread(id: string): Promise<void> {
  const previous = saving.get(id);
  const next = previous ? previous.catch(() => {}).then(() => write(id)) : write(id);
  saving.set(id, next);
  const settled = () => {
    if (saving.get(id) === next) saving.delete(id);
  };
  next.then(settled, settled);
  return next;
}

async function write(id: string) {
  const entry = unsaved.get(id);
  if (!entry) return;
  clearTimeout(entry.timer);
  unsaved.delete(id);
  try {
    // Saved with its pictures linked by name, as it would be sent, so an older
    // build that opens the draft still reads which file each `Image N` is.
    const draft = {
      ...entry.draft,
      text: withPictureLinks(entry.draft.text, entry.draft.attachments),
    };
    await invoke<boolean>('compose_save_draft', { draft });
    const known = stored.get(id);
    if (!known || known.rev <= entry.draft.rev) stored.set(id, entry.draft);
  } catch (error) {
    if (!unsaved.has(id)) {
      unsaved.set(id, {
        draft: entry.draft,
        timer: setTimeout(() => void flushThread(id).catch(reportSaveFailure), 1_000),
      });
    }
    throw new Error(`Saving the draft to disk failed: ${String(error)}`, { cause: error });
  }
}

const HANDLED_KEY = 'river-pilot-compose-migrated-failed-sends';
let handledVersion = 0;

/** A failed send an older build kept in web storage, not yet restored or dismissed. */
export interface LegacyFailedSend {
  id: string;
  threadId: string;
  text: string;
  attachments: Attachment[];
}

const handledIds = () =>
  new Set<string>(
    readJsonArray(localStorage, HANDLED_KEY).filter((id): id is string => typeof id === 'string'),
  );

/**
 * Failed sends an older build kept in web storage, shown read-only: this
 * build never restores, re-sends or changes them. The host may hold one
 * whose answer was lost. The web-storage copy stays for that build.
 */
export function legacyFailedSends(): LegacyFailedSend[] {
  const handled = handledIds();
  const sends: LegacyFailedSend[] = [];
  for (const key of Object.keys(localStorage)) {
    if (!key.startsWith('river-pilot-failed-sends-')) continue;
    const threadId = key.slice('river-pilot-failed-sends-'.length);
    for (const entry of readJsonArray(localStorage, key)) {
      if (!entry || typeof entry !== 'object') continue;
      const item = (entry as { item?: unknown }).item;
      if (!item || typeof item !== 'object') continue;
      const { id, text, attachments } = item as {
        id?: unknown;
        text?: unknown;
        attachments?: unknown;
      };
      if (typeof id !== 'string' || !id || handled.has(id)) continue;
      sends.push({
        id,
        threadId,
        text: typeof text === 'string' ? text : '',
        attachments: Array.isArray(attachments) ? (attachments as Attachment[]) : [],
      });
    }
  }
  return sends;
}

let legacyCache: { version: number; sends: LegacyFailedSend[] } | undefined;

export function useLegacyFailedSends() {
  return useSyncExternalStore(subscribe, () => {
    if (legacyCache?.version !== handledVersion)
      legacyCache = { version: handledVersion, sends: legacyFailedSends() };
    return legacyCache.sends;
  });
}

/** Hides a legacy failed send from this build; its web-storage record is left as it was. */
export function handleLegacyFailedSend(id: string) {
  const ids = handledIds();
  ids.add(id);
  localStorage.setItem(HANDLED_KEY, JSON.stringify([...ids]));
  handledVersion++;
  changed();
}

async function flushScroll(id: string) {
  const entry = scrolls.get(id);
  if (!entry) return;
  scrolls.delete(id);
  // Saved on the thread's host, once the host has confirmed a thread this
  // window is creating; one never created loses its position, and a newer
  // position replaces this one's wait.
  scrollWaits.get(id)?.abort();
  const owner = new AbortController();
  scrollWaits.set(id, owner);
  await confirmed(id, owner.signal)
    .then(() => entry.save(entry.patch))
    .catch(() => {})
    .finally(() => {
      if (scrollWaits.get(id) === owner) scrollWaits.delete(id);
    });
}
