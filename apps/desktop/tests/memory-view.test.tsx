// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as backendAct } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { Memory } from '../src/Memory';
import type { Action, MemoryJournal, MemoryList, MemoryPreview, Thread } from '../src/types';

const listeners = new Map<string, () => void>();
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    listeners.set(event, handler);
    return () => {};
  }),
}));
/** What the daemon announces as a memory change. */
const emit = (event: string) => listeners.get(event)!();
vi.mock('../src/subscribed', () => ({
  fetchWhenSubscribed: (_: unknown, fetch: () => void) => fetch(),
}));
vi.mock('../src/api', () => ({ act: vi.fn() }));

let journal: MemoryJournal;
let usage: unknown;
let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const select = vi.fn();
const setEnabled = vi.fn();

function thread(id: string, title: string): Thread {
  return {
    id,
    title,
    cwd: `/code/${id}`,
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
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}
const threads = [thread('a', 'Alpha'), thread('b', 'Beta')];

let list: MemoryList;
let edits: Action[];

function previewOf(id: string): MemoryPreview {
  return {
    thread: id,
    participation: { consume: false, capture: true },
    chosen: null,
    context: { repo: `/code/${id}/.git`, warp: null },
    consumed: false,
    layer: '',
    lines: 0,
    bytes: 0,
    overTarget: false,
    injected: [],
  };
}

/** The core: previews answered through `answers`, so a test can delay one. */
let previews: Map<string, (preview: MemoryPreview) => void>;
let approve: (action: Action) => Promise<unknown>;
let choose: () => Promise<unknown>;
let edit: () => Promise<unknown>;

beforeEach(() => {
  capabilities = ['memory', 'memory_confirm', 'memory_agent', 'memory_usage'];
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  previews = new Map();
  edits = [];
  approve = async () => ({});
  choose = async () => ({});
  edit = async () => ({});
  journal = { entries: [], more: false, total: 0 };
  usage = { notes: {}, lastDream: null, dreamHours: [6, 18] };
  list = {
    setting: {
      enabled: true,
      defaults: { consume: false, capture: true },
      inference: { enabled: false },
    },
    revision: 1,
    ceiling: 80_000,
    targetLines: 200,
    targetBytes: 25_000,
    notes: [],
    choices: {},
  };
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action !== 'memory') return {};
    if (action.op.op === 'list') return list;
    if (action.op.op === 'preview') {
      const id = action.op.thread;
      return new Promise<MemoryPreview>((resolve) => previews.set(id, resolve));
    }
    if (action.op.op === 'approve') return approve(action);
    if (action.op.op === 'edit') {
      edits.push(action);
      return edit();
    }
    if (action.op.op === 'choose') return choose();
    if (action.op.op === 'journal') return journal;
    if (action.op.op === 'usage') return usage;
    return {};
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

let capabilities: readonly string[] = ['memory', 'memory_confirm', 'memory_agent', 'memory_usage'];

async function render(selected?: Thread, consumeByDefault = true, shown = threads) {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <Memory
          threads={shown}
          thread={selected}
          enabled
          consumeByDefault={consumeByDefault}
          setEnabled={setEnabled}
          select={select}
          fail={fail}
        />
      </DaemonCapabilities>,
    ),
  );
}

const flush = () => act(async () => {});
const answer = (id: string) => act(async () => previews.get(id)!(previewOf(id)));
const button = (text: string) =>
  [...container.querySelectorAll('button')].find((element) => element.textContent === text)!;
const textarea = () => container.querySelector<HTMLTextAreaElement>('textarea')!;

function type(element: HTMLTextAreaElement | HTMLSelectElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value')!.set!;
  act(() => {
    setter.call(element, value);
    element.dispatchEvent(
      new Event(element instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }),
    );
  });
}

it('keeps a draft the core refused and clears one it kept', async () => {
  await render(threads[0]);
  await answer('a');
  await act(async () => button('Remember something').click());
  type(textarea(), 'Use the gateway.');
  approve = async () => {
    throw new Error('turn memory on in Settings');
  };
  await act(async () => container.querySelector('form')!.requestSubmit());
  await flush();
  expect(fail).toHaveBeenCalled();
  expect(textarea().value).toBe('Use the gateway.');
  approve = async () => ({ id: 'n1' });
  await act(async () => container.querySelector('form')!.requestSubmit());
  await flush();
  expect(container.querySelector('form')).toBeNull();
});

