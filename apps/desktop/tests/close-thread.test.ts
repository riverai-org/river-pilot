// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  closeUnusedThread,
  createLeaves,
  discardsOnLeave,
  KeptThread,
  refuseUnsavedClose,
} from '../src/closeThread';
import { composerDraft, loadDrafts, updateComposerDraft } from '../src/composerDrafts';
import { act } from '../src/api';
import { invoke } from '@tauri-apps/api/core';
import { submit } from '../src/outbox';
import { registerPlanDraft } from '../src/planDrafts';
import type { Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
beforeEach(() => {
  vi.mocked(act).mockClear();
  vi.mocked(invoke)
    .mockReset()
    .mockImplementation(async () => true);
});

function unused(): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'New thread',
    cwd: '/workspace',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: true,
    queuePaused: false,
    warp: null,
  };
}

describe('closing unused threads', () => {
  it('closes directly without sending a retirement action', async () => {
    const thread = unused();
    await closeUnusedThread(thread.id);
    expect(act).toHaveBeenCalledExactlyOnceWith({ action: 'close_thread', id: thread.id });
  });

  it('waits for pending draft saves and preserves the draft instead of closing', async () => {
    const thread = unused();
    composerDraft(thread);
    let release = () => {};
    const saved = new Promise<boolean>((resolve) => (release = () => resolve(true)));
    vi.mocked(invoke).mockImplementation(() => saved);
    updateComposerDraft(thread.id, (draft) => ({ ...draft, text: 'Unsent work' }));
    const closing = closeUnusedThread(thread.id);
    const rejected = expect(closing).rejects.toThrow(/unsaved work/);
    expect(invoke).toHaveBeenCalledOnce();
    expect(act).not.toHaveBeenCalled();
    release();
    await rejected;
    expect(composerDraft(thread).text).toBe('Unsent work');
    expect(act).not.toHaveBeenCalled();
  });

  it('preserves a draft saved on this machine before a restart, without opening the thread', async () => {
    const thread = unused();
    loadDrafts([{ threadId: thread.id, text: 'Typed before restarting', attachments: [], rev: 3 }]);
    await expect(closeUnusedThread(thread.id)).rejects.toThrow(/unsaved work/);
    expect(act).not.toHaveBeenCalled();
  });

  it('preserves attachment-only drafts', async () => {
    const thread = unused();
    composerDraft(thread);
    updateComposerDraft(thread.id, (draft) => ({
      ...draft,
      attachments: [{ path: '/saved/file.pdf', name: 'file.pdf', mediaType: 'application/pdf' }],
    }));
    await expect(closeUnusedThread(thread.id)).rejects.toThrow(/unsaved work/);
    expect(act).not.toHaveBeenCalled();
    expect(composerDraft(thread).attachments).toHaveLength(1);
  });

  it('preserves messages still in the outbox', async () => {
    const thread = unused();
    await submit(
      {
        id: crypto.randomUUID(),
        threadId: thread.id,
        prompt: 'Work',
        skills: [],
        attachments: [],
        delivery: 'queue',
      },
      1,
    );
    await expect(closeUnusedThread(thread.id)).rejects.toThrow(/unsaved work/);
    expect(act).not.toHaveBeenCalled();
  });

  it.each(['instructions', 'scratchpad'])('preserves unsaved %s edits', async (noun) => {
    const thread = unused();
    const key = `river-pilot-${noun}-draft-${thread.id}`;
    const draft = { previous: '', text: 'Local editor work' };
    localStorage.setItem(key, JSON.stringify(draft));
    await expect(closeUnusedThread(thread.id)).rejects.toThrow(/unsaved work/);
    expect(act).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem(key)!)).toEqual(draft);
  });

  it.each([true, false])(
    'preserves new-plan drafts before or after persistence: pending=%s',
    async (pending) => {
      const thread = unused();
      const key = `river-pilot-plan-draft-${thread.id}-new`;
      const draft = {
        revision: 0,
        name: 'Local plan',
        overview: '',
        plan: '# Unsent work',
        todos: [],
      };
      const persist = () => localStorage.setItem(key, JSON.stringify(draft));
      const unregister = pending ? registerPlanDraft(key, persist) : () => {};
      if (!pending) persist();
      try {
        await expect(closeUnusedThread(thread.id)).rejects.toThrow(/unsaved work/);
        expect(act).not.toHaveBeenCalled();
        expect(JSON.parse(localStorage.getItem(key)!)).toEqual(draft);
      } finally {
        unregister();
      }
    },
  );

  it('does not call an unmounted plan editor while closing', async () => {
    const thread = unused();
    const key = `river-pilot-plan-draft-${thread.id}-new`;
    const unregister = registerPlanDraft(key, () => {
      throw new Error('Unmounted plan editor must not be called');
    });
    unregister();
    await closeUnusedThread(thread.id);
    expect(act).toHaveBeenCalledExactlyOnceWith({ action: 'close_thread', id: thread.id });
  });

  it('removes empty local editor drafts only after a successful close', async () => {
    const thread = unused();
    const keys = ['instructions', 'scratchpad'].map((noun) => `river-pilot-${noun}-draft-${thread.id}`);
    for (const key of keys) localStorage.setItem(key, JSON.stringify({ previous: '', text: '' }));
    vi.mocked(act).mockRejectedValueOnce(new Error('Close failed'));
    await expect(closeUnusedThread(thread.id)).rejects.toThrow('Close failed');
    for (const key of keys) expect(localStorage.getItem(key)).not.toBeNull();
    await closeUnusedThread(thread.id);
    for (const key of keys) expect(localStorage.getItem(key)).toBeNull();
  });

  it('never attempts deletion if saving fails', async () => {
    const thread = unused();
    composerDraft(thread);
    vi.mocked(invoke).mockRejectedValue(new Error('Disk full'));
    updateComposerDraft(thread.id, (draft) => ({ ...draft, text: 'Keep this' }));
    await expect(closeUnusedThread(thread.id)).rejects.toThrow('Disk full');
    expect(act).not.toHaveBeenCalled();
  });

  it('does not seed an empty composer when closing an unopened thread with a saved draft', async () => {
    const thread = { ...unused(), draft: 'Saved before restarting' };
    vi.mocked(act).mockRejectedValueOnce(new Error('Saved draft'));
    await expect(closeUnusedThread(thread.id)).rejects.toThrow('Saved draft');
    expect(composerDraft(thread).text).toBe(thread.draft);
  });

  it('propagates a backend refusal instead of treating it as a successful close', async () => {
    vi.mocked(act).mockRejectedValueOnce(new Error('Saved conversation'));
    await expect(closeUnusedThread(unused().id)).rejects.toThrow('Saved conversation');
  });
});

