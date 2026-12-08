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

function stubEnvironment() {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
}

it('keeps peer requests folded and unfolds the latest peer reply directly on the canvas', () => {
  stubEnvironment();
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

  // The caller's request folds with the turn's work; the reply to the caller renders open on canvas.
  const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  expect(span.dataset.scrollItems).toBe('peer-request');
  expect(span.nextElementSibling).toBe(row('peer-reply'));
  act(() => {
    span.open = true;
    span.dispatchEvent(new Event('toggle'));
  });

  const request = row('peer-request');
  expect(request.classList.contains('peer')).toBe(true);
  expect(request.classList.contains('assistant')).toBe(false);
  expect(request.querySelector('details')?.hasAttribute('open')).toBe(false);
  expect(request.querySelector('.user-text')).toBeNull();
  expect(request.querySelector('.message-from')?.textContent).toBe('← Infra review');
  expect(request.querySelector('[data-link-kind="thread"]')?.getAttribute('data-link-id')).toBe(
    'caller',
  );
  expect(request.querySelector('.tool-subject')?.textContent).toBe(
    'Review the branch and report back. More detail follows.',
  );

  // The latest peer reply renders unfolded directly on the canvas (no speech bubble, no duplicate excerpt).
  const reply = row('peer-reply');
  expect(reply.classList.contains('peer')).toBe(true);
  expect(reply.classList.contains('peer-reply')).toBe(true);
  expect(reply.classList.contains('expanded')).toBe(true);
  expect(reply.querySelector('.bubble')).toBeNull();
  expect(reply.querySelector('.tool-subject')).toBeNull();
  expect(reply.querySelector(':scope > .markdown')?.textContent).toContain(
    'Branch reviewed; two findings.',
  );
  expect(reply.querySelector('.message-from')?.textContent).toBe('→ Infra review');
  expect(reply.querySelector('[data-link-kind="thread"]')?.getAttribute('data-link-id')).toBe(
    'caller',
  );

  // Users can still collapse an open peer reply via its toggle button.
  const toggle = reply.querySelector<HTMLButtonElement>('.peer-reply-toggle')!;
  expect(toggle.getAttribute('aria-expanded')).toBe('true');
  act(() => toggle.click());
  expect(reply.classList.contains('folded')).toBe(true);
  expect(reply.querySelector(':scope > .markdown')).toBeNull();
  expect(reply.querySelector('.tool-subject')?.textContent).toBe('Branch reviewed; two findings.');

  act(() => root.unmount());
  vi.unstubAllGlobals();
});

it('keeps only the latest peer reply unfolded in a multi-turn peer thread and folds earlier ones', () => {
  stubEnvironment();
  const openInReader = vi.fn();
  const firstReply = item('peer-reply-1', {
    text: 'Initial pass complete; waiting on follow-up.',
    to: 'caller',
  });
  const secondRequest = item('peer-request-2', {
    kind: 'user',
    from: 'caller',
    text: 'Now draft the full design comparison.',
  });
  const secondReply = item('peer-reply-2', {
    text: '## 1. Architecture\n\n| Layer | Local | Remote |\n| --- | --- | --- |\n| Cache | SQLite | Postgres |',
    to: 'caller',
  });
  const container = document.createElement('div');
  const root = createRoot(container);
  act(() =>
    root.render(
      <ThreadTitles.Provider value={{ caller: 'Coordinator' }}>
        <Transcript
          items={[peerRequest, firstReply, secondRequest, secondReply]}
          cwd="/repo"
          threadId="worker"
          status="idle"
          openDocument={vi.fn()}
          openInReader={openInReader}
          fail={vi.fn()}
          fork={undefined}
        />
      </ThreadTitles.Provider>,
    ),
  );
  const row = (id: string) =>
    container.querySelector(`.message:not(.collapsed-updates)[data-item-id="${id}"]`)!;

  const earlier = row('peer-reply-1');
  expect(earlier.classList.contains('folded')).toBe(true);
  expect(earlier.querySelector(':scope > .markdown')).toBeNull();
  expect(earlier.querySelector('.tool-subject')?.textContent).toBe(
    'Initial pass complete; waiting on follow-up.',
  );

  const latest = row('peer-reply-2');
  expect(latest.classList.contains('expanded')).toBe(true);
  expect(latest.querySelector('.bubble')).toBeNull();
  expect(latest.querySelector(':scope > .markdown h2')?.textContent).toBe('1. Architecture');
  expect(latest.querySelector(':scope > .markdown table')).not.toBeNull();

  // Structured reply offers "Open in Reader" and passes the item through on click.
  const readerButton = latest.querySelector<HTMLButtonElement>('.open-reader-button');
  expect(readerButton).not.toBeNull();
  act(() => readerButton!.click());
  expect(openInReader).toHaveBeenCalledExactlyOnceWith(secondReply);

  // Expanding the earlier folded reply unfolds it directly on the canvas too (no bubble).
  act(() => earlier.querySelector<HTMLButtonElement>('.peer-reply-excerpt')!.click());
  expect(earlier.classList.contains('expanded')).toBe(true);
  expect(earlier.querySelector('.bubble')).toBeNull();
  expect(earlier.querySelector(':scope > .markdown')?.textContent).toContain(
    'Initial pass complete; waiting on follow-up.',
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
