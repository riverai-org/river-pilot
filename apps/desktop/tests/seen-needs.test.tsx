// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { markSeen } from '../src/NeedsYou';

/** Marks what it shows as seen while drawing, as the window does. */
function Window({ shown, waiting }: { shown: string[]; waiting: string[] }) {
  const [seen, setSeen] = useState<ReadonlySet<string>>(() => new Set(['answered@1']));
  const next = markSeen(seen, shown, waiting);
  if (next !== seen) setSeen(next);
  return <p>{[...seen].sort().join(' ')}</p>;
}

let host: HTMLElement;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.createElement('div');
  document.body.append(host);
});

afterEach(() => {
  host.remove();
  vi.unstubAllGlobals();
});

it('draws a card just answered beside a new one without rendering without end', () => {
  const errors: unknown[] = [];
  const root = createRoot(host, { onUncaughtError: (error) => errors.push(error) });
  // The answered card is still drawn but no longer waits; the other card is new.
  act(() => root.render(<Window shown={['answered@1', 'replacement@2']} waiting={['other@1']} />));
  expect(errors).toEqual([]);
  expect(host.textContent).toBe('answered@1 replacement@2');
  act(() => root.unmount());
});

it('settles in one update whatever is shown', () => {
  const cases: [string[], string[], string[]][] = [
    // seen, shown, waiting
    [['done@1'], ['done@1', 'other@2'], ['x@1']],
    [['q@1'], ['q@1', 'q@2'], []],
    [['old@1'], ['old@1', 'new@1'], ['old@1', 'new@1']],
    [[], ['a@1', 'b@1'], []],
  ];
  for (const [seen, shown, waiting] of cases) {
    const once = markSeen(new Set(seen), shown, waiting);
    for (const key of shown) expect(once.has(key)).toBe(true);
    expect(markSeen(once, shown, waiting)).toBe(once);
  }
});

it('keeps the record when nothing shown is new', () => {
  const seen = new Set(['a@1']);
  expect(markSeen(seen, ['a@1'], ['a@1'])).toBe(seen);
  expect(markSeen(seen, [], [])).toBe(seen);
});

it('drops answered cards once no card draws them, and keeps what still waits', () => {
  const seen = new Set(['answered@1', 'waiting@1']);
  const next = markSeen(seen, ['new@1'], ['waiting@1', 'new@1']);
  expect([...next].sort()).toEqual(['new@1', 'waiting@1']);
});
