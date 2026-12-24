// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { QuestionCard } from '../src/QuestionCard';
import { Actions, localActions, type ThreadActions } from '../src/hooks';
import { answerNote, questionCopyText, userMessageText } from '../src/userMessage';
import { buildDecisionSyncEntries } from '../src/briefDecisions';
import type { NeedsHuman } from '../src/types';
import type { Item } from '../src/types';

const { invoked, refusedEarly } = vi.hoisted(() => ({
  invoked: vi.fn(),
  /** Answers the host refused before their save returned. */
  refusedEarly: new Set<string>(),
}));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  answerRefused: (id: string) => refusedEarly.has(id),
}));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('../src/Markdown', () => ({ Markdown: ({ text }: { text: string }) => <p>{text}</p> }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (command: string, args: unknown) => invoked(command, args),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const answer = vi.fn<ThreadActions['answer']>(async () => null);
const actions: ThreadActions = { ...localActions, answer };

/** A synthetic form: single choice, multiple choice, and free text with a recommendation. */
const form = (): Item => ({
  id: 'form',
  threadId: 'thread',
  kind: 'question',
  state: 'pending',
  text: 'Plan the team offsite',
  request: {
    id: 'form',
    question: true,
    blocking: false,
    form: { title: 'Plan the team offsite' },
    questions: [
      {
        id: 'venue',
        question: 'Which venue?',
        options: ['Lakeside lodge', 'City hotel'],
        recommendations: ['Lakeside lodge'],
      },
      {
        id: 'activities',
        question: 'Which activities?',
        options: ['Hiking', 'Cooking class', 'Board games'],
        multiple: true,
      },
      { id: 'diet', question: 'Any dietary needs?', recommendation: 'None known' },
    ],
  },
});

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  answer.mockClear();
  invoked.mockReset().mockResolvedValue(null);
  fail.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function show(item: Item, with_: ThreadActions = actions) {
  await act(async () =>
    root.render(
      <Actions value={with_}>
        <QuestionCard item={item} fail={fail} />
      </Actions>,
    ),
  );
}
async function type(input: HTMLTextAreaElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      value,
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function click(element: Element) {
  await act(async () => {
    element.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
}
const option = (label: string) =>
  [...container.querySelectorAll('.question-option')].find((button) =>
    button.textContent?.includes(label),
  )!;
const fields = () => [...container.querySelectorAll('fieldset')];
const note = () => container.querySelector<HTMLTextAreaElement>('.question-note textarea');
const sendButton = () => container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
const ignore = () => container.querySelector<HTMLButtonElement>('.question-skip-all')!;

async function fill() {
  await click(option('Lakeside lodge'));
  await click(option('Hiking'));
  await click(option('Board games'));
  await type(fields()[2].querySelector('textarea')!, 'One vegetarian');
}

it('shows a form as one card: its title, every question, and one note for all of them', async () => {
  await show(form());
  expect(container.querySelector('.question-heading')?.textContent).toContain(
    'Plan the team offsite · 3 questions',
  );
  expect(fields()).toHaveLength(3);
  // Each question can be skipped on its own.
  expect(container.querySelectorAll('.question-skip')).toHaveLength(3);
  // A question's recommendation shows on its choice, or as a line for free text.
  expect(option('Lakeside lodge').getAttribute('data-recommended')).toBe('true');
  expect(option('City hotel').hasAttribute('data-recommended')).toBe(false);
  const lines = [...container.querySelectorAll('.question-recommendation')];
  expect(lines.map((line) => line.textContent)).toEqual(['Recommended: None known']);
  expect(fields()[2].contains(lines[0])).toBe(true);
  expect(note()).not.toBeNull();
  expect(container.querySelectorAll('.question-note')).toHaveLength(1);
});

it('sends every answer and the note together, as one answer', async () => {
  await show(form());
  await fill();
  await type(note()!, '  Two of us arrive a day late.  ');
  expect(sendButton().disabled).toBe(false);
  await click(sendButton());
  expect(answer).toHaveBeenCalledTimes(1);
  expect(answer).toHaveBeenCalledWith(
    'thread',
    'form',
    {
      venue: { selected: ['Lakeside lodge'], text: '' },
      activities: { selected: ['Hiking', 'Board games'], text: '' },
      diet: { selected: [], text: 'One vegetarian' },
    },
    'Two of us arrive a day late.',
  );
  // Until the host resolves it, the card shows what was sent, note included.
  expect(container.querySelector('.question-answered-note')?.textContent).toBe(
    'Note: Two of us arrive a day late.',
  );
});

it('waits for every question to be answered or skipped', async () => {
  await show(form());
  await click(option('Lakeside lodge'));
  expect(sendButton().disabled).toBe(true);
  await click(fields()[1].querySelector('.question-skip')!);
  await type(fields()[2].querySelector('textarea')!, 'None');
  await click(sendButton());
  expect(answer.mock.calls[0][2].activities).toEqual({ selected: [], text: '', skipped: true });
  expect(answer.mock.calls[0]).toHaveLength(3);
});

it('Ignore skips every question and still carries a typed note', async () => {
  await show(form());
  await type(note()!, 'Ask again after the holidays');
  await click(ignore());
  const skip = { selected: [], text: '', skipped: true };
  expect(answer).toHaveBeenCalledWith(
    'thread',
    'form',
    { venue: skip, activities: skip, diet: skip },
    'Ask again after the holidays',
  );
});

it('keeps an unsent note across a remount, and shows a recorded note once answered', async () => {
  await show(form());
  await type(note()!, 'Draft note');
  await act(async () => root.unmount());
  root = createRoot(container);
  await show(form());
  expect(note()?.value).toBe('Draft note');

  const answered = form();
  answered.state = 'resolved';
  answered.request!.form = { title: 'Plan the team offsite', note: 'Recorded note' };
  for (const question of answered.request!.questions!)
    question.answer = { selected: [], text: '', skipped: true };
  await show(answered);
  expect(container.querySelector('.question-answered .question-heading')?.textContent).toContain(
    'Plan the team offsite',
  );
  expect(container.querySelector('.question-answered-note')?.textContent).toBe(
    'Note: Recorded note',
  );
});

it('a question asked on its own has no note and sends none', async () => {
  const single: Item = {
    id: 'q',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    text: 'Ship it?',
    request: {
      id: 'q',
      question: true,
      blocking: false,
      questions: [{ id: 'q', question: 'Ship it?', options: ['Yes', 'No'] }],
    },
  };
  await show(single);
  expect(note()).toBeNull();
  expect(container.querySelector('.question-heading')?.textContent).toContain('Input needed');
  await click(option('Yes'));
  await click(sendButton());
  expect(answer.mock.calls).toEqual([['thread', 'q', { q: { selected: ['Yes'], text: '' } }]]);
});

it('puts the note in the outbox with the answers', async () => {
  await show(form(), localActions);
  await fill();
  await type(note()!, 'Book early');
  await click(sendButton());
  const [, args] = invoked.mock.calls.find(([command]) => command === 'compose_answer')!;
  expect(args).toMatchObject({
    answer: {
      threadId: 'thread',
      question: 'form',
      note: 'Book early',
      answers: { diet: { selected: [], text: 'One vegetarian' } },
    },
  });
});

it("keeps a form's note with its answers where the transcript shows and copies them", () => {
  const asked = form();
  asked.state = 'resolved';
  asked.request!.form = { title: 'Plan the team offsite', note: 'Book early' };
  asked.request!.questions![0].answer = { selected: ['Lakeside lodge'], text: '' };
  asked.request!.questions![1].answer = { selected: [], text: '', skipped: true };
  asked.request!.questions![2].answer = { selected: [], text: 'None' };
  expect(questionCopyText(asked)).toMatch(/Lakeside lodge[\s\S]*Note: Book early$/);

  const reply: Item = {
    id: 'answer-form',
    threadId: 'thread',
    kind: 'user',
    state: 'complete',
    text: '',
    answerTo: 'form',
    message: {
      type: 'answer',
      question: 'form',
      questions: asked.request!.questions!,
      via: 'needs_you',
      form: { title: 'Plan the team offsite', note: 'Book early' },
    },
  };
  expect(answerNote(reply)).toBe('Book early');
  expect(userMessageText(reply)).toMatch(/Skipped[\s\S]*Note: Book early$/);
  // A reply from a host before forms reads the note from its question.
  const earlier: Item = { ...reply, message: undefined };
  expect(answerNote(earlier, asked)).toBe('Book early');
  // Questions asked one by one carry no note.
  const single: Item = {
    ...reply,
    message: { ...reply.message!, form: undefined } as Item['message'],
  };
  expect(answerNote(single)).toBeUndefined();
});

it("brings a refused answer's note back into the form, where every reply sends it", async () => {
  const { setComposeHosts } = await import('../src/composerDrafts');
  const { loadOutbox } = await import('../src/outbox');
  setComposeHosts(['local']);
  loadOutbox(
    [],
    [
      {
        id: 'refused-note',
        host: 'local',
        threadId: 'thread',
        question: 'form',
        answers: {
          venue: { selected: ['City hotel'], text: '' },
          activities: { selected: [], text: '', skipped: true },
          diet: { selected: [], text: 'None' },
        },
        note: 'Refused note',
        createdAt: '2026-11-03T04:00:00Z',
        failed: 'Restore this thread before answering its question',
      },
    ],
  );
  await show(form());
  expect(note()?.value).toBe('Refused note');
  expect(localStorage.getItem('river-pilot:question:thread:form:note')).toBe('Refused note');
  // Cleared by the user, it stays cleared: kept as an empty note.
  await type(note()!, '');
  await show(form());
  expect(note()?.value).toBe('');
  expect(localStorage.getItem('river-pilot:question:thread:form:note')).toBe('');
  loadOutbox([], []);
});

it('keeps the note of an answer the host refused before its save returned', async () => {
  refusedEarly.add('early');
  const early = vi.fn<ThreadActions['answer']>(async () => 'early');
  await show(form(), { ...localActions, answer: early });
  await fill();
  await type(note()!, 'Book early');
  await click(sendButton());
  expect(early).toHaveBeenCalledTimes(1);
  // The refusal brought the answer back; its note is still there to send again.
  expect(localStorage.getItem('river-pilot:question:thread:form:note')).toBe('Book early');
  refusedEarly.clear();
});

it('keeps an edit to a refused note across a remount, and sends it', async () => {
  const { setComposeHosts } = await import('../src/composerDrafts');
  const { loadOutbox } = await import('../src/outbox');
  setComposeHosts(['local']);
  loadOutbox(
    [],
    [
      {
        id: 'refused-edit',
        host: 'local',
        threadId: 'thread',
        question: 'form',
        answers: {
          venue: { selected: ['City hotel'], text: '' },
          activities: { selected: [], text: '', skipped: true },
          diet: { selected: [], text: 'None' },
        },
        note: 'Refused note',
        createdAt: '2026-11-03T04:00:00Z',
        failed: 'Restore this thread before answering its question',
      },
    ],
  );
  const remount = async () => {
    await act(async () => root.unmount());
    root = createRoot(container);
    await show(form());
  };
  await show(form());
  expect(note()?.value).toBe('Refused note');
  await type(note()!, 'Edited note');
  // Folding the card away and opening it again keeps the edit.
  await remount();
  expect(note()?.value).toBe('Edited note');
  await type(note()!, '');
  await remount();
  expect(note()?.value).toBe('');
  await type(note()!, 'Final note');
  await remount();
  await click(ignore());
  expect(answer.mock.calls.at(-1)?.[3]).toBe('Final note');
  loadOutbox([], []);
});

it('never links a form, even of one question, onto a brief question', () => {
  const asked = form();
  asked.request!.questions = asked.request!.questions!.slice(0, 1);
  const need = {
    id: 'decision:thread:form',
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: asked.id,
    title: 'Plan the team offsite',
    url: 'thread:thread',
    threadId: 'thread',
    threadTitle: 'Planner',
    since: '2026-11-03T04:00:00Z',
    context: 'See brief:aaaaaaaa-0000-4000-8000-000000000001',
    question: asked,
  } as NeedsHuman;
  expect(
    buildDecisionSyncEntries('aaaaaaaa-0000-4000-8000-000000000001', 'thread', [need]),
  ).toEqual([]);
  // Nor once resolved, when its row comes without its question item.
  const resolved = {
    ...need,
    question: undefined,
    resolved: true,
    resolution: 'answered',
    declaration: {
      kind: 'form',
      title: 'Plan the team offsite',
      context: need.context,
      questions: [{ question: 'Which venue?', options: ['Lakeside lodge', 'City hotel'] }],
    },
  } as NeedsHuman;
  expect(
    buildDecisionSyncEntries('aaaaaaaa-0000-4000-8000-000000000001', 'thread', [resolved]),
  ).toEqual([]);
  // The same card asked as a single question links.
  const single = {
    ...need,
    question: { ...asked, request: { ...asked.request!, form: undefined } },
  };
  expect(
    buildDecisionSyncEntries('aaaaaaaa-0000-4000-8000-000000000001', 'thread', [single]),
  ).toHaveLength(1);
});
