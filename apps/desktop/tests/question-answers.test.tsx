// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { setComposeHosts } from '../src/composerDrafts';
import { answerSnapshot, followOutbox, forgetDeliveredAnswers } from '../src/outbox';
import { DecisionBriefs } from '../src/hooks';
import { setReportOverComposer } from '../src/reportPlacement';
import { ThreadChat } from '../src/ThreadChat';
import { OPEN_WORKSPACE_DOCUMENT } from '../src/workspace';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Answer, type Item, type NeedsHuman, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/Markdown', () => ({
  // A press opens the text as a path, where the real Markdown opens a linked file.
  Markdown: ({ text, openDocument }: { text: string; openDocument?(path: string): void }) => (
    <p onClick={() => openDocument?.(text)}>{text}</p>
  ),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
const compose = vi.hoisted(() => ({
  publish: undefined as undefined | ((payload: unknown) => void),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    if (event === 'river-pilot-compose') compose.publish = (payload) => handler({ payload });
    return () => {};
  }),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  forgetDeliveredAnswers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const thread: Thread = {
  id: 'coordinator',
  title: 'Chief of Staff',
  cwd: '/tmp',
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
  status: 'running',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};

function decision(id: string, question: string, seq: number): Item {
  return {
    id,
    threadId: thread.id,
    kind: 'question',
    text: question,
    state: 'pending',
    seq,
    request: {
      id,
      question: true,
      blocking: false,
      questions: [{ id, question, options: ['Yes', 'No'] }],
    },
  };
}

const decisions = [
  decision('q1', 'Arm auto-merge?', 2),
  decision('q2', 'Adopt the review convergence rule?', 3),
  decision('q3', 'Approve the staff structure plan?', 4),
];

function resolved(item: Item, answer: Answer, doneAt?: string): Item {
  return {
    ...item,
    state: 'resolved',
    doneAt,
    request: {
      ...item.request!,
      questions: item.request!.questions!.map((question) => ({ ...question, answer })),
    },
  };
}

async function render(
  briefs: ReadonlyMap<string, NeedsHuman> = new Map(),
  shown = thread,
  fetchPage = async (threadId: string): Promise<TranscriptPage> => ({
    threadId,
    items: [
      { id: 'reply-0', threadId, kind: 'assistant', state: 'complete', text: 'Working.', seq: 1 },
    ],
    before: null,
  }),
) {
  const transcripts = createTranscriptCache(fetchPage);
  await act(async () =>
    root.render(
      <DecisionBriefs value={briefs}>
        <ThreadChat
          thread={shown}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => shown)}
          fail={fail}
          fork={vi.fn(async () => {})}
          config={defaultConfig}
          openPalette={vi.fn()}
        />
      </DecisionBriefs>,
    ),
  );
  return transcripts;
}

/** The open decisions the dock lists, unfolding it to read them. */
async function docked() {
  const heading = container.querySelector<HTMLElement>('.decision-dock .dock-heading');
  if (heading?.getAttribute('aria-expanded') === 'false') await act(async () => heading.click());
  return [...container.querySelectorAll<HTMLElement>('.decision-dock [data-decision]')];
}

/** The form of the open decision `id`, opening its row in the dock. */
async function decisionCard(id: string) {
  const row = (await docked()).find((each) => each.dataset.decision === id)!;
  if (!row.hasAttribute('data-open'))
    await act(async () => row.querySelector<HTMLElement>('.dock-question')!.click());
  return row.querySelector<HTMLElement>('.question-card')!;
}

const dockedIds = async () => (await docked()).map((row) => row.dataset.decision);

/** The answer to `question`, where it was sent in the transcript. */
const answerRow = (question: string) =>
  container.querySelector<HTMLElement>(`.messages [data-item-id="answer-${question}"]`);

/** Every element whose own text names a question sits inside a card. */
function expectNoLooseQuestionText() {
  for (const { text } of decisions) {
    for (const element of container.querySelectorAll('p')) {
      if (element.textContent === text)
        expect(
          element.closest('.question-card, .question-answered, .answer-chip, .dock-row'),
        ).not.toBeNull();
    }
  }
}

/** The answer the transcript shows for `question`. */
const answeredRow = (question: string) => answerRow(question)?.querySelector('.answer-value');