it('lets a thread opt in explicitly while the default is off, and back to the defaults', async () => {
  await render(threads[0]);
  await answer('a');
  const box = [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find(
    (input) => input.parentElement?.textContent?.includes('This thread sees memories'),
  )!;
  expect(box.checked).toBe(false);
  await act(async () => box.click());
  expect(backendAct).toHaveBeenCalledWith({
    action: 'memory',
    op: { op: 'choose', thread: 'a', participation: { consume: true, capture: true } },
  });
});

it('ignores a preview that arrives after the selection moved on', async () => {
  await render(threads[0]);
  const selector = container.querySelector<HTMLSelectElement>(
    'select[aria-label="Preview for thread"]',
  )!;
  type(selector, 'b');
  await answer('b');
  // The scope choices for a memory typed by hand come from the preview.
  await act(async () => button('Remember something').click());
  const scopes = () =>
    [...container.querySelectorAll<HTMLSelectElement>('.memory-scope-kind select')[0].options].map(
      (option) => option.value,
    );
  expect(scopes()).toContain('repo:/code/b/.git');
  // Alpha's older answer lands now.
  await answer('a');
  expect(scopes()).toContain('repo:/code/b/.git');
  expect(scopes()).not.toContain('repo:/code/a/.git');
  const box = [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find(
    (input) => input.parentElement?.textContent?.includes('This thread sees memories'),
  )!;
  await act(async () => box.click());
  const chosen = vi
    .mocked(backendAct)
    .mock.calls.map(([action]) => action)
    .filter((action) => action.action === 'memory' && action.op.op === 'choose');
  expect(chosen).toEqual([
    {
      action: 'memory',
      op: { op: 'choose', thread: 'b', participation: { consume: true, capture: true } },
    },
  ]);
});

it('submits an edit against the revision the draft was opened from', async () => {
  const note = {
    id: 'n1',
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const },
    importance: 10,
    recordedAt: '2026-11-08T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'The rule.',
  };
  list = { ...list, notes: [note] };
  await render(threads[0]);
  await answer('a');
  await act(async () => container.querySelector<HTMLButtonElement>('button.memory-note')!.click());
  await act(async () => button('Edit').click());
  // Another window changed the note meanwhile; the list reloads at revision 2.
  list = { ...list, notes: [{ ...note, revision: 2, text: 'The rule, changed elsewhere.' }] };
  type(container.querySelector<HTMLTextAreaElement>('.memory-open textarea')!, 'The rule, mine.');
  await act(async () =>
    container.querySelector<HTMLFormElement>('.memory-open form')!.requestSubmit(),
  );
  await flush();
  expect(edits).toEqual([
    {
      action: 'memory',
      op: {
        op: 'edit',
        id: 'n1',
        revision: 1,
        text: 'The rule, mine.',
        scope: 'global',
        kind: 'rule',
        path: '',
        title: '',
      },
    },
  ]);
});

it('a change finishing after the selection moved on refreshes the selected thread, not its own', async () => {
  await render(threads[0]);
  await answer('a');
  let finish!: () => void;
  choose = () => new Promise((resolve) => (finish = () => resolve({})));
  const box = () =>
    [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find((input) =>
      input.parentElement?.textContent?.includes('This thread sees memories'),
    )!;
  await act(async () => box().click());
  const selector = container.querySelector<HTMLSelectElement>(
    'select[aria-label="Preview for thread"]',
  )!;
  type(selector, 'b');
  await answer('b');
  await act(async () => finish());
  // The change's refresh asked for Beta's preview, the selected one.
  const asked = vi
    .mocked(backendAct)
    .mock.calls.map(([action]) => action)
    .filter((action) => action.action === 'memory' && action.op.op === 'preview')
    .map((action) =>
      action.action === 'memory' && action.op.op === 'preview' ? action.op.thread : '',
    );
  expect(asked.slice(-1)).toEqual(['b']);
  await answer('b');
  await act(async () => box().click());
  const chosen = vi
    .mocked(backendAct)
    .mock.calls.map(([action]) => action)
    .filter((action) => action.action === 'memory' && action.op.op === 'choose')
    .map((action) =>
      action.action === 'memory' && action.op.op === 'choose' ? action.op.thread : '',
    );
  expect(chosen).toEqual(['a', 'b']);
});

it("previews again when the default or the thread's context changes, not only the store", async () => {
  await render(threads[0], false);
  await answer('a');
  const asked = () =>
    vi
      .mocked(backendAct)
      .mock.calls.map(([action]) => action)
      .filter((action) => action.action === 'memory' && action.op.op === 'preview').length;
  const before = asked();
  await render(threads[0], true);
  expect(asked()).toBe(before + 1);
  await answer('a');
  const moved = threads.map((candidate) =>
    candidate.id === 'a' ? { ...candidate, cwd: '/code/elsewhere' } : candidate,
  );
  await render(moved[0], true, moved);
  expect(asked()).toBe(before + 2);
});

it('says when a memory typed in the tab waits over the ceiling', async () => {
  await render(threads[0]);
  await answer('a');
  await act(async () => button('Remember something').click());
  type(textarea(), 'A long rule.');
  approve = async () => ({ id: 'held', status: 'pending', text: 'A long rule.' });
  await act(async () => container.querySelector('form')!.requestSubmit());
  await flush();
  expect(container.querySelector('[role="status"]')!.textContent).toContain('pending');
  expect(container.querySelector('form')).toBeNull();
});

it('a draft belongs to the note it was opened on, whatever is shown next', async () => {
  const a = {
    id: 'a1',
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const },
    importance: 10,
    recordedAt: '2026-11-08T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'Note A.',
  };
  const b = { ...a, id: 'b1', status: 'pending' as const, text: 'Note B, waiting.' };
  list = { ...list, notes: [a, b] };
  await render(threads[0]);
  await answer('a');
  await act(async () => container.querySelector<HTMLButtonElement>('button.memory-note')!.click());
  await act(async () => button('Edit').click());
  type(container.querySelector<HTMLTextAreaElement>('.memory-open textarea')!, 'Note A, mine.');
  // A memory typed meanwhile lands over the ceiling; "Show it" opens B.
  await act(async () => button('Remember something').click());
  type(container.querySelector<HTMLTextAreaElement>('.memory-form textarea')!, 'Long.');
  approve = async () => ({ ...b });
  await act(async () => container.querySelector<HTMLFormElement>('.memory-form')!.requestSubmit());
  await flush();
  await act(async () => button('Show it').click());
  expect(container.querySelector('.memory-open textarea')).toBeNull();
  expect(container.querySelector('.memory-open pre')!.textContent).toBe('Note B, waiting.');
  expect(edits).toEqual([]);
});

it('a save finishing late closes only the draft it saved', async () => {
  const a = {
    id: 'a1',
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const },
    importance: 10,
    recordedAt: '2026-11-08T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'Note A.',
  };
  const b = { ...a, id: 'b1', text: 'Note B.' };
  list = { ...list, notes: [a, b] };
  await render(threads[0]);
  await answer('a');
  const notes = () => container.querySelectorAll<HTMLButtonElement>('button.memory-note');
  const editor = () => container.querySelector<HTMLTextAreaElement>('.memory-open textarea');
  let finish!: () => void;
  edit = () =>
    new Promise(
      (resolve) => (finish = () => resolve({ ...a, text: 'Note A, mine.', revision: 2 })),
    );
  await act(async () => notes()[0].click());
  await act(async () => button('Edit').click());
  type(editor()!, 'Note A, mine.');
  await act(async () =>
    container.querySelector<HTMLFormElement>('.memory-open form')!.requestSubmit(),
  );
  // Typing on while the save is out: the newer text stays when it lands,
  // and its next save builds on the revision that save produced.
  type(editor()!, 'Note A, mine, and more.');
  await act(async () => finish());
  await flush();
  expect(editor()!.value).toBe('Note A, mine, and more.');
  edit = async () => ({ ...a, text: 'Note A, mine, and more.', revision: 3 });
  await act(async () =>
    container.querySelector<HTMLFormElement>('.memory-open form')!.requestSubmit(),
  );
  await flush();
  expect(edits.at(-1)).toMatchObject({ op: { op: 'edit', id: 'a1', revision: 2 } });
  expect(editor()).toBeNull();
  // And a draft on another note is untouched by A's late save.
  await act(async () => notes()[0].click());
  await act(async () => button('Edit').click());
  type(editor()!, 'Note A, again.');
  edit = () => new Promise((resolve) => (finish = () => resolve({ ...a, revision: 4 })));
  await act(async () =>
    container.querySelector<HTMLFormElement>('.memory-open form')!.requestSubmit(),
  );
  await act(async () => notes()[1].click());
  await act(async () => button('Edit').click());
  type(editor()!, 'Note B, mine.');
  await act(async () => finish());
  await flush();
  expect(editor()!.value).toBe('Note B, mine.');
});

