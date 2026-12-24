// @vitest-environment jsdom
/**
 * A form's note, over every way it is sent, every way it changes, and every way
 * its cards come and go: the note each reply sends is the one the user last left,
 * and the outbox taking it lets go of the saved note.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { forgetAnswerUploads } from '../src/answerUploads';
import { setComposeHosts } from '../src/composerDrafts';
import { DecisionDock } from '../src/DecisionDock';
import { formNoteKey } from '../src/formNotes';
import { Actions, localActions, type ThreadActions } from '../src/hooks';
import { loadOutbox } from '../src/outbox';
import { QuestionCard } from '../src/QuestionCard';
import type { Item } from '../src/types';

vi.mock('../src/Markdown', () => ({ Markdown: ({ text }: { text: string }) => <p>{text}</p> }));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
}));

const THREAD = 'asker';

/** A synthetic one-question form, and another decision so the dock lists rows. */
const form = (): Item => ({
  id: 'form',
  threadId: THREAD,
  kind: 'question',
  state: 'pending',
  text: 'Plan the team offsite',
  request: {
    id: 'form',
    question: true,
    blocking: false,
    form: { title: 'Plan the team offsite' },
    questions: [{ id: 'form', question: 'Any dietary needs?' }],
  },
});
const other = (): Item => ({
  id: 'other',
  threadId: THREAD,
  kind: 'question',
  state: 'pending',
  text: 'Ship it?',
  request: {
    id: 'other',
    question: true,
    blocking: false,
    questions: [{ id: 'other', question: 'Ship it?', options: ['Yes', 'No'] }],
  },
});

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const answer = vi.fn<ThreadActions['answer']>(async () => null);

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
  setComposeHosts(['local']);
  answer.mockClear();
  fail.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  loadOutbox([], []);
  vi.unstubAllGlobals();
});

/** `cards` cards of the form, as Needs you shows them, and the dock with the form's row folded. */
const show = (cards: number) =>
  act(async () =>
    root.render(
      <Actions value={{ ...localActions, answer }}>
        {Array.from({ length: cards }, (_, index) => (
          <div key={index} className="card-slot">
            <QuestionCard item={form()} fail={fail} />
          </div>
        ))}
        <DecisionDock
          threadId={THREAD}
          decisions={[{ item: form() }, { item: other() }]}
          fail={fail}
        />
      </Actions>,
    ),
  );
const card = (index: number) => container.querySelectorAll('.card-slot')[index]!;
const box = (index: number) =>
  card(index).querySelector<HTMLTextAreaElement>('.question-note textarea')!;
async function type(area: HTMLTextAreaElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, value);
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function click(element: Element | null) {
  await act(async () => {
    element!.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
}

type Change = 'typed' | 'edited' | 'cleared' | 'refused then restored' | 'refused then cleared';
type Cards = 'one card' | 'two mounted cards' | 'remount' | 'restart';
type Path = 'card Send' | 'card Ignore' | 'dock Ignore';

/** What changes the note, in the first card, and the note a reply then sends. */
const changes: Record<Change, { refused?: string; steps: string[]; sends?: string }> = {
  typed: { steps: ['Typed note'], sends: 'Typed note' },
  edited: { steps: ['First note', 'Edited note'], sends: 'Edited note' },
  cleared: { steps: ['First note', ''] },
  'refused then restored': { refused: 'Refused note', steps: [], sends: 'Refused note' },
  'refused then cleared': { refused: 'Refused note', steps: [''] },
};
const cardModes: Cards[] = ['one card', 'two mounted cards', 'remount', 'restart'];
const paths: Path[] = ['card Send', 'card Ignore', 'dock Ignore'];

const matrix = paths.flatMap((path) =>
  (Object.keys(changes) as Change[]).flatMap((change) =>
    cardModes.map((cards) => [path, change, cards] as const),
  ),
);

it.each(matrix)('%s sends the note left by %s, with %s', async (path, change, cards) => {
  const { refused, steps, sends } = changes[change];
  if (refused)
    loadOutbox(
      [],
      [
        {
          id: `refusal ${path} ${change} ${cards}`,
          host: 'local',
          threadId: THREAD,
          question: 'form',
          answers: { form: { selected: [], text: 'Earlier answer' } },
          note: refused,
          createdAt: '2026-11-03T04:00:00Z',
          failed: 'Restore this thread before answering its question',
        },
      ],
    );
  const mounted = cards === 'two mounted cards' ? 2 : 1;
  await show(mounted);
  if (refused) expect(box(0).value).toBe(refused);
  for (const text of steps) await type(box(0), text);
  if (mounted === 2) expect(box(1).value).toBe(box(0).value);
  if (cards === 'remount' || cards === 'restart') {
    await act(async () => root.unmount());
    // A restart forgets everything held in memory; storage and the outbox stay.
    if (cards === 'restart') forgetAnswerUploads();
    root = createRoot(container);
    await show(1);
  }

  // The other card answers where there are two.
  const from = mounted - 1;
  if (path === 'card Send') {
    await type(card(from).querySelector<HTMLTextAreaElement>('fieldset textarea')!, 'Answer');
    await click(card(from).querySelector('button[type="submit"]'));
  } else if (path === 'card Ignore') {
    await click(card(from).querySelector('.question-skip-all'));
  } else {
    await click(container.querySelector('.dock-heading'));
    await click(container.querySelector('[data-decision="form"] .dock-ignore'));
  }

  expect(answer).toHaveBeenCalledTimes(1);
  const [, question, , ...note] = answer.mock.calls[0];
  expect(question).toBe('form');
  expect(note).toEqual(sends === undefined ? [] : [sends]);
  // The outbox holds what was sent, so the saved note goes.
  expect(localStorage.getItem(formNoteKey(form()))).toBeNull();
});

it('keeps a note typed while a reply was being saved', async () => {
  let saved: () => void = () => {};
  answer.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        saved = () => resolve(null);
      }),
  );
  await show(2);
  await type(box(0), 'Sent note');
  await click(card(0).querySelector('.question-skip-all'));
  // The other card changes the note before the outbox has the reply.
  await type(box(1), 'Typed since');
  await act(async () => saved());
  expect(answer.mock.calls[0][3]).toBe('Sent note');
  expect(localStorage.getItem(formNoteKey(form()))).toBe('Typed since');
});

it('shows and sends a note another window wrote', async () => {
  await show(1);
  // Another window of the app saves the note: this one hears of it as a `storage` event.
  localStorage.setItem(formNoteKey(form()), 'From the other window');
  await act(async () => {
    window.dispatchEvent(new StorageEvent('storage', { key: formNoteKey(form()) }));
  });
  expect(box(0).value).toBe('From the other window');
  await click(card(0).querySelector('.question-skip-all'));
  expect(answer.mock.calls[0][3]).toBe('From the other window');
});