async function answerDecision(id: string, choice: string, note: string) {
  await answerIn(await decisionCard(id), choice, note);
}

async function answerIn(card: HTMLElement, choice: string, note: string) {
  const option = [...card.querySelectorAll<HTMLButtonElement>('.question-option')].find((button) =>
    button.textContent?.includes(choice),
  )!;
  await act(async () => option.click());
  const input = card.querySelector('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, note);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => card.querySelector<HTMLButtonElement>('button[type="submit"]')!.click());
}

it('answers three decisions out of order on a busy thread, each becoming its answer at the foot at once', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const stored: unknown[] = [];
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'compose_answer') return null;
    const { answer } = args as { answer: Record<string, unknown> };
    stored.push({ ...answer, host: 'local', createdAt: `2026-11-07T22:00:0${stored.length}Z` });
    compose.publish!({ kind: 'outbox', pending: [], answers: [...stored] });
    return null;
  });
  const transcripts = await render();
  await act(async () => {
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[0] });
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[1] });
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[2] });
  });
  expect(await dockedIds()).toEqual(decisions.map((item) => item.id));
  expect(container.querySelector('.messages .message.question')).toBeNull();
  // A decision does not pause the thread, so none of them takes the box over the composer.
  expect(container.querySelector('.question-panel')).toBeNull();

  const answered: string[] = [];
  for (const [index, choice] of [
    [2, 'Yes'],
    [0, 'No'],
    [1, 'Yes'],
  ] as const) {
    await answerDecision(decisions[index].id, choice, `Note ${index}`);
    answered.push(decisions[index].id);
    expect(invoke).toHaveBeenLastCalledWith('compose_answer', {
      answer: expect.objectContaining({
        threadId: thread.id,
        question: decisions[index].id,
        answers: { [decisions[index].id]: { selected: [choice], text: `Note ${index}` } },
      }),
    });
    expect(await dockedIds()).toEqual(
      decisions.filter((item) => !answered.includes(item.id)).map((item) => item.id),
    );
    expect(answeredRow(decisions[index].id)?.textContent).toBe(`${choice} · Note ${index}`);
    expect(container.querySelector('.message-queue')).toBeNull();
    expectNoLooseQuestionText();
  }
  expect(fail).not.toHaveBeenCalled();
  const rows = decisions.map((item) => answerRow(item.id));
  expect(rows.every(Boolean)).toBe(true);

  await act(async () => {
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(decisions[2], { selected: ['Yes'], text: 'Note 2' }, '2026-11-07T22:01:00Z'),
    });
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(decisions[0], { selected: ['No'], text: 'Note 0' }, '2026-11-07T22:01:01Z'),
    });
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(decisions[1], { selected: ['Yes'], text: 'Note 1' }, '2026-11-07T22:01:02Z'),
    });
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: {
        id: 'reply-1',
        threadId: thread.id,
        kind: 'assistant',
        state: 'complete',
        text: 'No change.',
        seq: 5,
      },
    });
  });
  expect(await docked()).toEqual([]);
  expect(
    [...container.querySelectorAll('.messages .answer-value')].map((value) => value.textContent),
  ).toEqual(['Yes · Note 2', 'No · Note 0', 'Yes · Note 1']);
  expect(decisions.map((item) => answerRow(item.id))).toEqual(rows);
  expectNoLooseQuestionText();
  vi.mocked(invoke).mockImplementation(async () => null);
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
});

const rawPrompt = 'User, via Needs you\n\nAnswers to your questions (ID q2):\n\n[{"id":"q2"}]';

/** No node shows the model's text for an answer. */
function expectNoRawPrompt() {
  expect(container.textContent).not.toContain('Answers to your questions');
  expect(container.textContent).not.toContain('"id"');
}

it('renders a delivered answer from its own message when its question is not loaded', async () => {
  const transcripts = await render();
  const question = resolved(decisions[1], { selected: ['Yes'], text: 'Only on late rounds' });
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: {
        id: 'answer-q2',
        threadId: thread.id,
        kind: 'user',
        state: 'complete',
        seq: 9,
        answerTo: 'q2',
        text: rawPrompt,
        message: {
          type: 'answer',
          question: 'q2',
          questions: question.request!.questions!,
          via: 'needs_you',
        },
      },
    }),
  );
  const chip = container.querySelector('.answer-chip')!;
  expect(chip.querySelector('.answer-question')?.textContent).toBe(decisions[1].text);
  expect(chip.querySelector('.answer-value')?.textContent).toBe('Yes · Only on late rounds');
  expectNoRawPrompt();
});