it('an older answer arriving after a change does not undo it in view', async () => {
  const a = {
    id: 'a1',
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const },
    importance: 10,
    recordedAt: '2026-11-08T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'Note A.',
  };
  list = { ...list, notes: [a] };
  // Every list request is answered by hand, in whatever order the test wants.
  const lists: ((data: MemoryList) => void)[] = [];
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action !== 'memory') return {};
    if (action.op.op === 'list') return new Promise<MemoryList>((resolve) => lists.push(resolve));
    if (action.op.op === 'preview') {
      const id = action.op.thread;
      return new Promise<MemoryPreview>((resolve) => previews.set(id, resolve));
    }
    return {};
  });
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true);
  try {
    await render(threads[0]);
    await act(async () => lists.shift()!(list));
    await answer('a');
    const notes = () => container.querySelectorAll<HTMLButtonElement>('button.memory-note');
    expect(notes()).toHaveLength(1);
    // A refresh is out when the purge is made (a `river-pilot-memory` event's); the
    // purge's own refresh follows it and is answered first.
    await act(async () => {
      emit('river-pilot-memory');
    });
    const stale = lists.shift()!;
    const stalePreview = previews.get('a')!;
    await act(async () => notes()[0].click());
    await act(async () => button('Purge').click());
    await flush();
    expect(lists).toHaveLength(1);
    await act(async () => lists.shift()!({ ...list, revision: 2, notes: [] }));
    expect(notes()).toHaveLength(0);
    await act(async () => stale(list));
    expect(notes()).toHaveLength(0);
    // Likewise the preview of the same thread from before the change.
    await act(async () =>
      previews.get('a')!({ ...previewOf('a'), participation: { consume: true, capture: true } }),
    );
    expect(container.textContent).toContain('Sees memories');
    await act(async () => stalePreview(previewOf('a')));
    expect(container.textContent).toContain('Sees memories');
    expect(container.textContent).not.toContain('Does not see memories');
  } finally {
    confirm.mockRestore();
  }
});

