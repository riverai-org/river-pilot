// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Actions, DaemonCapabilities, Files } from '../src/hooks';
import { Inbox } from '../src/Inbox';
import type { Item, NeedsHuman, Thread, Warp } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn(), workflow: vi.fn() }));

const need = (
  id: string,
  kind: NeedsHuman['kind'],
  more: Partial<NeedsHuman> = {},
): NeedsHuman => ({
  id,
  kind,
  dismissed: false,
  version: 'v1',
  threadId: 'owner',
  threadTitle: 'Thread owner',
  title: `Title ${id}`,
  url: 'thread:owner',
  since: '2026-10-20T12:00:00Z',
  ...more,
});
const question: Item = {
  id: 'q-item',
  threadId: 'owner',
  kind: 'question',
  state: 'pending',
  text: 'Which station?',
  request: {
    id: 'q-request',
    question: true,
    questions: [{ id: 'station', question: 'Which station?', options: ['Boston', 'Seattle'] }],
  },
};
const approval: Item = {
  id: 'a-item',
  threadId: 'owner',
  kind: 'approval',
  state: 'pending',
  text: 'npm install',
  request: { id: 'a-request', question: false },
};
const asked = need('asked', 'question', { itemId: question.id });
const wanted = need('wanted', 'approval', { itemId: approval.id });
const todo = need('todo', 'decision', { declaredKind: 'action' });
const choice = need('choice', 'decision');
const gone = need('gone', 'decision', { dismissed: true });
const thread = (id: string, status: Thread['status']) => ({ id, title: id, status }) as Thread;

let container: HTMLDivElement;
let root: Root;
const openThread = vi.fn();
const fail = vi.fn();
const action = vi.fn();
const answer = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.clearAllMocks();
  action.mockResolvedValue({});
  answer.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const render = (
  needs: NeedsHuman[],
  items: Item[] = [question, approval],
  threads: Thread[] = [],
  warps: Warp[] = [],
) =>
  act(async () =>
    root.render(
      <DaemonCapabilities value={['complete_need']}>
        <Actions.Provider value={{ act: action, answer, explain: vi.fn() }}>
          <Inbox
            needs={needs}
            items={items}
            threads={threads}
            warps={warps}
            openThread={openThread}
            fail={fail}
          />
        </Actions.Provider>
      </DaemonCapabilities>,
    ),
  );
const rows = () =>
  [...container.querySelectorAll<HTMLElement>('[role="option"]')].map(
    (row) => row.dataset.inboxRow,
  );
const selected = () =>
  container.querySelector<HTMLElement>('[role="option"][aria-selected="true"]')?.dataset.inboxRow;
const list = () => container.querySelector<HTMLElement>('[role="listbox"]')!;
const press = (key: string) =>
  act(async () => list().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })));
const click = (target: Element | null | undefined) =>
  act(async () => (target as HTMLElement).click());
const detail = () => container.querySelector<HTMLElement>('.inbox-detail');
const segments = () =>
  [...container.querySelectorAll<HTMLElement>('.inbox-filter button')].map(
    (each) => each.dataset.kind ?? 'all',
  );

it('groups what threads declared, waiting first, and leaves checks that only failed out', async () => {
  await render([choice, need('red', 'pr_failed'), todo, wanted, asked, gone]);
  expect(
    [...container.querySelectorAll<HTMLElement>('.inbox-group:not(.inbox-dismissed)')].map(
      (group) =>
        [...group.querySelectorAll<HTMLElement>('[role="option"]')].map(
          (row) => row.dataset.inboxRow,
        ),
    ),
  ).toEqual([['wanted', 'asked'], ['todo'], ['choice']]);
  expect(selected()).toBe('wanted');
});

it('lists each group by priority, keeps ties where first shown and moves a reprioritized row once', async () => {
  const later = need('later', 'decision');
  const soon = need('soon', 'decision', { priority: 'p2' });
  const now = need('now', 'decision', { priority: 'p0' });
  const also = need('also', 'decision', { priority: 'p2' });
  await render([
    later,
    soon,
    wanted,
    now,
    also,
    need('chore', 'decision', { declaredKind: 'action' }),
  ]);
  expect(rows()).toEqual(['wanted', 'chore', 'now', 'soon', 'also', 'later']);
  await press('ArrowDown');
  await press('ArrowDown');
  expect(selected()).toBe('now');
  // Raised to p0, `later` goes after the p0 row already there, and the selection stays.
  const raised = { ...later, priority: 'p0' as const, version: 'v2' };
  await render([also, now, raised, wanted, soon]);
  expect(rows()).toEqual(['wanted', 'now', 'later', 'soon', 'also']);
  expect(selected()).toBe('now');
  await render([soon, wanted, raised, also, now]);
  expect(rows()).toEqual(['wanted', 'now', 'later', 'soon', 'also']);
});