it("never shows an answer item's model text, even from a host that predates messages", async () => {
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: {
        id: 'answer-q2',
        threadId: thread.id,
        kind: 'user',
        state: 'complete',
        seq: 9,
        answerTo: 'q2',
        text: rawPrompt,
      },
    }),
  );
  expect(container.querySelector('.question-reference')).not.toBeNull();
  expectNoRawPrompt();
});

it("renders an earlier host's answer from the copy of its questions on the item", async () => {
  const transcripts = await render();
  const question = resolved(decisions[1], { selected: ['No'], text: 'Not yet' });
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: {
        id: 'answer-q2',
        threadId: thread.id,
        kind: 'user',
        state: 'complete',
        seq: 9,
        answerTo: 'q2',
        text: rawPrompt,
        request: question.request,
      },
    }),
  );
  expect(container.querySelector('.answer-value')?.textContent).toBe('No · Not yet');
  expectNoRawPrompt();
});

it('shows an answer on the frame of Submit, while it is delivered, and after a restart reloads it', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[1] }),
  );
  let save!: () => void;
  vi.mocked(invoke).mockImplementationOnce(
    () => new Promise((resolve) => (save = () => resolve(null))),
  );
  await answerDecision(decisions[1].id, 'Yes', 'Optimistic');
  expect(await docked()).toHaveLength(0);
  expect(answeredRow(decisions[1].id)?.textContent).toBe('Yes · Optimistic');
  expectNoRawPrompt();
  const held = {
    id: 'held',
    host: 'local',
    threadId: thread.id,
    question: decisions[1].id,
    answers: { [decisions[1].id]: { selected: ['Yes'], text: 'Optimistic' } },
    createdAt: '2026-11-03T05:00:00Z',
  };
  await act(async () => {
    compose.publish!({ kind: 'outbox', pending: [], answers: [held] });
    save();
  });
  expect(await docked()).toHaveLength(0);
  expect(answeredRow(decisions[1].id)?.textContent).toBe('Yes · Optimistic');
  await act(async () => root.unmount());
  root = createRoot(container);
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [held] }));
  const reloaded = await render();
  await act(async () => reloaded.apply({ kind: 'item', threadId: thread.id, item: decisions[1] }));
  expect(await docked()).toHaveLength(0);
  expect(answeredRow(decisions[1].id)?.textContent).toBe('Yes · Optimistic');
  expectNoRawPrompt();
});

it('keeps a delivered answer out of the box until the host resolves its question', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[2] }),
  );
  await answerDecision(decisions[2].id, 'No', 'Later');
  const stored = {
    id: 'delivered',
    host: 'local',
    threadId: thread.id,
    question: decisions[2].id,
    answers: { [decisions[2].id]: { selected: ['No'], text: 'Later' } },
    createdAt: '2026-11-07T22:40:00Z',
  };
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [stored] }));
  const row = answerRow(decisions[2].id);
  expect(row).not.toBeNull();
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
  expect(await docked()).toHaveLength(0);
  expect(answerRow(decisions[2].id)).toBe(row);
  expect(answeredRow(decisions[2].id)?.textContent).toBe('No · Later');
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(decisions[2], { selected: ['No'], text: 'Later' }),
    }),
  );
  expect(await docked()).toHaveLength(0);
  expect(answerRow(decisions[2].id)).toBe(row);
});