it('submitting again while an approval or a save is out sends nothing more', async () => {
  const approvals: Action[] = [];
  let finish!: () => void;
  approve = (action) => {
    approvals.push(action);
    return new Promise((resolve) => (finish = () => resolve({})));
  };
  await render(threads[0]);
  await answer('a');
  await act(async () => button('Remember something').click());
  type(container.querySelector<HTMLTextAreaElement>('.memory-form textarea')!, 'Once.');
  const form = () => container.querySelector<HTMLFormElement>('.memory-form')!;
  await act(async () => form().requestSubmit());
  await act(async () => form().requestSubmit());
  expect(button('Remembering…').disabled).toBe(true);
  expect(approvals).toHaveLength(1);
  await act(async () => finish());
  await flush();
  expect(approvals).toHaveLength(1);
  expect(container.querySelector('.memory-form')).toBeNull();

  const a = {
    id: 'a1',
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const },
    importance: 10,
    recordedAt: '2026-11-08T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'Note A.',
  };
  list = { ...list, notes: [a] };
  await act(async () => emit('river-pilot-memory'));
  await answer('a');
  edit = () => new Promise((resolve) => (finish = () => resolve({ ...a, revision: 2 })));
  await act(async () => container.querySelector<HTMLButtonElement>('button.memory-note')!.click());
  await act(async () => button('Edit').click());
  type(container.querySelector<HTMLTextAreaElement>('.memory-open textarea')!, 'Note A, once.');
  const editForm = () => container.querySelector<HTMLFormElement>('.memory-open form')!;
  await act(async () => editForm().requestSubmit());
  await act(async () => editForm().requestSubmit());
  expect(button('Saving…').disabled).toBe(true);
  expect(edits).toHaveLength(1);
  await act(async () => finish());
  await flush();
  expect(edits).toHaveLength(1);
});

it('a candidate offers Confirm, which makes it a directive and opens that', async () => {
  const candidate = {
    id: 'c1',
    kind: 'rule' as const,
    class: 'note' as const,
    scope: 'global',
    status: 'candidate' as const,
    author: { who: 'agent' as const, thread: 'a', item: 'm1' },
    importance: 5,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: ['a#m1'],
    revision: 1,
    text: 'Use the LLM gateway for evals.',
  };
  const directive = {
    ...candidate,
    id: 'd1',
    class: 'directive' as const,
    status: 'verified' as const,
    author: { who: 'human' as const, thread: 'a', item: 'm1' },
    replaces: 'c1',
  };
  list = { ...list, notes: [candidate] };
  const promotions: Action[] = [];
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action !== 'memory') return {};
    if (action.op.op === 'list') return list;
    if (action.op.op === 'preview') {
      const id = action.op.thread;
      return new Promise<MemoryPreview>((resolve) => previews.set(id, resolve));
    }
    if (action.op.op === 'promote') {
      promotions.push(action);
      list = { ...list, revision: 2, notes: [{ ...candidate, status: 'retired' }, directive] };
      return directive;
    }
    return {};
  });
  await render(threads[0]);
  await answer('a');
  const shown = [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
    [...select.options].some((option) => option.value === 'pending'),
  )!;
  type(shown, 'pending');
  await act(async () => container.querySelector<HTMLButtonElement>('button.memory-note')!.click());
  expect(button('Confirm')).not.toBeNull();
  expect(button('Edit')).not.toBeNull();
  await act(async () => button('Confirm').click());
  await flush();
  expect(promotions).toHaveLength(1);
  expect(promotions[0]).toMatchObject({
    action: 'memory',
    op: { op: 'promote', id: 'c1', revision: 1, request: expect.stringMatching(/^[0-9a-f-]{36}$/) },
  });
  // The new directive is what is open now; it offers no Confirm.
  expect(container.querySelector('.memory-open pre')!.textContent).toBe(
    'Use the LLM gateway for evals.',
  );
  expect(container.querySelector('.memory-open')!.textContent).toContain('The user said');
  expect(
    [...container.querySelectorAll('button')].find((b) => b.textContent === 'Confirm'),
  ).toBeUndefined();
});