describe('leaving a new thread', () => {
  it('discards an untitled thread with nothing unsaved here', () => {
    expect(discardsOnLeave(unused())).toBe(true);
    expect(discardsOnLeave(undefined)).toBe(false);
  });

  it('keeps a thread the user named', () => {
    const named: Thread = { ...unused(), title: 'Placeholder for later', untitled: false };
    expect(discardsOnLeave(named)).toBe(false);
  });

  it('keeps a thread with a typed draft or an attachment', () => {
    const typed = unused();
    composerDraft(typed);
    updateComposerDraft(typed.id, (draft) => ({ ...draft, text: 'Half a thought' }));
    expect(discardsOnLeave(typed)).toBe(false);
    const attached = unused();
    composerDraft(attached);
    updateComposerDraft(attached.id, (draft) => ({
      ...draft,
      attachments: [{ path: '/saved/shot.png', name: 'shot.png', mediaType: 'image/png' }],
    }));
    expect(discardsOnLeave(attached)).toBe(false);
  });

  it('refuses unsaved work with a refusal a silent close can tell apart', () => {
    const thread = unused();
    composerDraft(thread);
    updateComposerDraft(thread.id, (draft) => ({ ...draft, text: 'Keep' }));
    expect(() => refuseUnsavedClose(thread.id)).toThrow(KeptThread);
  });

  it('keeps a thread whose first message is still on its way', async () => {
    const thread = unused();
    await submit(
      {
        id: crypto.randomUUID(),
        threadId: thread.id,
        prompt: 'Work',
        skills: [],
        attachments: [],
        delivery: 'queue',
      },
      1,
    );
    expect(discardsOnLeave(thread)).toBe(false);
  });

  it('asks the host to close only while untitled, and keeps local drafts when it keeps the thread', async () => {
    const thread = unused();
    const key = `river-pilot-instructions-draft-${thread.id}`;
    localStorage.setItem(key, JSON.stringify({ previous: '', text: '' }));
    vi.mocked(act).mockResolvedValueOnce({ kept: true });
    await expect(closeUnusedThread(thread.id, true)).rejects.toThrow(KeptThread);
    expect(act).toHaveBeenCalledExactlyOnceWith({
      action: 'close_thread',
      id: thread.id,
      ifUntitled: true,
    });
    expect(localStorage.getItem(key)).not.toBeNull();
    await closeUnusedThread(thread.id, true);
    expect(localStorage.getItem(key)).toBeNull();
  });
});