it('keeps the answer row in place when the host resolves its question and the thread reads the answer', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  const question = decisions[0];
  const answer = { selected: ['Yes'], text: 'Ship it' };
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: question }));
  await answerDecision(question.id, 'Yes', 'Ship it');
  const stored = {
    id: 'read',
    host: 'local',
    threadId: thread.id,
    question: question.id,
    answers: { [question.id]: answer },
    createdAt: '2026-11-07T23:10:00Z',
  };
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [stored] }));
  const row = answerRow(question.id)!;
  expect(row.querySelector('.answer-value')?.textContent).toBe('Yes · Ship it');
  const done = resolved(question, answer);
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: done }));
  expect(answerRow(question.id)).toBe(row);
  expect(row.querySelector('.answer-value')?.textContent).toBe('Yes · Ship it');
  expect(row.querySelector('.fork-message')).toBeNull();
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: {
        id: `answer-${question.id}`,
        threadId: thread.id,
        kind: 'user',
        state: 'complete',
        seq: 9,
        answerTo: question.id,
        text: rawPrompt,
        message: {
          type: 'answer',
          question: question.id,
          questions: done.request!.questions!,
          via: 'needs_you',
        },
      },
    }),
  );
  expect(answerRow(question.id)).toBe(row);
  expect(row.querySelector('.answer-value')?.textContent).toBe('Yes · Ship it');
  expect(container.querySelector(`#message-${question.id}`)).toBeNull();
  expect(container.querySelector('.messages')!.textContent!.split('Ship it')).toHaveLength(2);
  expect(row.querySelector('.fork-message')).not.toBeNull();
  expectNoRawPrompt();
});

it('forgets a delivered answer whose question resolved before the outbox let it go', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  const question = decisions[1];
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: question }));
  await answerDecision(question.id, 'No', 'Hold');
  const stored = {
    id: 'resolved-first',
    host: 'local',
    threadId: thread.id,
    question: question.id,
    answers: { [question.id]: { selected: ['No'], text: 'Hold' } },
    createdAt: '2026-11-07T23:20:00Z',
  };
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [stored] }));
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(question, { selected: ['No'], text: 'Hold' }),
    }),
  );
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
  expect(answerSnapshot(thread.id, question.id)).toBeUndefined();
});

it('labels notices by kind instead of showing their model text', async () => {
  const transcripts = await render();
  const notice = (id: string, seq: number, message: Item['message']): Item => ({
    id,
    threadId: thread.id,
    kind: 'user',
    state: 'complete',
    seq,
    scheduled: true,
    text: 'Tick: no event woke you for 60 minutes. Read your scratchpad, check what you are waiting on, act, update the scratchpad, end your turn.',
    message,
  });
  await act(async () => {
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: notice('tick', 10, { type: 'notice', notice: { kind: 'tick', minutes: 60 } }),
    });
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: notice('reminder', 11, {
        type: 'notice',
        notice: { kind: 'reminder', text: 'Check CI' },
      }),
    });
  });
  // Notices fold with the turn's work; the span opens to show them.
  const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  expect(span.dataset.scrollItems).toBe('tick reminder');
  await act(async () => {
    span.open = true;
    span.dispatchEvent(new Event('toggle'));
  });
  const text = container.querySelector('.messages')!.textContent;
  expect(text).toContain('Tick · no event woke this thread for 60 min');
  expect(text).toContain('Reminder: Check CI');
  expect(text).not.toContain('Read your scratchpad');
});

it('keeps a refused answer and brings the form back with the reason and the answer', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  expect(listen).toHaveBeenCalled();
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[0] }),
  );
  await answerDecision(decisions[0].id, 'Yes', 'Arm it');
  const stored = {
    id: 'refused-answer',
    host: 'local',
    threadId: thread.id,
    question: decisions[0].id,
    answers: { [decisions[0].id]: { selected: ['Yes'], text: 'Arm it' } },
    createdAt: '2026-11-03T04:00:00Z',
  };
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [stored] }));
  expect(await docked()).toHaveLength(0);
  expect(answeredRow(decisions[0].id)?.textContent).toBe('Yes · Arm it');
  await act(async () =>
    compose.publish!({
      kind: 'outbox',
      pending: [],
      answers: [{ ...stored, failed: 'This question is no longer pending' }],
    }),
  );
  expect(answerRow(decisions[0].id)).toBeNull();
  const card = await decisionCard(decisions[0].id);
  expect(card.querySelector('.question-refused')?.textContent).toBe(
    'Not answered: This question is no longer pending',
  );
  expect(card.querySelector('textarea')?.value).toBe('Arm it');
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
  expect((await decisionCard(decisions[0].id)).querySelector('form')).not.toBeNull();
  await act(async () =>
    compose.publish!({
      kind: 'outbox',
      pending: [],
      answers: [{ ...stored, failed: 'This question is no longer pending' }],
    }),
  );
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(decisions[0], { selected: [], text: '', skipped: true }),
    }),
  );
  expect(invoke).toHaveBeenCalledWith('compose_dismiss_answer', { id: 'refused-answer' });
});

