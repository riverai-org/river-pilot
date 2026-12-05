import { classifyLinkError as classify } from './linkError';
import { hostInvoke } from './provisional';
import type { Action, Thread } from './types';

export type ThreadPatch = Partial<
  Pick<
    Thread,
    | 'title'
    | 'instructions'
    | 'placement'
    | 'hold'
    | 'draft'
    | 'document'
    | 'scroll'
    | 'scrollAnchor'
  >
> & { id: string };

export { LinkError, isLinkError } from './linkError';

/** An id the window made for an action and when the user asked, so its owner runs it once. */
export interface Command {
  id: string;
  at: number;
}

// Each names its thread through `hostInvoke`, which sends nothing for one its
// host has not confirmed (`provisional.ts`).
export const act = <T = unknown>(action: Action, command?: Command) =>
  hostInvoke<T>('act', { action, command }).catch(classify);
export const backend = <T>(method: string, params: object) =>
  hostInvoke<T>('backend', { method, params }).catch(classify);
export const workflow = <T>(threadId: string, operation: string, input: object = {}) =>
  hostInvoke<T>('workflow', { threadId, operation, input }).catch(classify);

export async function saveThread(patch: ThreadPatch): Promise<Thread> {
  const { id } = patch;
  let thread: Thread | undefined;
  if (patch.title !== undefined)
    thread = await act<Thread>({ action: 'set_title', id, title: patch.title });
  if (patch.instructions !== undefined)
    thread = await act<Thread>({
      action: 'set_instructions',
      id,
      instructions: patch.instructions,
    });
  if (patch.placement !== undefined)
    thread = await act<Thread>({ action: 'set_placement', id, placement: patch.placement });
  if (patch.hold !== undefined)
    thread = await act<Thread>({ action: 'set_hold', id, hold: patch.hold });
  if (patch.document !== undefined)
    thread = await act<Thread>({ action: 'open_document', id, document: patch.document });
  if (patch.draft !== undefined || patch.scroll !== undefined)
    thread = await act<Thread>({
      action: 'save_draft',
      id,
      draft: patch.draft ?? null,
      scroll: patch.scroll ?? null,
      scrollAnchor: patch.scrollAnchor ?? null,
    });
  if (!thread) throw new Error('Nothing to save');
  return thread;
}
