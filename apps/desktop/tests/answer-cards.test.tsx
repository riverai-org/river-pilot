// @vitest-environment jsdom
import { readdirSync, readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ShowTranscriptItem } from '../src/hooks';
import { Transcript } from '../src/ThreadChat';
import type { Item } from '../src/types';

const item = (id: string, extra: Partial<Item>): Item => ({
  id,
  threadId: 'thread',
  kind: 'assistant',
  state: 'complete',
  text: '',
  ...extra,
});
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  // jsdom has no layout, so no scrolling.
  Element.prototype.scrollIntoView = () => {};
});
afterEach(() => {
  vi.unstubAllGlobals();
  delete (Element.prototype as Partial<Element>).scrollIntoView;
  document.body.innerHTML = '';
});

const tool = (id: string) =>
  item(id, { kind: 'tool', text: 'read_file', tool: { name: 'read_file', arguments: {} } });

const items = [
  item('task', { kind: 'user', text: 'Ship the retry fix.' }),
  tool('tool-1'),
  item('cap', { kind: 'user', text: "what's the retry cap now?" }),
  tool('tool-2'),
  item('cap-answer', { text: '5 tries.', notification: true, answers: 'cap' }),
  item('ci', { kind: 'user', text: 'Why is the\nLinux build red?' }),
  item('progress', { text: 'Looking at the failed job’s log first.' }),
  tool('tool-3'),
  item('ci-answer', {
    text: 'Ours: the test writes to /tmp.',
    notification: true,
    answers: 'ci',
    at: '2026-11-19T12:04:00Z',
  }),
  item('pr-ready', { text: 'PR ready.', notification: true }),
];

function render() {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <Transcript
      items={items}
      cwd="/repo"
      threadId="thread"
      status="running"
      openDocument={vi.fn()}
      fail={vi.fn()}
      fork={undefined}
    />,
  );
  return (id: string) => container.querySelector(`[data-item-id="${id}"]`)!;
}

it('marks answers and quotes the question only when messages separate them', () => {
  const row = render();

  expect(row('cap-answer').classList.contains('answer-card')).toBe(true);
  expect(row('cap-answer').querySelector('.answer-label')?.textContent).toBe('↳ Answer');
  expect(row('cap').querySelector('.answered-link')).toBeNull();

  expect(row('ci-answer').classList.contains('answer-card')).toBe(true);
  expect(row('ci-answer').querySelector('.answer-quote')?.textContent).toBe(
    '“Why is the Linux build red?” ↑',
  );
  expect(row('ci').querySelector('.answered-link')?.textContent).toMatch(/^↳ Answered · .+ ↓$/);

  expect(row('pr-ready').classList.contains('answer-card')).toBe(false);
  expect(row('progress').classList.contains('answer-card')).toBe(false);
});

it('offers the question of an answer whose question is on an older page', () => {
  const container = document.createElement('div');
  const show = vi.fn();
  const answer = items.find((entry) => entry.id === 'ci-answer')!;
  const root = createRoot(container);
  act(() =>
    root.render(
      <ShowTranscriptItem value={show}>
        <Transcript
          items={[answer]}
          cwd="/repo"
          threadId="thread"
          status="running"
          openDocument={vi.fn()}
          fail={vi.fn()}
          fork={undefined}
        />
      </ShowTranscriptItem>,
    ),
  );
  const quote = container.querySelector<HTMLButtonElement>('.answer-quote')!;
  expect(quote.textContent).toBe('Show question ↑');
  act(() => quote.click());
  expect(show).toHaveBeenCalledWith(quote, 'ci');
  act(() => root.unmount());
});

it('moves focus to the question and back to the answer', () => {
  const container = document.createElement('div');
  container.className = 'messages';
  document.body.append(container);
  const root = createRoot(container);
  act(() =>
    root.render(
      <Transcript
        items={items}
        cwd="/repo"
        threadId="thread"
        status="running"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    ),
  );
  const row = (id: string) => container.querySelector<HTMLElement>(`[data-item-id="${id}"]`)!;
  act(() => row('ci-answer').querySelector<HTMLButtonElement>('.answer-quote')!.click());
  expect(document.activeElement).toBe(row('ci'));
  act(() => row('ci').querySelector<HTMLButtonElement>('.answered-link')!.click());
  expect(document.activeElement).toBe(row('ci-answer'));
  act(() => root.unmount());
});

it('draws an answer card with one border, the same on every side', () => {
  // jsdom drops a `border` whose colour is a `color-mix()`, so this reads the
  // rules themselves: no stylesheet sets one side of the card apart.
  const src = `${import.meta.dirname}/../src`;
  const sheets = readdirSync(src)
    .filter((name) => name.endsWith('.css'))
    .map((name) => readFileSync(`${src}/${name}`, 'utf8'));
  const rules = sheets.flatMap((css) =>
    [...css.matchAll(/([^{}]*answer-card[^{}]*)\{([^}]*)\}/g)].map((match) => match[2]),
  );
  expect(rules.length).toBeGreaterThan(0);
  for (const body of rules) {
    expect(body).not.toMatch(/border-(left|right|top|bottom|inline|block)/);
  }
  expect(rules.join('')).toMatch(/\bborder:\s*1px solid/);
});