describe('the row the Inbox shows', () => {
  const port = need('port', 'decision', {
    priority: 'p2',
    question: {
      id: 'port-item',
      threadId: 'owner',
      kind: 'question',
      state: 'pending',
      text: 'Which port?',
      request: {
        id: 'port-item',
        question: true,
        blocking: false,
        questions: [{ id: 'port-item', question: 'Which port?', options: ['8080', '9090'] }],
      },
    },
  });
  const other = need('other', 'decision', { priority: 'p3' });
  const first = need('first', 'decision', { priority: 'p1' });
  const urgent = need('urgent', 'decision', { priority: 'p0' });
  const raised = (needs: NeedsHuman[], id: string, priority: NeedsHuman['priority']) =>
    needs.map((each) => (each.id === id ? { ...each, priority, version: `${priority}` } : each));
  const show = async (needs: NeedsHuman[]) => {
    await render(needs);
    return needs;
  };

  // Each case ends with `port` shown, picked or not; then its answer is begun, a board update
  // raises a row above it and a new p0 decision arrives, and it must stay with what was typed.
  it.each([
    { when: 'on first showing, nothing picked', start: [port, other], change: show },
    {
      when: 'after a priority change sorts a row above it',
      start: [port, other],
      change: (held: NeedsHuman[]) => show(raised(held, 'other', 'p1')),
    },
    {
      when: 'after a more urgent row arrives above it',
      start: [port, other],
      change: (held: NeedsHuman[]) => show([urgent, ...held]),
    },
    {
      when: 'as the next row, once the shown row is dismissed and Dismissed unfolds',
      start: [first, port, other],
      change: async (held: NeedsHuman[]) => {
        const now = await show(held.map((each) => ({ ...each, dismissed: each === first })));
        await click(container.querySelector('.inbox-dismissed .section-toggle'));
        return now;
      },
    },
    {
      when: 'as the next row, once the shown row is answered as a more urgent one arrives',
      start: [first, port, other],
      change: (held: NeedsHuman[]) => show([urgent, ...held.filter((each) => each !== first)]),
    },
    {
      when: 'as the next row, once a kind filter hides the shown row',
      start: [wanted, port, other],
      change: async (held: NeedsHuman[]) => {
        await click(container.querySelector('.inbox-filter [data-kind="decision"]'));
        return held;
      },
    },
    {
      when: 'as the row before, once the picked last row leaves',
      start: [port, other],
      change: async (held: NeedsHuman[]) => {
        await press('ArrowDown');
        expect(selected()).toBe('other');
        return show(held.filter((each) => each !== other));
      },
    },
  ])('keeps it by key $when', async ({ start, change }) => {
    const held = await change(await show(start));
    expect(selected()).toBe('port');
    const field = detail()!.querySelector<HTMLTextAreaElement>('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        field,
        'Half an answer',
      );
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    field.focus();
    await show([need('newest', 'decision', { priority: 'p0' }), ...raised(held, 'other', 'p0')]);
    expect(rows().indexOf('port')).toBeGreaterThan(0);
    expect(selected()).toBe('port');
    expect(detail()!.querySelector('textarea')).toBe(field);
    expect(field.value).toBe('Half an answer');
    expect(document.activeElement).toBe(field);
  });
});

it('shows a need without the citation markers it was declared with', async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  await render([
    need('marked', 'decision', {
      title: `Pick a reading ${marker}`,
      declaredKind: 'action',
      body: `1. Read it ${marker}`,
    }),
  ]);
  const row = container.querySelector('[data-inbox-row="marked"]')!;
  expect(row.querySelector('.inbox-row-title')!.textContent).toBe('Pick a reading');
  await click(row);
  expect(detail()!.querySelector('.need-title')!.textContent).toBe('Pick a reading');
  expect(container.textContent).not.toContain('\uE200');
});