it('offers Confirm only when the daemon can confirm', async () => {
  const candidate = {
    id: 'c1',
    kind: 'rule' as const,
    class: 'note' as const,
    scope: 'global',
    status: 'candidate' as const,
    author: { who: 'agent' as const, thread: 'a' },
    importance: 5,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: [],
    revision: 1,
    text: 'Candidate.',
  };
  list = { ...list, notes: [candidate] };
  capabilities = ['memory'];
  await render(threads[0]);
  await answer('a');
  const shown = [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
    [...select.options].some((option) => option.value === 'pending'),
  )!;
  type(shown, 'pending');
  await act(async () => container.querySelector<HTMLButtonElement>('button.memory-note')!.click());
  expect(
    [...container.querySelectorAll('button')].find((el) => el.textContent === 'Confirm'),
  ).toBeUndefined();
  expect(button('Edit')).toBeDefined();
});

it('purging names the memories linked by replacement that go with it', async () => {
  const base = {
    kind: 'rule' as const,
    class: 'note' as const,
    scope: 'global',
    importance: 5,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: [],
    revision: 1,
  };
  const proposal = {
    ...base,
    id: 'p1',
    status: 'retired' as const,
    author: { who: 'agent' as const, thread: 'a' },
    text: 'Keep PRs small.',
  };
  const directive = {
    ...base,
    id: 'd1',
    class: 'directive' as const,
    status: 'verified' as const,
    author: { who: 'human' as const, thread: 'a', item: 'm1' },
    text: 'Keep PRs small.',
    replaces: 'p1',
  };
  const other = {
    ...base,
    id: 'n1',
    status: 'candidate' as const,
    author: { who: 'agent' as const, thread: 'a' },
    text: 'Unrelated.',
  };
  list = { ...list, notes: [proposal, directive, other] };
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false);
  try {
    await render(threads[0]);
    await answer('a');
    const notes = () => [...container.querySelectorAll<HTMLButtonElement>('button.memory-note')];
    await act(async () =>
      notes()
        .find((note) => note.textContent!.includes('Keep PRs small'))!
        .click(),
    );
    await act(async () => button('Purge').click());
    expect(confirm).toHaveBeenCalledTimes(1);
    const prompt = confirm.mock.calls[0][0] as string;
    expect(prompt).toContain('linked to it by replacement');
    expect(prompt).toContain('Keep PRs small.');
    expect(prompt).not.toContain('Unrelated');
    // Declined: nothing purged.
    expect(
      vi
        .mocked(backendAct)
        .mock.calls.some(([action]) => action.action === 'memory' && action.op.op === 'purge'),
    ).toBe(false);
    // A memory with nothing linked gets the plain prompt.
    const shown = [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
      [...select.options].some((option) => option.value === 'pending'),
    )!;
    type(shown, 'pending');
    await act(async () =>
      notes()
        .find((note) => note.textContent!.includes('Unrelated'))!
        .click(),
    );
    await act(async () => button('Purge').click());
    expect(confirm.mock.calls[1][0] as string).not.toContain('linked to it by replacement');
  } finally {
    confirm.mockRestore();
  }
});

