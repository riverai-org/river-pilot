// What "Delete all local history" does in the window, apart from its
// confirmation: what the window keeps, asking the daemon, and following the
// deletion's record until it is done, clearing what the window keeps before
// anything of the app runs. Extension metadata must not read storage on import.
//
// The daemon's record of the deletion (`delete_local_history_status`) is the
// only word on it: the window infers nothing, and no timer decides anything.
// A timer only paces how often the window starts a daemon while none
// answers, which is safe to repeat.

import { registeredExtensions } from '@river-pilot-extensions';
import { givenWindow } from './givenWindow';

/** The deletion the window last cleared what it keeps for, by its id. */
export const SETTLED_KEY = 'river-pilot-delete-history-settled';
/** A failed deletion the user opened River Pilot beside, by its id. */
export const OPENED_KEY = 'river-pilot-delete-history-opened';
/** Session-only registry of mode-owned ephemeral browser tab IDs awaiting cleanup across reloads. */
export const EPHEMERAL_BROWSER_SESSION_KEY = 'river-pilot-ephemeral-browser-tabs';

/** What a window but the first keeps for itself (`windowStorage.ts`), in its session storage. */
export const WINDOW_HELD_KEY = 'river-pilot-window';

/** Reads and removes any mode-owned ephemeral browser tab IDs saved in `session`. */
export function drainEphemeralBrowserTabs(session: Storage = sessionStorage): string[] {
  try {
    const raw = session.getItem(EPHEMERAL_BROWSER_SESSION_KEY);
    session.removeItem(EPHEMERAL_BROWSER_SESSION_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((id): id is string => typeof id === 'string' && id.length > 0);
  } catch {
    return [];
  }
}

/**
 * What the window keeps of its own storage when local history is deleted:
 * how it looks and is laid out, and its own preferences. Every other key it
 * writes holds history (drafts, the search, per-thread and per-document
 * state) and goes; `HISTORY_STORAGE` names the fixed ones, and a test holds
 * every fixed key the window writes to one of the two lists.
 */
export const KEPT_STORAGE = [
  'river-pilot-theme',
  'river-pilot-palette',
  'river-pilot-user-theme',
  'river-pilot-setup-examples-hidden',
  'river-pilot-provider-promo-dismissed',
  'river-pilot-sortie-sound',
  'river-pilot-sortie-version',
  ...registeredExtensions.flatMap((extension) => extension.keptStorage ?? []),
  'river-pilot-editor-font',
  'river-pilot-ui-zoom',
  'river-pilot-favorite-models',
  'river-pilot-offers-seen',
  'river-pilot-referral-dismissed',
  'river-pilot-left',
  'river-pilot-right',
  'river-pilot-pane-left',
  'river-pilot-pane-right',
  'river-pilot-prs-detail',
  'river-pilot-sidebar-focus',
  'river-pilot-status-needs-height',
  'river-pilot-analytics-view',
  'river-pilot:chat-find-options',
  'river-pilot-global-views-cleared',
  'river-pilot-perf',
  'river-pilot-decision-placement',
  'river-pilot-chief-hint',
  'river-pilot-strip-hint',
  'river-pilot-strip-hint-after',
  'river-pilot-pane-start',
  'river-pilot-pane-per-thread',
  'river-pilot-pane-shown',
  'river-pilot-pane-placement',
  'river-pilot-plan-hidden-columns',
  'river-pilot-plan-hidden-columns-widths',
  'river-pilot-brief-hidden-columns',
  'river-pilot-brief-hidden-columns-widths',
  'river-pilot-send-message',
  SETTLED_KEY,
  OPENED_KEY,
];

/**
 * The fixed keys the window writes that hold history: the selection, the
 * split and navigation, what was searched, and the prefixes of per-item keys.
 */
export const HISTORY_STORAGE = [
  'river-pilot-selected',
  'river-pilot-split',
  'river-pilot-navigation',
  'river-pilot-need-expanded:',
  'river-pilot-warp-collapsed:',
  'river-pilot-subthreads-collapsed',
  'river-pilot-search-query',
  'river-pilot-model-routes',
  'river-pilot-recent-models',
  'river-pilot-daily-unsaved',
  'river-pilot-compose-migrated-failed-sends',
  'river-pilot-chief-listed',
  ...registeredExtensions.flatMap((extension) => extension.historyStorage ?? []),
  'river-pilot-seen-needs',
  'river-pilot-page-grants',
  'river-pilot-brief-state:',
  'river-pilot-brief-ack-ledger',
  'river-pilot-simulator-view:',
  EPHEMERAL_BROWSER_SESSION_KEY,
  WINDOW_HELD_KEY,
];

/**
 * Removes what the window keeps of history in its own storage: every key but
 * `KEPT_STORAGE` in `storage` (all of them for `everything`), and all of
 * `session`, which holds only this window's navigation and other state of
 * the moment.
 */
export function clearStoredHistory(
  storage: Storage = localStorage,
  session: Storage = sessionStorage,
  everything = false,
) {
  for (const key of Object.keys(storage)) {
    if (everything || !KEPT_STORAGE.includes(key)) storage.removeItem(key);
  }
  forgetWindow(session);
}

/**
 * Clears `session`. A window the host gave what it kept starts with none of
 * it: that names the threads and the search of the history deleted.
 */
export function forgetWindow(session: Storage = sessionStorage) {
  session.clear();
  if (givenWindow()) session.setItem(WINDOW_HELD_KEY, '{}');
}

/**
 * The record of this machine's deletion of local history
 * (`crate::local_history::status`): `none` asked for; `requested`, the store
 * not replaced yet; `deleting`, the rest being removed; `failed`, with its
 * `failure`; or `done`. There is only ever one deletion, `id`; `serving` says
 * whether the store serving is the new one.
 */
export interface DeletionRecord {
  state: 'none' | 'requested' | 'deleting' | 'failed' | 'done';
  id: string | null;
  /** What it covers: history, or everything (a full reset); history if unnamed. */
  scope?: 'history' | 'everything';
  serving: boolean;
  /** The data directory the record is of: the daemon's. */
  root?: string | null;
  /** Why it failed, in which phase, and when: each start that fails says so anew. */
  failure?: { message: string; phase: string; at?: string | null } | null;
}

/**
 * The record, and whether the daemon answers (`history_state`), of the
 * daemon the window is bound to, whose data directory is `root`: the
 * daemon's own record while it answers, the data directory's otherwise.
 * `unbound` says why a window is bound to no daemon on this computer, and
 * has no deletion of its history to follow.
 */
export interface HistoryState {
  answers: boolean;
  record: DeletionRecord;
  root?: string;
  unbound?: string;
}

/** How often the window looks again while a deletion goes on. */
export const TICK_MS = 500;

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/**
 * Starts a daemon with `ensure`, one start at a time: a start that takes a
 * while is never waited on, and never started twice over.
 */
function starter(ensure: () => Promise<unknown>) {
  let starting: Promise<unknown> | undefined;
  return () => {
    starting ??= ensure()
      .catch(() => {})
      .finally(() => {
        starting = undefined;
      });
  };
}

/**
 * Deletes this computer's history: stops drafts and asks the daemon, which
 * records the request, answers, and stops and starts again to delete; then
 * the window reloads and follows the record (`followHistory`). There is only
 * ever one deletion: while one is recorded and not done, asking starts no
 * other, and the window follows that one, with Retry if it failed.
 *
 * Nothing is asked unless the daemon the window links to (`linked`, its
 * record over the link) is the one it is bound to and follows (`state`), by
 * their data directory: a window bound to no daemon on this computer, or
 * linked to another, says so in the dialog.
 *
 * The deletion screen comes only once the daemon took the request: its
 * answer, or, its answer lost, a record that shows it (this request's, or a
 * deletion not yet done). While the answer is out, a daemon that is gone is
 * started again, and a record that shows the request taken is followed: the
 * request is never sent again. A refused request with no such record,
 * unreadable record included, rejects into the dialog, the drafts writable
 * again; one a daemon does not know says the background service is out of
 * date.
 */
export async function deleteLocalHistory({
  ask,
  linked,
  state,
  ensure,
  seal,
  unseal,
  storage = localStorage,
  beforeReload,
  reload = () => window.location.reload(),
  id = crypto.randomUUID(),
  wait = sleep,
}: {
  ask(id: string): Promise<unknown>;
  linked(): Promise<Partial<DeletionRecord>>;
  state(): Promise<HistoryState>;
  ensure(): Promise<unknown>;
  seal(): Promise<unknown>;
  unseal(): Promise<unknown>;
  storage?: Storage;
  beforeReload?: () => Promise<unknown>;
  reload?: () => void;
  id?: string;
  wait?: (ms: number) => Promise<void>;
}) {
  const [there, bound] = await Promise.all([
    linked().catch((error: unknown) => {
      throw outdated(error) ? new Error(OUTDATED) : error;
    }),
    state(),
  ]);
  if (bound.unbound !== undefined) throw new Error(`${UNBOUND} (${bound.unbound})`);
  if (typeof there.root === 'string' && typeof bound.root === 'string' && there.root !== bound.root)
    throw new Error(
      `This window links to the River Pilot keeping its data in ${there.root}, but follows the one in ${bound.root}; restart River Pilot, then try again.`,
    );
  await seal();
  const start = starter(ensure);
  // Taken: this request's record, or a deletion not yet done, by its id; a
  // record with no deletion behind it (an unreadable receipt) is no
  // evidence the daemon took anything.
  const taken = (record: DeletionRecord | undefined) =>
    record !== undefined &&
    (record.id === id ||
      (record.id !== null && record.state !== 'none' && record.state !== 'done'));
  let settled = false;
  type Outcome = { taken: true } | { error: unknown };
  const asking: Promise<Outcome> = ask(id).then(
    () => ({ taken: true }),
    (error: unknown) => ({ error }),
  );
  const watching: Promise<Outcome> = (async () => {
    while (!settled) {
      await wait(TICK_MS);
      if (settled) break;
      const known = await state().catch(() => undefined);
      if (!known) continue;
      if (!known.answers) start();
      if (taken(known.record)) return { taken: true } as const;
    }
    return asking;
  })();
  const outcome = await Promise.race([asking, watching]);
  settled = true;
  if ('error' in outcome) {
    // A daemon that does not know the request recorded nothing.
    if (outdated(outcome.error)) {
      await unseal();
      throw new Error(OUTDATED);
    }
    const record = await state().then(
      (known) => known.record,
      () => undefined,
    );
    if (!taken(record)) {
      await unseal();
      throw outcome.error;
    }
  }
  // Asked for again: a failure the user opened River Pilot beside is shown again,
  // with its Retry.
  storage.removeItem(OPENED_KEY);
  await beforeReload?.().catch(() => undefined);
  reload();
}

/** What the dialog says when the daemon does not know the request. */
export const OUTDATED =
  'This River Pilot’s background service is out of date; restart River Pilot to update it.';

/** What the dialog says in a window bound to no daemon on this computer. */
export const UNBOUND =
  'This window is not linked to a River Pilot on this computer, so it cannot delete this computer’s history';

/** Whether `error` is a daemon's refusal of a request it does not know. */
function outdated(error: unknown) {
  const text = error instanceof Error ? error.message : String(error);
  return /Unknown backend operation|unknown control command/.test(text);
}

/** Whether this window already cleared what it keeps for `record`. */
function settled(record: DeletionRecord, storage: Storage) {
  return record.id !== null && storage.getItem(SETTLED_KEY) === record.id;
}

/** Whether the user opened River Pilot beside `record`, which failed. */
function opened(record: DeletionRecord, storage: Storage) {
  return storage.getItem(OPENED_KEY) === openedMark(record);
}

/**
 * What Open River Pilot remembers of a failure: its deletion's id, or, for a
 * record with none (an unreadable receipt), that record of the daemon's data
 * directory. A deletion with an id, a receipt written again included, is
 * followed anew.
 */
function openedMark(record: DeletionRecord) {
  return record.id ?? `unreadable:${record.root ?? ''}`;
}

/**
 * Whether a record read once linked needs the window's attention: a
 * deletion under way, a failure the user has not seen, or one done whose
 * clearing this window has not done. The window then reloads, and
 * `followHistory` takes it from there.
 */
export function needsFollowing(record: DeletionRecord, storage: Storage = localStorage) {
  switch (record.state) {
    case 'none':
      return false;
    case 'requested':
    case 'deleting':
      return true;
    case 'failed':
      return !opened(record, storage) || (record.serving && !settled(record, storage));
    case 'done':
      return !settled(record, storage);
  }
}

/** What the start screen shows of a deletion under way. */
export type HistoryView =
  | { kind: 'deleting' }
  | { kind: 'failed'; error: string; retry(): Promise<unknown>; open(): void }
  /** The record could not be read; the loop goes on reading it. */
  | { kind: 'unreadable'; error: string; open(): void };

/**
 * At every launch, before the app's modules load, some of which read storage
 * as they load, and while the backend starts: follows this machine's
 * deletion of local history by its record, in one loop. Each turn reads the
 * record and whether the daemon answers (`state`); when none answers, it
 * starts one (`ensure`, one at a time, never waited on); and it renders from
 * the record it read, and nothing else:
 *
 * - none, or done: what the window keeps is cleared, once per deletion, if
 *   the new store serves; drafts are writable again; the loop ends;
 * - requested or deleting: "Deleting your history…";
 * - failed: its error, with Try again, which asks the daemon to go on
 *   (`retry`) and is otherwise nothing but another turn, and Open River Pilot,
 *   which ends the loop beside it; once the new store serves, what the
 *   window keeps is cleared too.
 *
 * Each turn reads at most one record at a time; one that takes longer than
 * `TICK_MS` is waited for over later turns. A record that cannot be read is
 * said so, with Open River Pilot, while the loop reads again. It goes on as long
 * as the deletion does, and says whether it followed one. `holding` says
 * whether it shows something, so the start is not counted as stalled
 * meanwhile.
 */
export async function followHistory({
  state,
  ensure,
  retry,
  clearCompose,
  unseal,
  closeBrowser,
  render,
  holding = () => {},
  storage = localStorage,
  session = sessionStorage,
  wait = sleep,
}: {
  state(): Promise<HistoryState>;
  ensure(): Promise<unknown>;
  retry(): Promise<unknown>;
  clearCompose(): Promise<unknown>;
  unseal(): Promise<unknown>;
  closeBrowser?: (id: string) => Promise<unknown>;
  render(view: HistoryView): void;
  holding?: (on: boolean) => void;
  storage?: Storage;
  session?: Storage;
  wait?: (ms: number) => Promise<void>;
}) {
  const start = starter(ensure);
  let reading: Promise<HistoryState | { unreadable: string }> | undefined;
  let openedNow = false;
  let followed = false;
  const open = () => {
    openedNow = true;
  };
  for (;;) {
    if (openedNow) break;
    const read = (reading ??= state().then(
      (known) => known,
      (error: unknown) => ({ unreadable: String(error) }),
    ));
    const known = await Promise.race([read, wait(TICK_MS).then(() => 'later' as const)]);
    if (known === 'later') continue;
    reading = undefined;
    if ('unreadable' in known) {
      // Shown as it is, never as the last record read; the loop reads again.
      followed = true;
      holding(true);
      render({ kind: 'unreadable', error: known.unreadable, open });
      await wait(TICK_MS);
      continue;
    }
    if (!known.answers) start();
    const { record } = known;
    if (record.serving && record.id !== null && !settled(record, storage)) {
      // Close any mode-owned native browser pages before clearing session storage erases their IDs.
      if (closeBrowser) {
        const stalePages = drainEphemeralBrowserTabs(session);
        if (stalePages.length > 0) {
          await Promise.allSettled(stalePages.map((id) => closeBrowser(id)));
        }
      }
      // A full reset leaves the window nothing of its own either: how it
      // looks and its preferences go too, for a first run.
      clearStoredHistory(storage, session, record.scope === 'everything');
      await clearCompose();
      storage.setItem(SETTLED_KEY, record.id);
    }
    if (record.state === 'none') break;
    followed = true;
    if (record.state === 'done') break;
    if (record.state === 'failed' && opened(record, storage)) break;
    holding(true);
    if (record.state === 'failed') {
      render({
        kind: 'failed',
        error: record.failure?.message ?? 'The deletion could not finish.',
        retry: () => retry().catch(() => {}),
        open: () => {
          storage.setItem(OPENED_KEY, openedMark(record));
          open();
        },
      });
    } else {
      render({ kind: 'deleting' });
    }
    await wait(TICK_MS);
  }
  holding(false);
  await unseal();
  return followed;
}

/**
 * Once linked, after every reconnect: reads the record, again at a pace
 * until a read succeeds (`stopped` ends it, when the page leaves the
 * session), and reloads, for the launch's `followHistory` to follow it,
 * when it shows a deletion this page has not followed (`needsFollowing`).
 */
export async function watchHistory({
  state,
  reload = () => window.location.reload(),
  stopped,
  storage = localStorage,
  wait = sleep,
}: {
  state(): Promise<HistoryState>;
  reload?: () => void;
  stopped(): boolean;
  storage?: Storage;
  wait?: (ms: number) => Promise<void>;
}) {
  while (!stopped()) {
    const known = await state().catch(() => undefined);
    if (stopped()) return;
    if (known) {
      if (needsFollowing(known.record, storage)) reload();
      return;
    }
    await wait(TICK_MS);
  }
}

/** Renders `view` into the start screen's message. */
export function renderOnStartup(message: HTMLElement, view: HistoryView) {
  if (view.kind === 'deleting') {
    if (message.dataset.history === 'deleting') return;
    message.dataset.history = 'deleting';
    message.setAttribute('role', 'status');
    message.replaceChildren('Deleting your history…');
    return;
  }
  const key = `${view.kind}:${view.error}`;
  if (message.dataset.history === key) {
    // The same view: its buttons stay, with the newest actions behind them.
    const [first, second] = [...message.querySelectorAll('button')];
    if (view.kind === 'failed') {
      first.onclick = () => press(first, view.retry);
      second.onclick = () => view.open();
    } else {
      first.onclick = () => view.open();
    }
    return;
  }
  message.dataset.history = key;
  const text = document.createElement('span');
  text.textContent =
    view.kind === 'failed'
      ? `River Pilot could not finish deleting this computer’s history: ${view.error}`
      : `River Pilot cannot read how deleting this computer’s history is going: ${view.error}. Trying again…`;
  const open = document.createElement('button');
  open.type = 'button';
  open.textContent = 'Open River Pilot';
  open.onclick = () => view.open();
  message.setAttribute('role', 'alert');
  if (view.kind === 'failed') {
    const retry = document.createElement('button');
    retry.type = 'button';
    retry.textContent = 'Try again';
    retry.onclick = () => press(retry, view.retry);
    message.replaceChildren(text, retry, open);
  } else {
    message.replaceChildren(text, open);
  }
}

/** Runs `action` with `button` disabled until it settles, then usable again. */
function press(button: HTMLButtonElement, action: () => Promise<unknown>) {
  button.disabled = true;
  void action()
    .catch(() => {})
    .finally(() => {
      button.disabled = false;
    });
}
