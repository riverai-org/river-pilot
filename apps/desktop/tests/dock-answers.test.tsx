// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Transcript } from '../src/ThreadChat';
import type { Item } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/Markdown', () => ({ Markdown: ({ text }: { text: string }) => <p>{text}</p> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
const outbox = vi.hoisted(() => ({
  held: undefined as undefined | Record<string, { selected: string[]; text: string }>,
}));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  useHeldAnswers: () => new Set(outbox.held ? ['asked'] : []),
  useAnswerState: (_thread: string, question: string) =>
    outbox.held && question === 'asked' ? { state: 'waiting', answers: outbox.held } : undefined,
  heldAnswer: (_thread: string, question: string) =>
    question === 'asked' && outbox.held ? { answers: outbox.held } : undefined,
}));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

let container: HTMLDivElement;
let root: Root;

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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  outbox.held = undefined;
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const questions = [
  {
    id: 'q',
    question: 'Merge it?',
    options: ['Yes', 'No'],
    answer: { selected: ['Yes'], text: '' },
  },
];
const base = { threadId: 'chief', state: 'complete' as const };
const items: Item[] = [
  {
    ...base,
    id: 'q',
    kind: 'question',
    state: 'resolved',
    seq: 1,
    text: 'Merge it?',
    request: { id: 'q', question: true, blocking: false, questions },
  },
  {
    ...base,
    id: 'typed',
    kind: 'user',
    seq: 2,
    text: 'sent before answering',
    message: { type: 'text', text: 'sent before answering' },
  },
  {
    ...base,
    id: 'answer-q',
    kind: 'user',
    seq: 3,
    answerTo: 'q',
    text: '',
    message: { type: 'answer', question: 'q', questions, via: 'question' },
  },
];

const show = (shown = items) =>
  act(async () =>
    root.render(
      <Transcript
        cwd=""
        items={shown}
        threadId="chief"
        status="idle"
        openDocument={() => {}}
        fail={() => {}}
        fork={undefined}
      />,
    ),
  );
const rows = () => [...container.querySelectorAll('.message')].map((row) => row.textContent);

it('shows a docked decision’s answer where it was sent, after a message sent before it', async () => {
  await show();
  expect(container.querySelector('.message.question')).toBeNull();
  expect(rows()).toHaveLength(2);
  expect(rows()[0]).toContain('sent before answering');
  expect(container.querySelector('.answer-chip .answer-question')?.textContent).toBe('Merge it?');
  expect(container.querySelector('.answer-chip .answer-value')?.textContent).toBe('Yes');
  expect(container.querySelector('.question-reference')).toBeNull();
  expect(container.querySelector('[data-answer-ids~="q"]')).toBe(
    container.querySelector('[data-item-id="answer-q"]'),
  );
});

it('shows the answer to a question its thread waits on at the foot, as any decision', async () => {
  const [asked, ...rest] = items;
  await show([{ ...asked, request: { ...asked.request!, blocking: true } }, ...rest]);
  expect(container.querySelector('.message.question')).toBeNull();
  expect(container.querySelector('.answer-chip')).not.toBeNull();
  expect(rows()[0]).toContain('sent before answering');
});

it('shows a docked decision’s answer at the foot while this Mac still holds it for the host', async () => {
  const asked: Item = {
    ...base,
    id: 'asked',
    kind: 'question',
    state: 'pending',
    seq: 1,
    text: 'Ship it?',
    request: {
      id: 'asked',
      question: true,
      blocking: false,
      questions: [{ id: 'asked-q', question: 'Ship it?', options: ['Yes', 'No'] }],
    },
  };
  const waiting = [asked, items[1]];
  await show(waiting);
  expect(container.querySelector('.message.question')).toBeNull();

  outbox.held = { 'asked-q': { selected: ['Yes'], text: '' } };
  await show([...waiting]);

  expect(rows()).toHaveLength(2);
  expect(rows()[0]).toContain('sent before answering');
  expect(container.querySelector('.message.question')).toBeNull();
  const last = container.querySelectorAll('.message')[1];
  expect(last.getAttribute('data-item-id')).toBe('answer-asked');
  expect(last.querySelector('.answer-chip .answer-question')?.textContent).toBe('Ship it?');
  expect(last.querySelector('.answer-chip .answer-value')?.textContent).toBe('Yes');
});