it("shows a decision's context and recommendation without citation markers", async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  const item: Item = {
    id: 'marked-item',
    threadId: 'owner',
    kind: 'question',
    state: 'pending',
    text: 'Which port?',
    request: {
      id: 'marked-item',
      question: true,
      blocking: false,
      questions: [{ id: 'marked-item', question: 'Which port?', options: ['8080', '9090'] }],
    },
  };
  await render([
    need('marked', 'decision', {
      title: 'Which port?',
      question: item,
      context: `Both are free ${marker}`,
      recommendation: `9090 ${marker}`,
    }),
  ]);
  await click(container.querySelector('[data-inbox-row="marked"]'));
  expect(detail()!.querySelector('.need-brief')!.textContent).toBe('Both are free');
  expect(container.textContent).not.toContain('\uE200');
});

it('names the warp and thread each row is about', async () => {
  const warps: Warp[] = [
    { id: 'staff', name: 'Staff', color: 0 },
    { id: 'jev', name: 'JEV', color: 1 },
  ];
  const threads = [
    { ...thread('owner', 'idle'), warp: 'staff' },
    { ...thread('captain', 'idle'), title: 'Captain', warp: 'jev' },
  ];
  await render(
    [
      need('own', 'decision'),
      need('relayed', 'decision', { url: 'thread:captain' }),
      need('elsewhere', 'decision', { url: 'thread:not-held' }),
    ],
    [],
    threads,
    warps,
  );
  const named = (id: string) =>
    container.querySelector(`[data-inbox-row="${id}"] .inbox-row-thread`)!.textContent;
  expect(named('own')).toBe('Staff:Thread owner');
  expect(named('relayed')).toBe('JEV:Captain');
  expect(named('elsewhere')).toBe('Staff:Thread owner');
  await render([need('own', 'decision')], [], [thread('owner', 'idle')]);
  expect(named('own')).toBe('Thread owner');
});

it('offers a filter for each kind present, and none when there is one kind', async () => {
  await render([asked, wanted, choice]);
  expect(segments()).toEqual(['all', 'question', 'approval', 'decision']);
  await click(container.querySelector('.inbox-filter [data-kind="decision"]'));
  expect(rows()).toEqual(['choice']);
  expect(selected()).toBe('choice');
  // The filtered kind leaves the list: everything shows again.
  await render([asked, wanted]);
  expect(rows()).toEqual(['asked', 'wanted']);
  await render([asked]);
  expect(segments()).toEqual([]);
});

it('moves through the list with the arrow keys and opens the thread on Enter', async () => {
  await render([asked, wanted, choice]);
  await press('ArrowDown');
  await press('ArrowDown');
  await press('ArrowDown');
  expect(selected()).toBe('choice');
  await press('ArrowUp');
  expect(selected()).toBe('wanted');
  await press('Enter');
  expect(openThread).toHaveBeenCalledWith('owner', approval.id, 'wanted');
  // Enter on a button inside the list is the button's, not the list's.
  openThread.mockClear();
  await render([asked, gone]);
  const toggle = container.querySelector<HTMLElement>('.inbox-dismissed .section-toggle')!;
  await act(async () =>
    toggle.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })),
  );
  expect(openThread).not.toHaveBeenCalled();
});

it('answers the selected question in place, its options chosen by letter from the list', async () => {
  await render([asked, wanted]);
  await press('b');
  const options = [...detail()!.querySelectorAll('.question-option')];
  expect(options.map((option) => option.getAttribute('aria-pressed'))).toEqual(['false', 'true']);
  await click(detail()!.querySelector('.question-card button[type="submit"]'));
  expect(answer).toHaveBeenCalledWith('owner', question.id, {
    station: { selected: ['Seattle'], text: '' },
  });
  expect(openThread).not.toHaveBeenCalled();
});

it('offers pictures for an answer where it knows the question’s thread and the daemon takes them', async () => {
  const shown = (capabilities: string[], threads: Thread[]) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={capabilities}>
          <Inbox
            needs={[asked]}
            items={[question]}
            threads={threads}
            warps={[]}
            openThread={openThread}
            fail={fail}
          />
        </DaemonCapabilities>,
      ),
    );
  const offered = () => !!detail()!.querySelector('.question-card .question-attach');
  await shown(['answer_attachments'], [thread('owner', 'idle')]);
  expect(offered()).toBe(true);
  // Without the thread, the Inbox cannot say which host keeps the picture.
  await shown(['answer_attachments'], []);
  expect(offered()).toBe(false);
  await shown([], [thread('owner', 'idle')]);
  expect(offered()).toBe(false);
});

