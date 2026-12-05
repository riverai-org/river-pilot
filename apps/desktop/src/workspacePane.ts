import type { Location } from './navigation';
import { storedPreference } from './storedPreference';

/**
 * Before each thread kept its own choice, this one setting showed or hid the
 * workspace pane for every thread. It is no longer written: it stays as the
 * choice of a thread that has none of its own, so an upgrade changes nothing
 * on screen.
 */
export const SHARED_WORKSPACE_PANE_KEY = 'river-pilot-pane-right';

/** The pane's one shown or hidden state for every thread, while it is not kept per thread. */
export const GLOBAL_WORKSPACE_PANE_KEY = 'river-pilot-pane-shown';

/**
 * Whether the pane is shown or hidden for every thread at once (`all`, the default) or each
 * thread keeps its own (`thread`): this device's choice, in Settings → Appearance.
 */
export const panePerThread = storedPreference<'all' | 'thread'>(
  'river-pilot-pane-per-thread',
  (saved) => (saved === 'thread' ? 'thread' : 'all'),
);

export const workspacePaneKey = (thread: string) =>
  `${SHARED_WORKSPACE_PANE_KEY}-${thread || 'empty'}`;

/** Where the workspace pane's tabs show: in a column beside the chat, or in the chat's place. */
export type PanePlacement = 'beside' | 'takeover';

/**
 * A screen at least this many points wide is a large one. At their default scaling a 16-inch
 * MacBook's screen (1,728) is large and a 14-inch one's (1,512) is not.
 */
export const LARGE_SCREEN = 1600;

const LEGACY_PLACEMENT_KEY = 'river-pilot-pane-placement';

/**
 * This device's choice of how the workspace pane opens: as tabs above the chat, or in a sidebar
 * beside it.
 */
export const paneStart = storedPreference<PanePlacement>('river-pilot-pane-start', (saved) => {
  if (saved === 'beside' || saved === 'takeover') return saved;
  const legacy =
    typeof sessionStorage === 'undefined' ? null : sessionStorage.getItem(LEGACY_PLACEMENT_KEY);
  return legacy === 'beside' ? 'beside' : 'takeover';
});

/**
 * Whether a thread with no choice of its own, and no tab, starts with the sidebar open: where
 * the pane is a sidebar, on a large screen, in a window wide enough for three columns.
 */
export function startsOpen(screenWidth: number, wide: boolean, placement: PanePlacement): boolean {
  return placement === 'beside' && wide && screenWidth >= LARGE_SCREEN;
}

/** Whether `thread` has a tab saved in its workspace pane. */
function hasTabs(storage: Pick<Storage, 'getItem'>, thread: string): boolean {
  const saved = storage.getItem(`river-pilot-workspace-${thread || 'empty'}`);
  return !!saved && (JSON.parse(saved) as { tabs: unknown[] }).tabs.length > 0;
}

/**
 * Whether the workspace pane shows. While `perThread` says so each thread keeps its own choice;
 * otherwise one choice holds for every thread, and a thread with none falls back to its own as
 * below until the first is made. The empty thread id is the window with no thread selected.
 * A thread with no choice shows the pane while it has a tab open there, or where
 * `startsOpen` says a new thread's pane is open; elsewhere the pane stays out of the way
 * until a document or view opens.
 */
export function createWorkspacePaneStore(
  storage: Pick<Storage, 'getItem' | 'setItem'>,
  startsOpen: () => boolean = () => false,
  perThread: () => boolean = () => true,
) {
  const shown = new Map<string, boolean>();
  const listeners = new Set<() => void>();
  const thread = (thread: string) => {
    let value = shown.get(thread);
    if (value === undefined) {
      const saved =
        storage.getItem(workspacePaneKey(thread)) ?? storage.getItem(SHARED_WORKSPACE_PANE_KEY);
      value = saved === null ? hasTabs(storage, thread) || startsOpen() : saved !== 'hidden';
      shown.set(thread, value);
    }
    return value;
  };
  const own = (id: string) => {
    if (perThread()) return thread(id);
    const saved = storage.getItem(GLOBAL_WORKSPACE_PANE_KEY);
    return saved === null ? thread(id) : saved !== 'hidden';
  };
  const set = (id: string, value: boolean) => {
    const saved = value ? 'shown' : 'hidden';
    let changed: boolean;
    if (perThread()) {
      storage.setItem(workspacePaneKey(id), saved);
      changed = shown.get(id) !== value;
      shown.set(id, value);
    } else {
      // One choice for every thread: any thread that showed otherwise changes with it.
      changed = storage.getItem(GLOBAL_WORKSPACE_PANE_KEY) !== saved;
      storage.setItem(GLOBAL_WORKSPACE_PANE_KEY, saved);
    }
    if (changed) listeners.forEach((listener) => listener());
  };
  return {
    shown: own,
    set,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

export type WorkspacePaneStore = ReturnType<typeof createWorkspacePaneStore>;

/**
 * Whether moving from `previous` to `next` opens another document in the
 * same thread (a tab the user picked, a document an agent opened, history
 * back to one), which shows that thread's workspace pane. Moving to another
 * thread never does: its pane stays as the user left it there, whatever
 * tabs it has.
 */
export function opensDocument(previous: Location, next: Location): boolean {
  return (
    !!next.document && next.thread === previous.thread && next.document.id !== previous.document?.id
  );
}