it('keeps the form after a refusal that arrives before the save returns, and after its dismissal', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[1] }),
  );
  vi.mocked(invoke).mockImplementationOnce(async (_command, args) => {
    const { answer } = args as {
      answer: { id: string; threadId: string; question: string; answers: Record<string, Answer> };
    };
    compose.publish!({
      kind: 'outbox',
      pending: [],
      answers: [
        { ...answer, host: 'local', createdAt: '2026-11-03T05:00:00Z', failed: 'Refused early' },
      ],
    });
    return null;
  });
  await answerDecision(decisions[1].id, 'No', 'Not yet');
  expect(
    (await decisionCard(decisions[1].id)).querySelector('.question-refused')?.textContent,
  ).toBe('Not answered: Refused early');
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
  expect((await decisionCard(decisions[1].id)).querySelector('form')).not.toBeNull();
  expect(answerRow(decisions[1].id)).toBeNull();
});

it('ignores an answer held for a host this window does not show', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render();
  await act(async () =>
    transcripts.apply({ kind: 'item', threadId: thread.id, item: decisions[2] }),
  );
  await act(async () =>
    compose.publish!({
      kind: 'outbox',
      pending: [],
      answers: [
        {
          id: 'elsewhere',
          host: '6f1c2a3e-0000-4000-8000-000000000001',
          threadId: thread.id,
          question: decisions[2].id,
          answers: { [decisions[2].id]: { selected: ['Yes'], text: '' } },
          createdAt: '2026-11-03T05:00:00Z',
        },
      ],
    }),
  );
  expect((await decisionCard(decisions[2].id)).querySelector('form')).not.toBeNull();
  expect(answerRow(decisions[2].id)).toBeNull();
});

it('shows a decision in the dock with what its thread said about it', async () => {
  setComposeHosts(['local']);
  const [first, second] = decisions;
  const need: NeedsHuman = {
    id: `decision:${thread.id}:${first.text}`,
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: first.id,
    title: first.text,
    url: `thread:${thread.id}`,
    threadId: thread.id,
    threadTitle: thread.title,
    since: '2026-11-21T08:00:00Z',
    itemId: first.id,
    question: first,
    context: 'The checks are **green** on every platform.',
    recommendation: 'Yes',
    priority: 'p0',
  };
  const transcripts = await render(new Map([[first.id, need]]));
  await act(async () => {
    transcripts.apply({ kind: 'item', threadId: thread.id, item: first });
    transcripts.apply({ kind: 'item', threadId: thread.id, item: second });
  });
  const briefed = await decisionCard(first.id);
  expect(briefed.closest('[data-decision]')!.querySelector('[data-priority]')?.textContent).toBe(
    'P0',
  );
  expect(briefed.closest('[data-decision]')!.querySelector('.dock-context')?.textContent).toContain(
    'on every platform',
  );
  expect(
    [...briefed.querySelectorAll('.question-option')].map(
      (option) => !!option.querySelector('.question-option-recommended'),
    ),
  ).toEqual([true, false]);
  // A decision whose thread said nothing more is the question alone.
  const bare = await decisionCard(second.id);
  expect(bare.closest('[data-decision]')!.querySelector('.dock-context')).toBeNull();
  expect(bare.querySelector('.question-option-recommended')).toBeNull();
  expect(bare.querySelectorAll('.question-option')).toHaveLength(2);
});

it('opens a decision in the dock even where its card was folded elsewhere', async () => {
  setComposeHosts(['local']);
  const [first] = decisions;
  localStorage.setItem(`river-pilot:question:${thread.id}:${first.id}:collapsed`, 'true');
  const transcripts = await render();
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: first }));
  expect((await decisionCard(first.id)).querySelector('form')).not.toBeNull();
});