it('a confirmation finishing late does not pull the user back, and a handwritten candidate offers none', async () => {
  const base = {
    kind: 'rule' as const,
    class: 'note' as const,
    scope: 'global',
    status: 'candidate' as const,
    importance: 5,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: [],
    revision: 1,
  };
  const a = {
    ...base,
    id: 'c1',
    author: { who: 'agent' as const, thread: 'a' },
    text: 'Candidate A.',
  };
  const b = {
    ...base,
    id: 'c2',
    author: { who: 'agent' as const, thread: 'a' },
    text: 'Candidate B.',
  };
  const imported = {
    ...base,
    id: 'x1',
    author: { who: 'external' as const },
    text: 'Handwritten.',
  };
  list = { ...list, notes: [a, b, imported] };
  const finishes = new Map<string, () => void>();
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action !== 'memory') return {};
    if (action.op.op === 'list') return list;
    if (action.op.op === 'preview') {
      const id = action.op.thread;
      return new Promise<MemoryPreview>((resolve) => previews.set(id, resolve));
    }
    if (action.op.op === 'promote') {
      const { id } = action.op;
      return new Promise((resolve) => {
        finishes.set(id, () => {
          list = {
            ...list,
            notes: [
              { ...a, status: 'retired' },
              b,
              imported,
              { ...a, id: 'd1', class: 'directive', status: 'verified' },
            ],
          };
          resolve({ ...a, id: 'd1', class: 'directive', status: 'verified' });
        });
      });
    }
    return {};
  });
  const finish = () => finishes.get('c1')!();
  await render(threads[0]);
  await answer('a');
  const shown = [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
    [...select.options].some((option) => option.value === 'pending'),
  )!;
  type(shown, 'pending');
  const notes = () => [...container.querySelectorAll<HTMLButtonElement>('button.memory-note')];
  // Confirm A, move on to B while it is out: B offers its own Confirm, and
  // A finishing leaves B open.
  await act(async () => notes()[0].click());
  await act(async () => button('Confirm').click());
  // While A's confirmation is out, A cannot be edited or retired under it;
  // B can be confirmed on its own, and A stays held meanwhile.
  expect(button('Edit').disabled).toBe(true);
  expect(button('Retire').disabled).toBe(true);
  await act(async () => notes()[1].click());
  expect(button('Edit').disabled).toBe(false);
  await act(async () => button('Confirm').click());
  await act(async () => notes()[0].click());
  expect(button('Edit').disabled).toBe(true);
  expect(button('Confirming…').disabled).toBe(true);
  await act(async () => notes()[1].click());
  expect(container.querySelector('.memory-open pre')!.textContent).toBe('Candidate B.');
  expect(button('Confirming…').disabled).toBe(true);
  await act(async () => finish());
  await flush();
  expect(container.querySelector('.memory-open pre')!.textContent).toBe('Candidate B.');
  // A note written by hand outside River Pilot cannot be confirmed into a directive.
  await act(async () =>
    notes()
      .find((note) => note.textContent!.includes('Handwritten'))!
      .click(),
  );
  expect(container.querySelector('.memory-open pre')!.textContent).toBe('Handwritten.');
  expect(
    [...container.querySelectorAll('button')].find((el) => el.textContent === 'Confirm'),
  ).toBeUndefined();
});

it('a remembering finishing late keeps newer text in view', async () => {
  let finish!: () => void;
  approve = () => new Promise((resolve) => (finish = () => resolve({})));
  await render(threads[0]);
  await answer('a');
  await act(async () => button('Remember something').click());
  const editor = () => container.querySelector<HTMLTextAreaElement>('.memory-form textarea');
  type(editor()!, 'First.');
  await act(async () => container.querySelector<HTMLFormElement>('.memory-form')!.requestSubmit());
  type(editor()!, 'Second, still being typed.');
  await act(async () => finish());
  await flush();
  expect(editor()!.value).toBe('Second, still being typed.');
  approve = async () => ({});
  await act(async () => container.querySelector<HTMLFormElement>('.memory-form')!.requestSubmit());
  await flush();
  expect(editor()).toBeNull();
});