it('offers pictures for a decision’s answer, which the Inbox lists with its question inside', async () => {
  const decision = need('port', 'decision', {
    title: 'Which port?',
    question: {
      id: 'port-item',
      threadId: 'owner',
      kind: 'question',
      state: 'pending',
      text: 'Which port?',
      request: {
        id: 'port-item',
        question: true,
        blocking: false,
        questions: [{ id: 'port-item', question: 'Which port?', options: ['8080', '9090'] }],
      },
    },
  });
  const shown = (threads: Thread[]) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={['answer_attachments']}>
          <Inbox
            needs={[decision]}
            items={[]}
            threads={threads}
            warps={[]}
            openThread={openThread}
            fail={fail}
          />
        </DaemonCapabilities>,
      ),
    );
  const offered = () => !!detail()!.querySelector('.question-card .question-attach');
  await shown([thread('owner', 'idle')]);
  expect(detail()!.querySelector('.question-card')).not.toBeNull();
  expect(offered()).toBe(true);
  await shown([]);
  expect(offered()).toBe(false);
});

it('allows an approval in place, shows it as sent before the host answers, and recovers', async () => {
  let refuse!: (error: Error) => void;
  action.mockReturnValueOnce(new Promise((_resolve, reject) => (refuse = reject)));
  await render([wanted]);
  const buttons = () => [
    ...detail()!.querySelectorAll<HTMLButtonElement>('.inbox-approval button'),
  ];
  await click(buttons()[0]);
  expect(action).toHaveBeenCalledWith({
    action: 'approve',
    id: 'owner',
    request: 'a-request',
    allow: true,
    answers: {},
  });
  expect(buttons().every((each) => each.disabled)).toBe(true);
  await click(buttons()[1]);
  expect(action).toHaveBeenCalledTimes(1);
  await act(async () => refuse(new Error('refused')));
  expect(fail).toHaveBeenCalledTimes(1);
  expect(buttons().every((each) => !each.disabled)).toBe(true);
  expect(detail()!.textContent).not.toContain('refused');
  await click(buttons()[1]);
  expect(action).toHaveBeenLastCalledWith(expect.objectContaining({ allow: false }));
});

it('offers only the thread for a question or approval whose item this window does not hold', async () => {
  await render([asked, wanted], []);
  expect(detail()!.querySelector('.question-card, .inbox-approval')).toBeNull();
  await click(detail()!.querySelector('.inbox-open'));
  expect(openThread).toHaveBeenCalledWith('owner', question.id, 'asked');
});

it('selects the row that takes the place of one that left', async () => {
  await render([asked, wanted, choice]);
  await press('ArrowDown');
  expect(selected()).toBe('wanted');
  await render([asked, choice]);
  expect(selected()).toBe('choice');
  await render([asked]);
  expect(selected()).toBe('asked');
});

it('marks an action done, dismisses a need and restores a dismissed one from the detail', async () => {
  await render([todo, gone]);
  await click(detail()!.querySelector('.need-done'));
  expect(action).toHaveBeenLastCalledWith(
    expect.objectContaining({ action: 'complete_need', need: 'todo' }),
  );
  await click(detail()!.querySelector('.need-dismiss'));
  expect(action).toHaveBeenLastCalledWith(
    expect.objectContaining({ action: 'dismiss_need', need: 'todo' }),
  );
  expect(rows()).toEqual(['todo']);
  await click(container.querySelector('.inbox-dismissed .section-toggle'));
  await click(container.querySelector('[data-inbox-row="gone"]'));
  await click(detail()!.querySelector('.need-restore'));
  expect(action).toHaveBeenLastCalledWith(
    expect.objectContaining({ action: 'restore_need', need: 'gone' }),
  );
});

it('says nothing is waiting once the list is clear, with how many threads are still working', async () => {
  const empty = () => container.querySelector('.inbox-empty')?.textContent ?? '';
  await render([asked]);
  expect(container.querySelector('.inbox-empty')).toBeNull();
  await render([gone], [], [thread('a', 'running'), thread('b', 'idle')]);
  expect(detail()).toBeNull();
  expect(rows()).toEqual([]);
  const one = empty();
  expect(one).toContain('1');
  await render([], [], [thread('a', 'running'), thread('b', 'running')]);
  expect(empty()).toContain('2');
  expect(empty()).not.toBe(one);
});

