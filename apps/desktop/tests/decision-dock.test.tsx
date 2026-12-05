// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DecisionDock } from '../src/DecisionDock';
import { openDecisions, type DockDecision } from '../src/dockDecisions';
import type { Item, NeedsHuman, Warp } from '../src/types';

vi.mock('../src/Markdown', () => ({ Markdown: ({ text }: { text: string }) => <p>{text}</p> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const research: Warp = { id: 'w-research', name: 'Research', color: 0 };

const decision = (id: string, warp?: Warp): DockDecision => ({
  warp,
  item: {
    id,
    threadId: 'chief',
    kind: 'question',
    state: 'pending',
    text: id,
    request: {
      id,
      question: true,
      blocking: false,
      questions: [{ id, question: `${id}?`, options: ['Yes', 'No'] }],
    },
  } as Item,
});

const show = (decisions: DockDecision[], reveal?: string) =>
  act(async () =>
    root.render(
      <DecisionDock
        threadId="chief"
        decisions={decisions}
        reveal={reveal}
        fail={(error) => {
          throw error;
        }}
      />,
    ),
  );
const press = (element: Element | null) =>
  act(async () =>
    (element as HTMLElement).dispatchEvent(new MouseEvent('click', { bubbles: true })),
  );
const type = (area: HTMLTextAreaElement, text: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, text);
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
const row = (id: string) => container.querySelector(`[data-decision="${id}"]`)!;
const draft = (id: string) => row(id).querySelector('textarea');

it('keeps a lone decision open, with what was typed in it, when more decisions arrive', async () => {
  await show([decision('racks')]);
  await press(container.querySelector('.dock-heading'));
  const area = draft('racks')!;
  await type(area, 'a long answer about racks');
  area.focus();

  await show([decision('racks'), decision('queue'), decision('evict')]);

  expect(row('racks').hasAttribute('data-open')).toBe(true);
  expect(draft('racks')).toBe(area);
  expect(area.value).toBe('a long answer about racks');
  expect(document.activeElement).toBe(area);
  expect(row('queue').hasAttribute('data-open')).toBe(false);
});

it('keeps what was typed in a row the reader closes and opens again', async () => {
  await show([decision('racks'), decision('queue')]);
  await press(container.querySelector('.dock-heading'));
  await press(row('racks').querySelector('.dock-question'));
  await type(draft('racks')!, 'half an answer');
  await press(row('racks').querySelector('.dock-question'));
  expect(draft('racks')).toBeNull();
  await press(row('racks').querySelector('.dock-question'));
  expect(draft('racks')!.value).toBe('half an answer');
});

it('opens a decision a link asked for and gives it the keyboard', async () => {
  const both = [decision('racks'), decision('queue')];
  await show(both);
  expect(container.querySelector('.dock-body')).toBeNull();
  await show(both, 'queue');
  expect(row('queue').hasAttribute('data-open')).toBe(true);
  expect(row('queue').contains(document.activeElement)).toBe(true);
  expect(document.activeElement?.closest('.question-card')).not.toBeNull();
});

it('opens and focuses the same decision again when its link is followed a second time', async () => {
  const both = [decision('racks'), decision('queue')];
  await show(both, 'queue');
  await press(row('queue').querySelector('.dock-question'));
  expect(row('queue').hasAttribute('data-open')).toBe(false);
  await show(both);
  (document.activeElement as HTMLElement | null)?.blur();
  await show(both, 'queue');
  expect(row('queue').hasAttribute('data-open')).toBe(true);
  expect(row('queue').contains(document.activeElement)).toBe(true);
});

it('starts folded again for a decision that arrives after the last one is gone', async () => {
  await show([decision('racks')]);
  await press(container.querySelector('.dock-heading'));
  await show([]);
  expect(container.querySelector('.decision-dock')).toBeNull();
  await show([decision('queue')]);
  expect(container.querySelector('.dock-body')).toBeNull();
});

it('names a warp only on a decision that names a thread in one', async () => {
  await show([decision('racks', research), decision('queue')]);
  await press(container.querySelector('.dock-heading'));
  expect(row('racks').querySelector('.warp-tag')?.textContent).toBe('Research');
  expect(row('queue').querySelector('.warp-tag')).toBeNull();
});

it('reads a decision’s warp from the thread its brief names, never from the asking thread', () => {
  const brief = (id: string, url: string) =>
    [id, { threadId: 'chief', url, question: decision(id).item } as NeedsHuman] as const;
  const open = openDecisions(
    'chief',
    [decision('unnamed').item],
    new Map([
      brief('named', 'thread:research-captain'),
      brief('own', 'thread:chief'),
      brief('loose', 'thread:no-warp'),
    ]),
    new Set(),
    { warps: [research], warpOf: { 'research-captain': research.id, chief: research.id } },
  );
  expect(Object.fromEntries(open.map((each) => [each.item.id, each.warp?.id]))).toEqual({
    named: research.id,
    own: undefined,
    loose: undefined,
    unnamed: undefined,
  });
});
