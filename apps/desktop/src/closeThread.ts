import { act } from './api';
import { cachedComposerDraft, flushDrafts } from './composerDrafts';
import { EDITOR_NOUNS, editorDraftKey, newPlanDraftKey } from './editorDrafts';
import { holdsUnsent, uploading } from './outbox';
import { flushPlanDraft } from './planDrafts';
import type { Thread } from './types';

const editorKeys = (id: string) => EDITOR_NOUNS.map((noun) => editorDraftKey(noun, id));

const UNSAVED = 'This thread has unsaved work. Clear it before closing the thread.';

/**
 * Whether thread `id` holds work this window has not saved: a composer
 * draft, a send or upload in flight, or an Instructions, Scratchpad, or new
 * plan draft.
 */
function unsavedWork(id: string): boolean {
  const draft = cachedComposerDraft(id);
  const planKey = newPlanDraftKey(id);
  // Plan autosaves are debounced; storage alone can miss the latest edits.
  flushPlanDraft(planKey);
  const hasEditorDraft = editorKeys(id).some((key) => {
    const stored = localStorage.getItem(key);
    return stored && (JSON.parse(stored) as { text: string }).text.trim();
  });
  return Boolean(
    draft?.text.trim() ||
    draft?.attachments.length ||
    holdsUnsent(id) ||
    uploading(id) ||
    hasEditorDraft ||
    localStorage.getItem(planKey) !== null,
  );
}

/** A close this window refused because the thread holds something to keep. */
export class KeptThread extends Error {}

/** Throws if thread `id` holds unsaved work this window already knows of. */
export function refuseUnsavedClose(id: string): void {
  if (unsavedWork(id)) throw new KeptThread(UNSAVED);
}

/** The daemon capability that closes a thread only while it is still untitled. */
export const CLOSE_IF_UNTITLED = 'close_if_untitled';

/**
 * Whether leaving `thread` may discard it: a quick new thread still under
 * its placeholder title, with nothing unsaved in this window. The window
 * then asks a `views` read whether its host lists it as unused, and its
 * owner closes it only if it is still untitled and unused when the close
 * arrives.
 */
export function discardsOnLeave(thread: Pick<Thread, 'id' | 'untitled'> | undefined): boolean {
  return Boolean(thread?.untitled && !unsavedWork(thread.id));
}

/**
 * The quick new threads that left the screen, each held until a `views`
 * reply read after it left says whether it is still unused.
 */
export function createLeaves() {
  let shown: readonly string[] = [];
  let reads = 0;
  /** Each waiting thread, with the read it left before. */
  const left = new Map<string, number>();
  return {
    /**
     * Records the threads on screen now, holding those `untitled` names
     * that left. Returns the read to make for the waiting threads, or 0
     * when none waits.
     */
    show(now: readonly string[], untitled: (id: string) => boolean): number {
      for (const id of shown) if (!now.includes(id) && untitled(id)) left.set(id, reads + 1);
      shown = now;
      return left.size ? ++reads : 0;
    },
    /**
     * Takes the threads that left before `read` was made, returning those
     * still off screen that `discards` says go. Later leaves wait for theirs.
     */
    weigh(read: number, discards: (id: string) => boolean): string[] {
      const gone: string[] = [];
      for (const [id, before] of left) {
        if (before > read) continue;
        left.delete(id);
        if (!shown.includes(id) && discards(id)) gone.push(id);
      }
      return gone;
    },
  };
}

/**
 * Closes thread `id` on its host if it holds no unsaved work, and forgets its
 * editor drafts. With `ifUntitled` the host closes it only while it is still
 * untitled and unused, and a thread it keeps throws `KeptThread`.
 */
export async function closeUnusedThread(id: string, ifUntitled = false): Promise<void> {
  await flushDrafts(id);
  refuseUnsavedClose(id);
  const answer = await act<{ kept?: boolean } | null>(
    ifUntitled ? { action: 'close_thread', id, ifUntitled } : { action: 'close_thread', id },
  );
  if (answer?.kept) throw new KeptThread('The thread was named or used before it closed.');
  for (const key of editorKeys(id)) localStorage.removeItem(key);
}