it('shows a decision with the context, recommendation, and priority its thread gave', async () => {
  await render([
    need('brief', 'decision', {
      title: 'Which port?',
      context: 'Both are free; **9090** avoids the dev server.',
      recommendation: '9090',
      priority: 'p0',
      question: {
        id: 'port-item',
        threadId: 'owner',
        kind: 'question',
        state: 'pending',
        text: 'Which port?',
        request: {
          id: 'port-item',
          question: true,
          blocking: false,
          questions: [{ id: 'port-item', question: 'Which port?', options: ['8080', '9090'] }],
        },
      },
    }),
    need('bare', 'decision', { title: 'Ship today?' }),
  ]);
  const row = (id: string) => container.querySelector<HTMLElement>(`[data-inbox-row="${id}"]`)!;
  expect(row('brief').querySelector('.inbox-row-context')?.textContent).toContain(
    'avoids the dev server',
  );
  expect(row('brief').querySelector('[data-priority]')?.textContent).toBe('P0');
  // A decision from a thread that gave neither shows neither.
  expect(row('bare').querySelector('.inbox-row-context, [data-priority]')).toBeNull();
  await click(row('brief'));
  expect(detail()?.querySelector('.need-brief strong')?.textContent).toBe('9090');
  expect(detail()?.querySelector('.need-recommendation')?.textContent).toContain('9090');
  expect(
    [...detail()!.querySelectorAll('.question-option')].map((option) =>
      option.hasAttribute('data-recommended'),
    ),
  ).toEqual([false, true]);
});

it('tags all recommended options on a multiple=true decision card in Needs you', async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  const options = ['Note A', 'Note B', 'Note C'];
  await render([
    need('multi', 'decision', {
      title: 'File owner notes?',
      context: 'File all three owner notes.',
      recommendation: `Note A ${marker}`,
      recommendations: options.map((option) => `${option} ${marker}`),
      question: {
        id: 'multi-item',
        threadId: 'owner',
        kind: 'question',
        state: 'pending',
        text: 'File owner notes?',
        request: {
          id: 'multi-item',
          question: true,
          blocking: false,
          questions: [{ id: 'multi-item', question: 'File owner notes?', options, multiple: true }],
        },
      },
    }),
  ]);
  await click(container.querySelector('[data-inbox-row="multi"]'));
  expect(detail()?.querySelector('.need-recommendation')?.textContent).toBe(
    'Recommended: Note A, Note B, Note C',
  );
  expect(container.textContent).not.toContain('\uE200');
  const buttons = [...detail()!.querySelectorAll('.question-option')];
  expect(buttons).toHaveLength(3);
  expect(buttons.map((button) => button.hasAttribute('data-recommended'))).toEqual([
    true,
    true,
    true,
  ]);
  expect(
    buttons.map((button) => button.querySelector('.question-option-recommended')?.textContent),
  ).toEqual(['Recommended', 'Recommended', 'Recommended']);
});

it('resolves relative and remote-host images on decision cards using the declaring thread workspace and host', async () => {
  const readImage = vi.fn().mockResolvedValue({
    url: 'data:image/png;base64,iVBORw0KGgo=',
    path: '/remote/repo/out/chart.png',
  });
  const remoteThread = {
    id: 'remote-owner',
    title: 'Remote thread',
    status: 'idle',
    cwd: '/remote/repo',
    host: 'vm-remote',
  } as Thread;
  const decision = need('img-decision', 'decision', {
    threadId: 'remote-owner',
    ownerHost: 'vm-remote',
    title: 'Approve chart?',
    context: 'Check the plot:\n![Chart](out/chart.png)',
    question: {
      id: 'img-item',
      threadId: 'remote-owner',
      kind: 'question',
      state: 'pending',
      text: 'Approve chart?',
      request: {
        id: 'img-item',
        question: true,
        blocking: false,
        questions: [{ id: 'img-item', question: 'Approve chart?', options: ['Yes', 'No'] }],
      },
    },
  });
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: false, readImage }}>
        <Actions.Provider value={{ act: action, answer, explain: vi.fn() }}>
          <Inbox
            needs={[decision]}
            items={[]}
            threads={[remoteThread]}
            warps={[]}
            openThread={openThread}
            fail={fail}
          />
        </Actions.Provider>
      </Files.Provider>,
    ),
  );
  expect(readImage).toHaveBeenCalledWith('out/chart.png', '/remote/repo', 'vm-remote');
  expect(detail()?.querySelector<HTMLImageElement>('.need-brief img')?.src).toBe(
    'data:image/png;base64,iVBORw0KGgo=',
  );
});
