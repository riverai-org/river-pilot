import { describe, expect, it } from 'vitest';
import {
  closeTab,
  moveTab,
  emptyWorkspace,
  fileTab,
  localFilePath,
  openTab,
  planOwnerId,
  type WorkspaceState,
  type WorkspaceTab,
} from '../src/workspace';
import { indentation, receiveDocument, savedDocument, type FileDocument } from '../src/fileBuffer';
import { preserveFileDraft, recoverFileDraft, unsavedDraftErrors } from '../src/fileDrafts';
import { planRows } from '../src/PlanList';
import type { Artifact, Thread } from '../src/types';

it('offers Finder only for a document tab whose file is on this Mac', () => {
  const text = {
    kind: 'text',
    document: { path: '/repo/note.md', content: '', hash: 'h' },
  } as const;
  expect(localFilePath(fileTab(text, '/repo', undefined, null))).toBe('/repo/note.md');
  expect(
    localFilePath(fileTab({ kind: 'image', path: '/repo/a.png' }, '/repo', undefined, null)),
  ).toBe('/repo/a.png');
  expect(
    localFilePath(fileTab({ kind: 'binary', path: '/repo/a.mp3' }, '/repo', undefined, null)),
  ).toBe('/repo/a.mp3');
  // Another host, or a remote workspace, has its files on another machine.
  expect(localFilePath(fileTab(text, '/repo', undefined, 'vm'))).toBeUndefined();
  expect(localFilePath(fileTab(text, 'box:/repo', undefined, null))).toBeUndefined();
  expect(localFilePath({ id: 'work', kind: 'work' })).toBeUndefined();
  expect(
    localFilePath({ id: 'plan:p', kind: 'plan', threadId: 't', artifactId: 'p' }),
  ).toBeUndefined();
});

it('routes non-text previews away from the editor and preserves the previous tab on cancel', () => {
  const text = fileTab(
    { kind: 'text', document: { path: '/note.md', content: 'note', hash: 'h' } },
    '/',
    undefined,
    null,
  );
  expect(text.kind).toBe('file');
  const previous = openTab(emptyWorkspace, text);
  for (const kind of ['binary', 'too_large'] as const) {
    const external = fileTab({ kind, path: '/audio.mp3' }, '/', undefined, null);
    expect(external).toMatchObject({ kind: 'external', reason: kind, path: '/audio.mp3' });
    const opened = openTab(previous, external);
    expect(openTab(opened, external).tabs).toHaveLength(2);
    expect(closeTab(opened, external.id)).toEqual(previous);
  }
});

it('opens image previews in a deduplicated image tab, not the unsupported-file panel', () => {
  const image = fileTab(
    { kind: 'image', path: '/project/screenshot.jpeg' },
    '/project',
    undefined,
    null,
  );
  expect(image).toEqual({
    id: 'file:/project/screenshot.jpeg',
    kind: 'image',
    path: '/project/screenshot.jpeg',
    cwd: '/project',
    host: null,
  });
  const opened = openTab(emptyWorkspace, image);
  expect(openTab(opened, image).tabs).toEqual([image]);
  expect(closeTab(opened, image.id)).toEqual(emptyWorkspace);
});

const file: WorkspaceTab = {
  id: 'file:/project/a.ts',
  kind: 'file',
  host: null,
  path: '/project/a.ts',
  cwd: '/project',
};
const plans: WorkspaceTab = { id: 'plans', kind: 'plans' };
const plan: WorkspaceTab = { id: 'plan:p', kind: 'plan', threadId: 'thread', artifactId: 'p' };

describe('editor tabs', () => {
  it('starts empty and focuses existing tabs without replacing the index', () => {
    expect(emptyWorkspace.tabs).toEqual([]);
    const state = openTab(openTab(openTab(emptyWorkspace, plans), plan), file);
    const focused = openTab(state, plans);
    expect(focused.tabs).toEqual([plans, plan, file]);
    expect(focused.active).toBe('plans');
    expect(state.active).toBe(file.id);
  });
  it('closes inactive tabs without changing focus and selects a neighbor for active tabs', () => {
    const state = openTab(openTab(openTab(emptyWorkspace, plans), plan), file);
    expect(closeTab(state, plan.id).active).toBe(file.id);
    const closed = closeTab(state, file.id);
    expect(closed.active).toBe(plan.id);
    const last = closeTab(closeTab(closed, plan.id), plans.id);
    expect(last.tabs).toEqual([]);
    expect(last.active).toBe('');
    expect(closeTab(state, 'missing')).toEqual(state);
  });
  it('round-trips tabs and the consumed document request', () => {
    const state = { ...openTab(emptyWorkspace, file), document: file.path };
    expect(JSON.parse(JSON.stringify(state))).toEqual(state);
  });
});

