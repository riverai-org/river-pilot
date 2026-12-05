// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Transcript } from '../src/ThreadChat';
import type { Item } from '../src/types';

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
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
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

// 20 turns: a prompt, 3 commands and a reply each, so 20 spans of work.
// Opening a span renders each command; a span's size changes nothing the
// test proves, only how long a render takes.
const items: Item[] = Array.from({ length: 20 }, (_, turn) => [
  { id: `ask-${turn}`, threadId: 'thread', kind: 'user', state: 'complete', text: 'Report' },
  ...Array.from({ length: 3 }, (_, call): Item => ({
    id: `${turn}-${call}`,
    threadId: 'thread',
    kind: 'tool',
    state: 'complete',
    text: '',
    tool: {
      name: 'bash',
      arguments: { command: `printf report-${turn}-${call}` },
      output: 'Measured output\n'.repeat(20),
    },
  })),
  { id: `reply-${turn}`, threadId: 'thread', kind: 'assistant', state: 'complete', text: 'Done.' },
]).flat() as Item[];

async function toggle(open: boolean) {
  await act(async () => {
    for (const span of container.querySelectorAll<HTMLDetailsElement>('.collapsed-updates')) {
      span.open = open;
      span.dispatchEvent(new Event('toggle'));
    }
  });
}

it('releases visited work contents on collapse and restores them when reopened', async () => {
  await act(async () =>
    root.render(
      <Transcript
        items={items}
        cwd="/repo"
        threadId="thread"
        status="idle"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    ),
  );
  expect(container.querySelectorAll('.collapsed-updates')).toHaveLength(20);
  const foldedNodes = container.querySelectorAll('*').length;
  await toggle(true);
  const expandedNodes = container.querySelectorAll('*').length;
  expect(container.querySelectorAll('.collapsed-updates > .work-content')).toHaveLength(20);
  await toggle(false);
  const collapsedNodes = container.querySelectorAll('*').length;
  console.log(
    JSON.stringify({
      workload: '20 visited spans of work, 3 tools each',
      foldedNodes,
      expandedNodes,
      collapsedNodes,
    }),
  );
  expect(container.querySelectorAll('.work-content')).toHaveLength(0);
  expect(collapsedNodes).toBe(foldedNodes);
  await toggle(true);
  expect(container.querySelectorAll('*').length).toBe(expandedNodes);
});