it("opens a file the decision's context links, as the transcript opens one", async () => {
  setComposeHosts(['local']);
  const [first] = decisions;
  const need: NeedsHuman = {
    id: `decision:${thread.id}:${first.text}`,
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: first.id,
    title: first.text,
    url: `thread:${thread.id}`,
    threadId: thread.id,
    threadTitle: thread.title,
    since: '2026-11-21T08:00:00Z',
    itemId: first.id,
    question: first,
    context: 'docs/notes.md',
  };
  const opened: unknown[] = [];
  const listener = (event: Event) => opened.push((event as CustomEvent).detail);
  window.addEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  try {
    const transcripts = await render(new Map([[first.id, need]]));
    await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: first }));
    const context = (await decisionCard(first.id))
      .closest('[data-decision]')!
      .querySelector<HTMLElement>('.dock-context p')!;
    await act(async () => context.click());
    expect(opened).toContainEqual(
      expect.objectContaining({ document: 'docs/notes.md', threadId: thread.id }),
    );
  } finally {
    window.removeEventListener(OPEN_WORKSPACE_DOCUMENT, listener);
  }
});

it('keeps the latest report of the thread that acts for the user over the message box until the user replies or closes it', async () => {
  setReportOverComposer(true);
  const transcripts = await render(new Map(), { ...thread, delegate: true });
  const add = (item: Omit<Item, 'threadId' | 'state'>) =>
    act(async () =>
      transcripts.apply({
        kind: 'item',
        threadId: thread.id,
        item: { threadId: thread.id, state: 'complete', ...item },
      }),
    );
  const report = () => container.querySelector('.report-card .report-card-body')?.textContent;
  // Work in progress is no report.
  expect(container.querySelector('.report-card')).toBeNull();

  await add({ id: 'answer-1', kind: 'assistant', text: 'The gate is green.', seq: 2, reply: true });
  expect(report()).toBe('The gate is green.');
  expect(container.querySelector('#message-answer-1')?.textContent).toContain('The gate is green.');
  await add({
    id: 'report-1',
    kind: 'assistant',
    text: 'PR 42 is ready.',
    seq: 3,
    notification: true,
  });
  expect(report()).toBe('PR 42 is ready.');

  await act(async () =>
    container.querySelector<HTMLButtonElement>('.report-card [aria-label="Close report"]')!.click(),
  );
  expect(container.querySelector('.report-card')).toBeNull();
  await add({ id: 'report-2', kind: 'assistant', text: 'Merged.', seq: 4, notification: true });
  expect(report()).toBe('Merged.');

  await add({ id: 'user-1', kind: 'user', text: 'Thanks', seq: 5 });
  expect(container.querySelector('.report-card')).toBeNull();

  await add({ id: 'report-3', kind: 'assistant', text: 'Next up.', seq: 6, notification: true });
  expect(report()).toBe('Next up.');
  await act(async () => setReportOverComposer(false));
  expect(container.querySelector('.report-card')).toBeNull();
  expect(fail).not.toHaveBeenCalled();
});

it('loads back to the latest report when it is older than the loaded page', async () => {
  setReportOverComposer(true);
  const work = (seq: number): Item => ({
    id: `work-${seq}`,
    threadId: thread.id,
    kind: 'assistant',
    state: 'complete',
    text: `Step ${seq}.`,
    seq,
  });
  const pages = vi.fn(async (threadId: string, before?: number): Promise<TranscriptPage> =>
    before === undefined
      ? { threadId, items: [work(10), work(11)], before: 10, latestReplyId: 'report-old' }
      : {
          threadId,
          items: [
            {
              id: 'report-old',
              threadId,
              kind: 'assistant',
              state: 'complete',
              text: 'PR 42 merged.',
              seq: 5,
              notification: true,
            },
            work(6),
          ],
          before: null,
        },
  );
  await render(new Map(), { ...thread, delegate: true }, pages);
  await act(async () => {});
  expect(pages).toHaveBeenCalledWith(thread.id, 10);
  expect(container.querySelector('.report-card .report-card-body')?.textContent).toBe(
    'PR 42 merged.',
  );
  expect(fail).not.toHaveBeenCalled();
});

