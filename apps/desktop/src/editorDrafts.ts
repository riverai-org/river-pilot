import { useSyncExternalStore } from 'react';
import { currentComposeHosts } from './composerDrafts';

/**
 * The thread documents edited in the workspace pane whose unsaved text this
 * window keeps in local storage until it is saved (`ThreadInstructions`).
 */
export const EDITOR_NOUNS = ['instructions', 'scratchpad'] as const;

export const editorDraftKey = (noun: (typeof EDITOR_NOUNS)[number], id: string) =>
  `river-pilot-${noun}-draft-${id}`;

/** Where `PlanPane` keeps a new plan for thread `id` until it is created. */
export const newPlanDraftKey = (id: string) => `river-pilot-plan-draft-${id}-new`;

const EDITOR_DRAFT = /^river-pilot-(instructions|scratchpad)-draft-(.+)$/;
const NEW_PLAN_DRAFT = /^river-pilot-plan-draft-(.+)-new$/;

/** Unsaved text this window holds for a thread that is gone. */
export interface OrphanEditorDraft {
  threadId: string;
  noun: 'instructions' | 'scratchpad' | 'plan';
  text: string;
}

const keyOf = ({ noun, threadId }: OrphanEditorDraft) =>
  noun === 'plan' ? newPlanDraftKey(threadId) : editorDraftKey(noun, threadId);

/** The unsaved text stored under `key`, if it is an editor or new-plan draft. */
function draftAt(key: string): OrphanEditorDraft | undefined {
  const editor = EDITOR_DRAFT.exec(key);
  const plan = editor ? null : NEW_PLAN_DRAFT.exec(key);
  if (!editor && !plan) return undefined;
  const stored = JSON.parse(localStorage.getItem(key) ?? '{}') as Record<string, unknown>;
  const field = (name: string) => (typeof stored[name] === 'string' ? stored[name] : '');
  if (editor) {
    const text = field('text');
    return text.trim() && text !== field('previous')
      ? { threadId: editor[2], noun: editor[1] as 'instructions' | 'scratchpad', text }
      : undefined;
  }
  const name = field('name').trim();
  const text = [name && `# ${name}`, field('overview'), field('plan')]
    .filter((part) => part.trim())
    .join('\n\n');
  return plan && text ? { threadId: plan[1], noun: 'plan', text } : undefined;
}

/**
 * Unsaved Instructions, Scratchpad and new-plan text whose thread is not in
 * `threadIds`, as when another client deleted the thread while this window
 * held an edit, whether or not this window was open then. The text stays
 * where its editor stored it until the user dismisses it. Nothing is listed
 * before this window knows which hosts it shows.
 */
export function orphanEditorDrafts(threadIds: ReadonlySet<string>): OrphanEditorDraft[] {
  if (currentComposeHosts() === undefined) return [];
  const orphans: OrphanEditorDraft[] = [];
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    const draft = key ? draftAt(key) : undefined;
    if (draft && !threadIds.has(draft.threadId)) orphans.push(draft);
  }
  return orphans.sort(
    (a, b) => a.threadId.localeCompare(b.threadId) || a.noun.localeCompare(b.noun),
  );
}

const listeners = new Set<() => void>();
let version = 0;

export function dismissEditorDraft(orphan: OrphanEditorDraft) {
  localStorage.removeItem(keyOf(orphan));
  version += 1;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** `orphanEditorDrafts`, read again on each render and after each dismissal. */
export function useOrphanEditorDrafts(threadIds: ReadonlySet<string>): OrphanEditorDraft[] {
  useSyncExternalStore(subscribe, () => version);
  return orphanEditorDrafts(threadIds);
}