it('arranges memories as a tree by folder and shows the journal as a timeline', async () => {
  const base = {
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'verified' as const,
    author: { who: 'human' as const, thread: 'a', item: 'm1' },
    importance: 10,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: [],
    revision: 2,
  };
  const filed = {
    ...base,
    id: 'd1',
    text: 'Use the gateway.',
    path: 'engineering/evals',
    title: 'Evals use the gateway',
    filing: {
      by: 'agent',
      at: '2026-11-09T01:00:00Z',
      rationale: 'Where the eval conventions live.',
    },
  };
  const unfiled = { ...base, id: 'd2', text: 'Short PRs.' };
  list = { ...list, notes: [filed, unfiled] };
  journal = {
    total: 2,
    more: false,
    entries: [
      {
        id: 'e2',
        batch: 'b2',
        at: '2026-11-09T01:00:00Z',
        actor: { kind: 'dreamer', thread: 'agent' },
        op: 'edit',
        note: 'd1',
        before: { ...filed, path: null, title: null, filing: null, revision: 1 },
        after: filed,
        purged: false,
      },
      {
        id: 'e1',
        batch: 'b1',
        at: '2026-11-09T00:00:00Z',
        actor: { kind: 'human', action: 'act-1' },
        op: 'create',
        note: 'd1',
        after: { ...filed, path: null, title: null, filing: null, revision: 1 },
        purged: false,
      },
    ],
  };
  usage = {
    notes: {
      d1: {
        exposures: 4,
        recalls: 1,
        threads: { a: { count: 5, lastAt: '2026-11-09T02:00:00Z' } },
        lastAt: '2026-11-09T02:00:00Z',
      },
    },
    lastDream: {
      id: 'dream-1',
      at: '2026-11-09T06:00:30Z',
      slot: '2026-11-09 06:00',
      read: ['a'],
      proposed: [],
      filed: ['d1'],
      retired: [],
    },
    dreamHours: [6, 18],
  };
  await render(threads[0]);
  await answer('a');
  const view = [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
    [...select.options].some((option) => option.value === 'tree'),
  )!;
  type(view, 'tree');
  const headings = [...container.querySelectorAll('.memory-list h4')].map((h) => h.textContent);
  expect(headings).toEqual(['Unfiled', 'engineering/evals']);
  expect(container.querySelector('.memory-list')!.textContent).toContain('Evals use the gateway');
  // Opening the filed note shows its filing.
  await act(async () =>
    [...container.querySelectorAll<HTMLButtonElement>('button.memory-note')]
      .find((note) => note.textContent!.includes('gateway'))!
      .click(),
  );
  const filedLine = container.querySelector('.memory-filed')!.textContent!;
  expect(filedLine).toContain('engineering/evals');
  expect(filedLine).toContain('Where the eval conventions live.');
  // The timeline lists the journal, newest first, naming who did what.
  type(view, 'timeline');
  await flush();
  // Above it, the layer's composition and use, and the last dream.
  const composition = container.querySelector('.memory-composition')!.textContent!;
  expect(composition).toContain('2 directives');
  expect(composition).toContain('Used 5 times');
  expect(composition).toContain('1 never yet');
  expect(composition).toContain('read 1 thread, proposed 0, filed 1');
  const rows = [...container.querySelectorAll('.memory-timeline li')];
  expect(rows).toHaveLength(2);
  expect(rows[0].textContent).toContain('edit');
  expect(rows[0].textContent).toContain('memory agent');
  expect(rows[0].textContent).toContain('folder (root) → engineering/evals');
  expect(rows[1].textContent).toContain('create');
  expect(rows[1].textContent).toContain('by you');
  // A dream that analyzed conversations says how many and at what cost,
  // by the daemon's own count.
  (usage as { lastDream: Record<string, unknown> }).lastDream = {
    id: 'dream-2',
    at: '2026-11-09T18:00:30Z',
    slot: '2026-11-09 18:00',
    read: ['a'],
    proposed: ['d1'],
    filed: [],
    retired: [],
    analyzed: ['a', 'b', 'c'],
    tokensIn: 41000,
    tokensOut: 1200,
  };
  await act(async () => emit('river-pilot-memory'));
  await flush();
  expect(container.querySelector('.memory-composition')!.textContent).toContain(
    'analyzed 3 conversations (42,200 tokens in analyses), proposed 1',
  );
  // A daemon that files but does not count use (one from before dreaming)
  // is asked nothing it would drop unanswered: no usage request, and the
  // composition line shows the layer without use.
  const usageCalls = () =>
    vi.mocked(backendAct).mock.calls.filter(([a]) => a.action === 'memory' && a.op.op === 'usage')
      .length;
  const usageBefore = usageCalls();
  capabilities = ['memory', 'memory_confirm', 'memory_agent'];
  await render(threads[0]);
  await answer('a');
  type(
    [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
      [...select.options].some((option) => option.value === 'timeline'),
    )!,
    'timeline',
  );
  await flush();
  expect(usageCalls()).toBe(usageBefore);
  const plain = container.querySelector('.memory-composition')!.textContent!;
  expect(plain).toContain('2 directives');
  expect(plain).not.toContain('Used');
  // The daemon loses the capability (a rollback behind the window): the
  // timeline unmounts and no journal request is made.
  const journalCalls = () =>
    vi.mocked(backendAct).mock.calls.filter(([a]) => a.action === 'memory' && a.op.op === 'journal')
      .length;
  const before = journalCalls();
  capabilities = ['memory', 'memory_confirm'];
  await render(threads[0]);
  expect(container.querySelector('.memory-timeline')).toBeNull();
  expect(container.querySelector('.memory-list')).not.toBeNull();
  expect(journalCalls()).toBe(before);
});