const document = (content: string): FileDocument => ({ path: '/file', content, hash: content });
describe('file buffers', () => {
  it('reloads clean buffers but retains dirty text and its original base', () => {
    const first = receiveDocument(undefined, document('original'));
    expect(receiveDocument(first, document('external')).text).toBe('external');
    const edited = { ...first, text: 'my edits' };
    const conflicted = receiveDocument(edited, document('external'));
    expect(conflicted.text).toBe('my edits');
    expect(conflicted.base).toEqual(document('original'));
    expect(conflicted.disk).toEqual(document('external'));
  });
  it('retains typing during an in-flight save and detects later external edits', () => {
    const buffer = { ...receiveDocument(undefined, document('old')), text: 'new typing' };
    const saved = savedDocument(buffer, document('submitted text'));
    expect(saved.text).toBe('new typing');
    expect(saved.base.content).toBe('submitted text');
    expect(receiveDocument(saved, document('external')).text).toBe('new typing');
  });
  it('keeps an Undo to the original text while a save is pending, including recovery', () => {
    const original = receiveDocument(undefined, document('A'));
    const pending = { ...original, text: 'A', retainText: true };
    const watched = receiveDocument(JSON.parse(JSON.stringify(pending)), document('B'));
    expect(watched.text).toBe('A');
    const saved = savedDocument(watched, document('B'));
    expect(saved.text).toBe('A');
    expect(saved.base.content).toBe('B');
    expect(saved.retainText).toBe(false);
  });
  it('recovers in-memory drafts when persistent storage is full', () => {
    const buffer = { ...receiveDocument(undefined, document('disk')), text: 'my edits' };
    const unavailable = {
      setItem() {
        throw new Error('storage full');
      },
      removeItem() {
        throw new Error('storage full');
      },
      getItem() {
        return null;
      },
    };
    expect(preserveFileDraft('/full-storage', buffer, unavailable)).toContain('storage full');
    expect(recoverFileDraft('/full-storage', unavailable)).toEqual(buffer);
    expect(unsavedDraftErrors.has('/full-storage')).toBe(true);
    const saved = savedDocument(buffer, document('my edits'));
    expect(preserveFileDraft('/full-storage', saved, { setItem() {}, removeItem() {} })).toBe('');
    expect(recoverFileDraft('/full-storage', unavailable)).toBeUndefined();
    expect(unsavedDraftErrors.has('/full-storage')).toBe(false);
  });
  it('moves a draft kept under the attached host label to the host id key', () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
      removeItem: (key: string) => void store.delete(key),
    };
    const buffer = { ...receiveDocument(undefined, document('base')), text: 'my edits' };
    const legacy = JSON.stringify(['vm-ada', 'mac:/w/a.md']);
    const current = JSON.stringify(['8f2c-host-id', 'mac:/w/a.md']);
    store.set(`river-pilot-file-draft-${legacy}`, JSON.stringify(buffer));
    expect(recoverFileDraft(current, storage, legacy)).toEqual(buffer);
    expect(store.has(`river-pilot-file-draft-${legacy}`)).toBe(false);
    expect(store.has(`river-pilot-file-draft-${current}`)).toBe(true);
    expect(recoverFileDraft(current, storage, legacy)).toEqual(buffer);
  });
  it('becomes clean after save and can receive another external revision', () => {
    const buffer = { ...receiveDocument(undefined, document('old')), text: 'submitted' };
    const saved = savedDocument(buffer, document('submitted'));
    expect(saved.text).toBe(saved.base.content);
    expect(receiveDocument(saved, document('external')).text).toBe('external');
  });
  it.each([
    ['a\n\tb\n\t\tc', '\t'],
    ['a\n    b\n        c', '    '],
    ['a\n  b\n    c', '  '],
    ['', '  '],
    ['a\r\n\tb\r\n\tc', '\t'],
  ])('detects indentation from content', (text, expected) =>
    expect(indentation(text)).toBe(expected),
  );
});

describe('plan index', () => {
  it('keeps each plan under its owning thread and warp, including Trash', () => {
    const index = {
      warps: [{ id: 'warp', name: 'Editor', color: 0 }],
      threads: [
        { id: 'a', warp: 'warp' },
        { id: 'b', warp: null },
      ] as Thread[],
      plans: [
        { id: 'one', threadId: 'a', at: '2026-09-28', state: 'active' },
        { id: 'two', threadId: 'b', at: '2026-09-27', trashed: true },
      ] as Artifact[],
    };
    const rows = planRows(index);
    expect(rows.map((r) => r.warp?.id)).toEqual(['warp', undefined]);
    expect(rows[1].plan.trashed).toBe(true);
    expect(planRows(index, 'a').map((r) => r.thread.id)).toEqual(['a']);
    expect(planRows(index, 'missing')).toEqual([]);
  });
});

it("opens another thread's requested plan under the plan's own thread", () => {
  const tab = { id: 'plan:p1', kind: 'plan' as const, artifactId: 'p1', threadId: 'viewer' };
  expect(planOwnerId(tab, undefined)).toBe('viewer');
  expect(planOwnerId(tab, [{ id: 'p1', threadId: 'author' }])).toBe('author');
  expect(planOwnerId(tab, [{ id: 'other', threadId: 'author' }])).toBe('viewer');
});

it('moves a tab to another tab’s place, shifting those between, and keeps the open one', () => {
  const tab = (kind: 'work' | 'plans' | 'needs' | 'scratchpad'): WorkspaceTab => ({
    id: kind,
    kind,
  });
  const state: WorkspaceState = {
    tabs: [tab('work'), tab('plans'), tab('needs'), tab('scratchpad')],
    active: 'plans',
    document: '',
  };
  const order = (moved: WorkspaceState) => moved.tabs.map((item) => item.id);
  expect(order(moveTab(state, 'work', 'needs'))).toEqual(['plans', 'needs', 'work', 'scratchpad']);
  expect(order(moveTab(state, 'scratchpad', 'work'))).toEqual([
    'scratchpad',
    'work',
    'plans',
    'needs',
  ]);
  expect(moveTab(state, 'work', 'needs').active).toBe('plans');
  expect(moveTab(state, 'work', 'work')).toBe(state);
  expect(moveTab(state, 'work', 'gone')).toBe(state);
});
