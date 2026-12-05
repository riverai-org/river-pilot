// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { queuedItem } from '../src/outbox';
import { UserMessage } from '../src/ThreadChat';
import type { Item, QueuedMessage } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn() }));

afterEach(() => vi.unstubAllGlobals());

const question = {
  id: 'q1',
  threadId: 't',
  kind: 'question',
  state: 'complete',
  text: '',
  request: {
    questions: [{ id: 'a', question: 'Which branch?', answer: { selected: ['main'], text: '' } }],
  },
} as unknown as Item;

const answer: QueuedMessage = {
  id: 'answer-q1',
  threadId: 't',
  prompt: 'Answers to your questions:\n{"a":{"selected":["main"],"text":""}}',
  skills: [],
  attachments: [],
  state: 'queued',
  answerTo: 'q1',
};

async function render(node: React.ReactNode) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  await act(async () => createRoot(container).render(node));
  return container.textContent ?? '';
}

it('never shows an answer’s raw prompt while it is sending', async () => {
  for (const state of ['sending', 'queued'] as const) {
    const text = await render(
      <UserMessage item={queuedItem({ ...answer, state })} question={question} fail={vi.fn()} />,
    );
    expect(text).not.toContain('{"a"');
    expect(text).toContain('main');
  }
});
