// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { NeedsShown, seenKey, useNeedsShown } from '../src/NeedsYou';

/** Draws `needs`' cards, as the Inbox and the Status board do. */
function Cards({ needs }: { needs: { id: string; version: string }[] }) {
  useNeedsShown(needs);
  return null;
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

it('reports a card whose id spans lines by its whole key', () => {
  const reports: (readonly string[])[] = [];
  const root = createRoot(host);
  const needs = [
    { id: 'decision:chief:**Merge it?**\n\nThe checks passed.\n- one\n- two', version: 'v1' },
    { id: 'question:other:one line', version: 'v2' },
  ];
  act(() =>
    root.render(
      <NeedsShown value={(_source, keys) => reports.push(keys)}>
        <Cards needs={needs} />
      </NeedsShown>,
    ),
  );
  expect(reports.at(-1)).toEqual(needs.map(seenKey));
  act(() => root.unmount());
  expect(reports.at(-1)).toEqual([]);
});