it('shows an answer sent from the dock at the foot of the chat from the host’s acceptance on, as the row the thread’s reading writes', async () => {
  const shown = { ...thread, delegate: true };
  const transcripts = await render(new Map(), shown);
  const apply = (item: Item) =>
    act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item }));
  const asked = decision('q1', 'Arm auto-merge?', 2);
  await apply(asked);
  await apply({
    id: 'later',
    threadId: thread.id,
    kind: 'assistant',
    state: 'complete',
    text: 'Still working.',
    seq: 3,
  });
  expect(container.querySelector('.decision-dock')).not.toBeNull();
  expect(container.querySelector('.messages [data-item-id="answer-q1"]')).toBeNull();

  await apply(resolved(asked, { selected: ['Yes'], text: '' }));
  expect(container.querySelector('.decision-dock')).toBeNull();
  expect(container.querySelector('.messages .message.question')).toBeNull();
  const card = container.querySelector('.messages [data-item-id="answer-q1"]')!;
  expect(card.querySelector('.answer-chip .answer-value')?.textContent).toBe('Yes');
  const messages = () => [...container.querySelectorAll('.messages .message')];
  expect(messages().at(-1)).toBe(card);

  await apply({
    id: 'answer-q1',
    threadId: thread.id,
    kind: 'user',
    state: 'complete',
    text: '',
    seq: 4,
    answerTo: 'q1',
    message: {
      type: 'answer',
      question: 'q1',
      questions: resolved(asked, { selected: ['Yes'], text: '' }).request!.questions!,
      via: 'question',
    },
  });
  expect(container.querySelector('.messages [data-item-id="answer-q1"]')).toBe(card);
  expect(messages().at(-1)).toBe(card);
  expect(fail).not.toHaveBeenCalled();
});

it('forgets a delivered answer for a decision the dock held, whose card is not drawn', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render(new Map(), { ...thread, delegate: true });
  const question = decisions[1];
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: question }));
  const stored = {
    id: 'docked-first',
    host: 'local',
    threadId: thread.id,
    question: question.id,
    answers: { [question.id]: { selected: ['No'], text: 'Hold' } },
    createdAt: '2026-11-07T23:20:00Z',
  };
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [stored] }));
  expect(
    container.querySelector(`.messages [data-item-id="answer-${question.id}"]`),
  ).not.toBeNull();
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(question, { selected: ['No'], text: 'Hold' }),
    }),
  );
  await act(async () => compose.publish!({ kind: 'outbox', pending: [], answers: [] }));
  expect(answerSnapshot(thread.id, question.id)).toBeUndefined();
  expect(
    container.querySelector(`.messages [data-item-id="answer-${question.id}"]`),
  ).not.toBeNull();
});

it('shows an unread dock answer, and restores a reading position on it, when its question is before the loaded page', async () => {
  const asked = resolved(decision('q1', 'Arm auto-merge?', 20), { selected: ['Yes'], text: '' });
  const pages = vi.fn(async (threadId: string): Promise<TranscriptPage> => ({
    threadId,
    items: [
      { id: 'later', threadId, kind: 'assistant', state: 'complete', text: 'Working.', seq: 121 },
    ],
    // The host sends the question of an unread answer with the latest page, however old it is.
    related: [asked],
    before: 121,
  }));
  await render(
    new Map(),
    { ...thread, delegate: true, scrollAnchor: { id: 'q1', offset: 0 } },
    pages,
  );
  await act(async () => {});
  const card = container.querySelector<HTMLElement>('.messages [data-item-id="answer-q1"]')!;
  expect(card.dataset.anchorId).toBe('q1');
  expect(card.dataset.answerIds).toBe('q1');
  expect(pages).toHaveBeenCalledTimes(1);
  expect(fail).not.toHaveBeenCalled();
});

it('drops an answer the host refused for a decision the dock held, once the decision is resolved', async () => {
  setComposeHosts(['local']);
  await followOutbox();
  const transcripts = await render(new Map(), { ...thread, delegate: true });
  const question = decisions[0];
  await act(async () => transcripts.apply({ kind: 'item', threadId: thread.id, item: question }));
  await act(async () =>
    compose.publish!({
      kind: 'outbox',
      pending: [],
      answers: [
        {
          id: 'refused-docked',
          host: 'local',
          threadId: thread.id,
          question: question.id,
          answers: { [question.id]: { selected: ['Yes'], text: '' } },
          createdAt: '2026-11-07T23:20:00Z',
          failed: 'This question is no longer pending',
        },
      ],
    }),
  );
  expect(invoke).not.toHaveBeenCalledWith('compose_dismiss_answer', { id: 'refused-docked' });
  await act(async () =>
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: resolved(question, { selected: ['No'], text: '' }),
    }),
  );
  expect(invoke).toHaveBeenCalledWith('compose_dismiss_answer', { id: 'refused-docked' });
});