it('offers to take back a change the memory agent made, once, and only from a daemon that can', async () => {
  const directive = {
    kind: 'rule' as const,
    class: 'directive' as const,
    scope: 'global',
    status: 'retired' as const,
    author: { who: 'human' as const, thread: 'a', item: 'm1' },
    importance: 10,
    recordedAt: '2026-11-09T00:00:00Z',
    evidence: [],
    revision: 2,
    id: 'd1',
    text: 'Ask before changing settings.',
  };
  const note = {
    ...directive,
    class: 'note' as const,
    status: 'verified' as const,
    author: { who: 'agent' as const, thread: 'agent' },
    recordedAt: '2026-11-11T14:02:00Z',
    revision: 1,
    id: 'n1',
    replaces: 'd1',
    text: 'Ask the user before changing settings.',
  };
  list = { ...list, notes: [directive, note] };
  // The agent's change as the journal has it: a note recorded and the
  // memory it supersedes retired, one batch; the offer rides on its first
  // entry.
  journal = {
    total: 3,
    more: false,
    entries: [
      {
        id: 'e3',
        batch: 'b2',
        at: '2026-11-11T14:02:00Z',
        actor: { kind: 'dreamer', thread: 'agent' },
        op: 'invalidate',
        note: 'd1',
        before: { ...directive, status: 'verified' as const, revision: 1 },
        after: directive,
        reason: 'superseded by n1',
        purged: false,
        revertible: false,
      },
      {
        id: 'e2',
        batch: 'b2',
        at: '2026-11-11T14:02:00Z',
        actor: { kind: 'dreamer', thread: 'agent' },
        op: 'create',
        note: 'n1',
        after: note,
        reason: 'Says who to ask.',
        purged: false,
        revertible: true,
      },
      {
        id: 'e1',
        batch: 'b1',
        at: '2026-11-09T00:00:00Z',
        actor: { kind: 'human', action: 'act-1' },
        op: 'create',
        note: 'd1',
        after: { ...directive, status: 'verified' as const, revision: 1 },
        purged: false,
        revertible: false,
      },
    ],
  };
  // Leaves the timeline and returns to it, so it reads the journal anew.
  const timeline = async () => {
    await render(threads[0]);
    await answer('a');
    const view = () =>
      [...container.querySelectorAll<HTMLSelectElement>('select')].find((select) =>
        [...select.options].some((option) => option.value === 'timeline'),
      )!;
    type(view(), 'scope');
    await flush();
    type(view(), 'timeline');
    await flush();
  };
  const reverts = () =>
    vi.mocked(backendAct).mock.calls.filter(([a]) => a.action === 'memory' && a.op.op === 'revert');
  // A daemon that cannot take a change back is not asked to.
  await timeline();
  expect(container.querySelector('.memory-timeline')!.textContent).toContain('Says who to ask.');
  expect(button('Take back')).toBeUndefined();
  // One that can: the agent's change offers it, the user's own does not,
  // and pressing twice while it is out asks once.
  capabilities = ['memory', 'memory_confirm', 'memory_agent', 'memory_usage', 'memory_autonomy'];
  await timeline();
  const rows = [...container.querySelectorAll('.memory-timeline li')];
  expect(rows[0].textContent).not.toContain('Take back');
  expect(rows[1].textContent).toContain('Take back');
  expect(rows[2].textContent).not.toContain('Take back');
  // The note reads beside the memory it supersedes.
  const compared = [...rows[1].querySelectorAll('pre')].map((pre) => pre.textContent);
  expect(compared).toEqual([
    'Ask before changing settings.',
    'Ask the user before changing settings.',
  ]);
  expect(rows[1].textContent).toContain('· text');
  expect(rows[2].querySelector('pre')).toBeNull();
  // A change of reach alone says so, with no wording to compare.
  journal = {
    ...journal,
    entries: journal.entries.map((entry) =>
      entry.id === 'e2'
        ? { ...entry, after: { ...note, text: directive.text, scope: 'repo:/work/one/.git' } }
        : entry,
    ),
  };
  await timeline();
  const narrowed = [...container.querySelectorAll('.memory-timeline li')][1];
  expect(narrowed.textContent).toContain('scope global → repo:/work/one/.git');
  expect(narrowed.textContent).not.toContain('· text');
  expect(narrowed.querySelector('pre')).toBeNull();
  journal = {
    ...journal,
    entries: journal.entries.map((entry) =>
      entry.id === 'e2' ? { ...entry, after: note } : entry,
    ),
  };
  await timeline();
  let finish!: () => void;
  vi.mocked(backendAct).mockImplementation(async (action) => {
    if (action.action === 'memory' && action.op.op === 'revert') {
      await new Promise<void>((resolve) => {
        finish = resolve;
      });
      return {};
    }
    if (action.action === 'memory' && action.op.op === 'journal') return journal;
    if (action.action === 'memory' && action.op.op === 'usage') return usage;
    if (action.action === 'memory' && action.op.op === 'list') return list;
    return {};
  });
  await act(async () => button('Take back').click());
  expect(button('Taking back…').disabled).toBe(true);
  await act(async () => button('Taking back…').click());
  expect(reverts()).toHaveLength(1);
  expect(reverts()[0][0]).toEqual({ action: 'memory', op: { op: 'revert', entry: 'e2' } });
  await act(async () => finish());
  expect(button('Take back').disabled).toBe(false);
});