it('keeps a docked decision’s answer in place at the foot from the host’s acceptance to the thread’s reading', async () => {
  const [asked, typed, answer] = items;
  await show([asked, typed]);

  expect(container.querySelector('.message.question')).toBeNull();
  expect(rows()).toHaveLength(2);
  expect(rows()[0]).toContain('sent before answering');
  const card = container.querySelector('[data-item-id="answer-q"]');
  expect(card).toBe(container.querySelectorAll('.message')[1]);
  expect(card?.querySelector('.answer-chip .answer-question')?.textContent).toBe('Merge it?');
  expect(card?.querySelector('.answer-chip .answer-value')?.textContent).toBe('Yes');
  expect(container.querySelector('[data-answer-ids~="q"]')).toBe(card);

  expect(card?.getAttribute('data-anchor-id')).toBe('q');

  await show([asked, typed, answer]);
  expect(container.querySelector('[data-item-id="answer-q"]')).toBe(card);
  expect(card?.hasAttribute('data-anchor-id')).toBe(false);
  expect(rows()).toHaveLength(2);
});

it('leaves a docked decision closed without an answer where it was asked', async () => {
  const [asked, typed] = items;
  const closed: Item = {
    ...asked,
    request: {
      ...asked.request!,
      dismissed: true,
      questions: asked.request!.questions!.map(({ id, question, options }) => ({
        id,
        question,
        options,
      })),
    },
  };
  await show([closed, typed]);
  expect(container.querySelectorAll('.message')[0].classList.contains('question')).toBe(true);
  expect(container.querySelector('[data-item-id="answer-q"]')).toBeNull();
});

it('shows an answer another thread gave as that thread’s, before and after its row arrives', async () => {
  const [asked, typed, answer] = items;
  const given = { ...asked, from: 'captain' };
  await show([given, typed]);
  const card = container.querySelector('[data-item-id="answer-q"]')!;
  expect(card.classList.contains('peer')).toBe(true);
  expect(card.querySelector('.message-from')).not.toBeNull();
  expect(card.querySelector('.delivery-mark')).toBeNull();

  await show([given, typed, { ...answer, from: 'captain' }]);
  expect(container.querySelector('[data-item-id="answer-q"]')).toBe(card);
  expect(card.classList.contains('peer')).toBe(true);
});

it('orders unread answers as the host accepted them, which is the order their rows arrive in', async () => {
  const decision = (id: string, seq: number, doneAt: string): Item => ({
    ...items[0],
    id,
    seq,
    doneAt,
    request: {
      ...items[0].request!,
      id,
      questions: questions.map((question) => ({ ...question, id })),
    },
  });
  const first = decision('q1', 1, '2026-11-24T10:00:09Z');
  const second = decision('q2', 2, '2026-11-24T10:00:05Z');
  const cards = () =>
    [...container.querySelectorAll('[data-item-id^="answer-"]')].map((card) =>
      card.getAttribute('data-item-id'),
    );
  await show([first, second, items[1]]);
  expect(cards()).toEqual(['answer-q2', 'answer-q1']);

  const row = (question: string, seq: number): Item => ({
    ...items[2],
    id: `answer-${question}`,
    seq,
    answerTo: question,
    message: { type: 'answer', question, questions, via: 'question' },
  });
  await show([first, second, items[1], row('q2', 4), row('q1', 5)]);
  expect(cards()).toEqual(['answer-q2', 'answer-q1']);
});
