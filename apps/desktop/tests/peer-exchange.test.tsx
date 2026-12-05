// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { ThreadTitles } from '../src/hooks';
import { Transcript } from '../src/ThreadChat';
import { applyTranscriptEvent } from '../src/transcripts';
import type { Item } from '../src/types';

const item = (id: string, extra: Partial<Item>): Item => ({
  id,
  threadId: 'worker',
  kind: 'assistant',
  state: 'complete',
  text: '',
  ...extra,
});

const humanRequest = item('human-request', { kind: 'user', text: 'Summarize the plan' });
const humanReply = item('human-reply', { text: 'Here is the plan for you.', reply: true });
const peerRequest = item('peer-request', {
  kind: 'user',
  from: 'caller',
  text: 'Review the branch and report back.\n\nMore detail follows.',
});
const peerReply = item('peer-reply', { text: 'Branch reviewed; two findings.', to: 'caller' });

it('renders a thread-called request and its reply as collapsed peer rows beside a normal human exchange', () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ caller: 'Infra review' }}>
        <Transcript
          items={[humanRequest, humanReply, peerRequest, peerReply]}
          cwd="/repo"
          threadId="worker"
          status="idle"
          openDocument={vi.fn()}
          fail={vi.fn()}
          fork={undefined}
        />
      </ThreadTitles.Provider>,
    ),
  );
  const row = (id: string) =>
    container.querySelector(`.message:not(.collapsed-updates)[data-item-id="${id}"]`)!;

  expect(row('human-request').className).toBe('message user');
  expect(row('human-reply').className).toBe('message assistant');
  expect(row('human-reply').textContent).toContain('Here is the plan for you.');
  // The caller's request folds with the turn's work; the reply to the caller stays in view.
  const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  expect(span.dataset.scrollItems).toBe('peer-request');
  expect(span.nextElementSibling).toBe(row('peer-reply'));
  act(() => {
    span.open = true;
    span.dispatchEvent(new Event('toggle'));
  });

  for (const [id, heading] of [
    ['peer-request', '← Infra review'],
    ['peer-reply', '→ Infra review'],
  ]) {
    const peer = row(id);
    expect(peer.classList.contains('peer')).toBe(true);
    expect(peer.classList.contains('assistant')).toBe(false);
    expect(peer.querySelector('details')?.hasAttribute('open')).toBe(false);
    expect(peer.querySelector('.user-text')).toBeNull();
    expect(peer.querySelector('.message-from')?.textContent).toBe(heading);
    expect(peer.querySelector('[data-link-kind="thread"]')?.getAttribute('data-link-id')).toBe(
      'caller',
    );
  }
  expect(row('peer-request').querySelector('.tool-subject')?.textContent).toBe(
    'Review the branch and report back. More detail follows.',
  );
  expect(row('peer-reply').querySelector('.tool-subject')?.textContent).toBe(
    'Branch reviewed; two findings.',
  );
  act(() => root.unmount());
  vi.unstubAllGlobals();
});

it('marks a streamed reply with its calling thread and leaves human replies unmarked', () => {
  const streamed = [item('peer-reply', { text: 'Done' }), item('human-reply', { text: 'Done' })];
  const marked = applyTranscriptEvent(streamed, {
    kind: 'reply',
    threadId: 'worker',
    itemId: 'peer-reply',
    human: false,
    to: 'caller',
  });
  expect(marked[0].to).toBe('caller');
  const human = applyTranscriptEvent(marked, {
    kind: 'reply',
    threadId: 'worker',
    itemId: 'human-reply',
    human: true,
  });
  expect(human[1]).toMatchObject({ reply: true, display: 'reply' });
  expect(human[1].to).toBeUndefined();
});