describe('threads leaving the screen', () => {
  const untitled =
    (...ids: string[]) =>
    (id: string) =>
      ids.includes(id);

  it('holds a thread that left until a read made after it weighs it, however late', () => {
    const leaves = createLeaves();
    expect(leaves.show(['a'], untitled('a'))).toBe(0);
    const read = leaves.show(['b'], untitled('a'));
    expect(read).toBeGreaterThan(0);
    expect(leaves.weigh(read, (id) => id === 'a')).toEqual(['a']);
    expect(leaves.show(['c'], untitled('a'))).toBe(0);
  });

  it('weighs a thread once, and drops one still in use', () => {
    const leaves = createLeaves();
    leaves.show(['a'], untitled('a'));
    const read = leaves.show(['b'], untitled('a'));
    expect(leaves.weigh(read, () => false)).toEqual([]);
    expect(leaves.weigh(read, () => true)).toEqual([]);
  });

  it('keeps a thread back on screen before it was weighed', () => {
    const leaves = createLeaves();
    leaves.show(['a'], untitled('a'));
    const read = leaves.show(['b'], untitled('a'));
    leaves.show(['a'], untitled('a'));
    expect(leaves.weigh(read, () => true)).toEqual([]);
  });

  it('leaves a thread that left after a read to its own read, whatever order they answer in', () => {
    const leaves = createLeaves();
    leaves.show(['a'], untitled('a', 'b'));
    const first = leaves.show(['b'], untitled('a', 'b'));
    const second = leaves.show(['c'], untitled('a', 'b'));
    expect(leaves.weigh(first, () => true)).toEqual(['a']);
    expect(leaves.weigh(second, () => true)).toEqual(['b']);

    // Left, back, and left again: the read made before the second leave
    // does not judge it.
    leaves.show(['d'], untitled('d'));
    const older = leaves.show(['e'], untitled('d'));
    leaves.show(['d'], untitled('d'));
    const newer = leaves.show(['e'], untitled('d'));
    expect(leaves.weigh(older, () => true)).toEqual([]);
    expect(leaves.weigh(newer, () => true)).toEqual(['d']);
  });

  it('lets a named thread or one still beside the selection go unweighed', () => {
    const leaves = createLeaves();
    leaves.show(['a', 'b'], untitled('b'));
    expect(leaves.show(['b'], untitled('b'))).toBe(0);
    leaves.show(['b', 'c'], untitled('b'));
    const read = leaves.show(['c'], untitled('b'));
    expect(leaves.weigh(read, () => true)).toEqual(['b']);
  });
});
