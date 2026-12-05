// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest';
import { setComposeHosts } from '../src/composerDrafts';
import {
  dismissEditorDraft,
  editorDraftKey,
  newPlanDraftKey,
  orphanEditorDrafts,
} from '../src/editorDrafts';

const store = (key: string, draft: { previous: string; text: string }) =>
  localStorage.setItem(key, JSON.stringify(draft));

describe('editor drafts of a thread that is gone', () => {
  beforeEach(() => {
    localStorage.clear();
    setComposeHosts(['self']);
  });

  it('lists unsaved Instructions and Scratchpad text only for threads that are gone', () => {
    const gone = crypto.randomUUID();
    const here = crypto.randomUUID();
    store(editorDraftKey('instructions', gone), { previous: '', text: 'Report every result.' });
    store(editorDraftKey('scratchpad', gone), { previous: 'Saved', text: 'Saved' });
    store(editorDraftKey('scratchpad', here), { previous: '', text: 'Still editing' });
    localStorage.setItem('river-pilot-plan-draft-unrelated-new', '{}');
    expect(orphanEditorDrafts(new Set([here]))).toEqual([
      { threadId: gone, noun: 'instructions', text: 'Report every result.' },
    ]);
  });

  it('lists a new plan that was never created, as its Markdown', () => {
    const id = crypto.randomUUID();
    localStorage.setItem(
      newPlanDraftKey(id),
      JSON.stringify({
        revision: 0,
        name: 'Ship it',
        overview: '',
        plan: '- [ ] Merge',
        todos: [],
      }),
    );
    localStorage.setItem(`${newPlanDraftKey(id)}-view`, 'editor');
    const [plan] = orphanEditorDrafts(new Set());
    expect(plan).toEqual({ threadId: id, noun: 'plan', text: '# Ship it\n\n- [ ] Merge' });
    dismissEditorDraft(plan);
    expect(localStorage.getItem(newPlanDraftKey(id))).toBeNull();
    expect(orphanEditorDrafts(new Set())).toEqual([]);
  });

  it('ignores blank text', () => {
    store(editorDraftKey('instructions', crypto.randomUUID()), { previous: 'Old', text: '  ' });
    expect(orphanEditorDrafts(new Set())).toEqual([]);
  });

  it('keeps the text where the editor stored it until it is dismissed', () => {
    const id = crypto.randomUUID();
    store(editorDraftKey('scratchpad', id), { previous: '', text: 'Notes' });
    store(editorDraftKey('instructions', id), { previous: '', text: 'Rules' });
    const [instructions, scratchpad] = orphanEditorDrafts(new Set());
    expect([instructions.noun, scratchpad.noun]).toEqual(['instructions', 'scratchpad']);
    dismissEditorDraft(scratchpad);
    expect(localStorage.getItem(editorDraftKey('scratchpad', id))).toBeNull();
    expect(orphanEditorDrafts(new Set())).toEqual([instructions]);
    expect(JSON.parse(localStorage.getItem(editorDraftKey('instructions', id))!).text).toBe(
      'Rules',
    );
  });
});
