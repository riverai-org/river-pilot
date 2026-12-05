// @vitest-environment jsdom
import { act, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import {
  INDEXING_REFRESH_MS,
  SearchBox,
  SearchPane,
  type SearchPaneHandle,
  type SearchResult,
  type ThreadRowControls,
} from '../src/SearchPane';
import type { Thread, Warp } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));

const threads = [
  { id: 't1', title: 'Gateway rollout', warp: 'w1', placement: 'active' },
  { id: 't2', title: 'Shard repair', placement: 'active' },
  { id: 't3', title: 'Old gateway notes', placement: 'retired' },
] as Thread[];
const warps = [{ id: 'w1', name: 'Infra', color: 2 }] as Warp[];

const result: SearchResult = {
  explain: 'Messages containing “gateway” · active threads',
  indexing: null,
  totalHits: 3,
  groups: [
    {
      threadId: 't1',
      count: 2,
      hits: [
        { itemId: 'a', seq: 1, kind: 'user', snippet: 'deploy the \u0001gateway\u0002 now' },
        { itemId: 'b', seq: 2, kind: 'tool', tool: 'bash', snippet: 'kubectl \u0001gateway\u0002' },
      ],
    },
    {
      threadId: 't2',
      count: 1,
      hits: [{ itemId: 'c', seq: 9, kind: 'agent', snippet: 'old \u0001gateway\u0002 shard' }],
    },
  ],
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const openMatch = vi.fn();

const inert: ThreadRowControls = { menu() {}, actions: () => null, rename: () => undefined };

/** The sidebar's search box over its results, or the thread list when empty. */
function Sidebar({
  toolOutput,
  items,
  controls = inert,
}: {
  toolOutput: boolean;
  items: Thread[];
  controls?: ThreadRowControls;
}) {
  const [query, setQuery] = useState('');
  const box = useRef<HTMLInputElement>(null);
  const pane = useRef<SearchPaneHandle>(null);
  return (
    <>
      <SearchBox ref={box} pane={pane} query={query} setQuery={setQuery} shortcut="⌘⇧F" />
      {query.trim() ? (
        <SearchPane
          ref={pane}
          query={query}
          setQuery={setQuery}
          threads={items}
          warps={warps}
          toolOutput={toolOutput}
          controls={controls}
          openMatch={openMatch}
          clear={() => {
            setQuery('');
            box.current?.focus();
          }}
        />
      ) : (
        <nav aria-label="Threads" />
      )}
    </>
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function render(toolOutput = false, items = threads) {
  await act(async () => {
    root.render(<Sidebar toolOutput={toolOutput} items={items} />);
  });
}

function box() {
  return container.querySelector<HTMLInputElement>('input[aria-label="Search threads"]')!;
}

async function type(value: string) {
  const input = box();
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function settle() {
  await act(async () => new Promise((resolve) => setTimeout(resolve, 200)));
}

function hits() {
  return [...container.querySelectorAll<HTMLButtonElement>('.search-hit')];
}

function titleRows() {
  return [...container.querySelectorAll<HTMLButtonElement>('section[aria-label="Threads"] button')];
}

function press(target: Element, key: string) {
  return act(async () =>
    target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })),
  );
}

it('groups matches by thread with counts and highlighted snippets', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  await render();
  await type('gateway');
  await settle();

  expect(backend).toHaveBeenCalledTimes(1);
  expect(backend).toHaveBeenCalledWith('search_threads', {
    query: 'gateway',
    context: 12,
    sort: 'relevance',
  });
  const headers = [...container.querySelectorAll('.search-group-header')];
  expect(headers.map((header) => header.querySelector('.search-group-title')!.textContent)).toEqual(
    ['Gateway rollout', 'Shard repair'],
  );
  expect(headers.map((header) => header.querySelector('.count')!.textContent)).toEqual(['2', '1']);
  expect(hits()).toHaveLength(3);
  expect(hits()[1].querySelector('.search-hit-source')!.textContent).toBe('bash');
  expect(
    [...container.querySelectorAll('.search-hit mark')].map((mark) => mark.textContent),
  ).toEqual(['gateway', 'gateway', 'gateway']);
  expect(container.querySelector('.search-explain')!.textContent).toContain('gateway');

  await act(async () => headers[0].dispatchEvent(new MouseEvent('click', { bubbles: true })));
  expect(hits()).toHaveLength(1);
});

it('keeps only the newest response when an older one arrives late', async () => {
  let resolveSlow: (value: SearchResult) => void = () => {};
  vi.mocked(backend)
    .mockImplementationOnce(() => new Promise((resolve) => (resolveSlow = resolve)))
    .mockResolvedValueOnce({ ...result, groups: [result.groups[1]] });
  await render();
  await type('gate');
  await settle();
  await type('gateway shard');
  await settle();
  await act(async () => resolveSlow(result));

  expect(hits().map((hit) => hit.textContent)).toEqual(['Agentold gateway shard']);
});

it('lists title matches at once and message matches after the debounce', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  await render();
  expect(container.querySelector('nav[aria-label="Threads"]')).not.toBeNull();
  await type('GATEWAY');

  expect(container.querySelector('nav[aria-label="Threads"]')).toBeNull();
  expect(titleRows().map((row) => row.textContent)).toEqual([
    'Gateway rollout',
    'Old gateway notesRetired',
  ]);
  expect(titleRows()[0].querySelector('mark')!.textContent).toBe('Gateway');
  expect(backend).not.toHaveBeenCalled();
  expect(hits()).toHaveLength(0);
  expect(container.textContent).not.toContain('No matches');

  await settle();
  expect(backend).toHaveBeenCalledTimes(1);
  expect(hits()).toHaveLength(3);
  expect(titleRows()).toHaveLength(2);
});

it('says no matches only when neither titles nor messages match', async () => {
  vi.mocked(backend).mockResolvedValue({ ...result, groups: [] });
  await render();
  await type('gateway');
  await settle();
  expect(titleRows()).toHaveLength(2);
  expect(container.textContent).not.toContain('No matches');

  await type('absent');
  await settle();
  expect(container.querySelector('section[aria-label="Threads"]')).toBeNull();
  expect(container.textContent).toContain('No matches');
});

it('folds a long list of title matches behind a count', async () => {
  vi.mocked(backend).mockResolvedValue({ ...result, groups: [] });
  const many = Array.from(
    { length: 11 },
    (_, index) => ({ id: `m${index}`, title: `Gateway ${index}`, placement: 'active' }) as Thread,
  );
  await render(false, many);
  await type('gateway');
  expect(titleRows().filter((row) => row.dataset.matchThread)).toHaveLength(8);
  const more = titleRows().at(-1)!;
  expect(more.textContent).toBe('3 more');
  await act(async () => more.click());
  expect(titleRows()).toHaveLength(11);
});

it('opens results without closing them and moves through both sections from the box', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  await render();
  await type('gateway');
  await settle();

  await act(async () => hits()[1].dispatchEvent(new MouseEvent('click', { bubbles: true })));
  expect(openMatch).toHaveBeenLastCalledWith('t1', 'b');
  expect(hits()).toHaveLength(3);
  expect(hits()[1].getAttribute('aria-current')).toBe('true');

  // Rows run titles first, then messages: t1, t3, t1/a, t1/b, t2/c.
  await press(box(), 'ArrowUp');
  await press(box(), 'ArrowUp');
  await press(box(), 'Enter');
  expect(openMatch).toHaveBeenLastCalledWith('t3', undefined);
  expect(titleRows()[1].getAttribute('aria-current')).toBe('true');
  expect(hits()[1].hasAttribute('aria-current')).toBe(false);
  await press(box(), 'ArrowDown');
  await press(box(), 'ArrowDown');
  await press(box(), 'ArrowDown');
  await press(box(), 'ArrowDown');
  await press(box(), 'Enter');
  expect(openMatch).toHaveBeenLastCalledWith('t2', 'c');
  expect(hits()[2].getAttribute('aria-current')).toBe('true');

  // Keys also work with focus on a result.
  await press(hits()[2], 'ArrowUp');
  await press(hits()[2], 'Enter');
  expect(openMatch).toHaveBeenLastCalledWith('t1', 'b');
});

it('gives each thread row its sidebar menu, hover actions, and rename', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  const menu = vi.fn();
  const place = vi.fn();
  /** The sidebar with App's part played: a menu whose Rename… renames in the row. */
  function Controlled() {
    const [opened, setOpened] = useState<string>();
    const [renaming, setRenaming] = useState<string>();
    return (
      <>
        <Sidebar
          toolOutput={false}
          items={threads}
          controls={{
            menu(id, x, y) {
              menu(id, x, y);
              setOpened(id);
            },
            actions: (thread) => (
              <div className="thread-actions">
                <button
                  aria-label={`${thread.placement === 'retired' ? 'Activate' : 'Retire'} ${thread.title}`}
                  onClick={() => place(thread.id)}
                />
              </div>
            ),
            rename: (thread) =>
              renaming === thread.id ? <input aria-label="Thread name" /> : undefined,
          }}
        />
        {opened && (
          <button role="menuitem" onClick={() => setRenaming(opened)}>
            Rename…
          </button>
        )}
      </>
    );
  }
  await act(async () => root.render(<Controlled />));
  await type('gateway');
  await settle();
  const rightClick = (target: Element) =>
    act(async () => {
      target.dispatchEvent(
        new MouseEvent('contextmenu', {
          bubbles: true,
          cancelable: true,
          clientX: 12,
          clientY: 34,
        }),
      );
    });
  const rename = () =>
    act(async () => container.querySelector<HTMLButtonElement>('[role="menuitem"]')!.click());
  const field = () => [...container.querySelectorAll('input[aria-label="Thread name"]')];

  // A retired thread found by title offers what its Retired row offers.
  const retired = container.querySelector('[data-match-thread="t3"]')!;
  const event = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
  await act(async () => retired.dispatchEvent(event));
  expect(event.defaultPrevented).toBe(true);
  expect(menu).toHaveBeenLastCalledWith('t3', 0, 0);
  const activate = retired.parentElement!.querySelector<HTMLButtonElement>(
    '[aria-label="Activate Old gateway notes"]',
  )!;
  await act(async () => activate.click());
  expect(place).toHaveBeenLastCalledWith('t3');
  // Its keys are its own, not the result list's.
  await press(activate, 'Enter');
  expect(openMatch).not.toHaveBeenCalled();

  // A thread's row under Messages does too, and renames in place.
  const header = container.querySelector('.search-group .search-group-header')!;
  expect(
    header.parentElement!.querySelector('[aria-label="Retire Gateway rollout"]'),
  ).not.toBeNull();
  await rightClick(header);
  expect(menu).toHaveBeenLastCalledWith('t1', 12, 34);
  await rename();
  expect(field()).toHaveLength(1);
  expect(field()[0].closest('.search-group')).not.toBeNull();
  // The row being renamed neither folds nor opens on a click.
  await act(async () =>
    container
      .querySelector('.search-group .search-group-header')!
      .dispatchEvent(new MouseEvent('click', { bubbles: true })),
  );
  expect(hits()).toHaveLength(3);
  expect(openMatch).not.toHaveBeenCalled();

  // Renaming from the thread's title row puts the field there instead.
  await rightClick(container.querySelector('[data-match-thread="t1"]')!);
  await rename();
  expect(field()).toHaveLength(1);
  expect(field()[0].closest('section[aria-label="Threads"]')).not.toBeNull();
});

it('hands the menu the row it opened on, and keeps the buttons of a row whose move waits on a confirmation', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  const menu = vi.fn();
  await act(async () =>
    root.render(
      <Sidebar
        toolOutput={false}
        items={threads}
        controls={{ ...inert, menu, confirming: 't3' }}
      />,
    ),
  );
  await type('gateway');
  await settle();
  const row = container.querySelector('[data-match-thread="t3"]')!.closest('.search-thread-row')!;
  await act(async () =>
    row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })),
  );
  expect(menu).toHaveBeenLastCalledWith('t3', 0, 0, row);
  expect(row.hasAttribute('data-confirming')).toBe(true);
  expect(
    [...container.querySelectorAll('.search-thread-row[data-confirming]')].map(
      (each) => each.querySelector<HTMLElement>('[data-match-thread]')?.dataset.matchThread,
    ),
  ).toEqual(['t3']);
});

it('drops a thread’s matches when it is closed or deleted, and restores them if it returns', async () => {
  vi.mocked(backend).mockResolvedValue({
    ...result,
    groups: [result.groups[0], { threadId: 't2', count: 1, hits: [] }],
  });
  /** The sidebar whose row actions close a thread, as App's do for an unused one. */
  function Closing() {
    const [items, setItems] = useState(threads);
    return (
      <Sidebar
        toolOutput={false}
        items={items}
        controls={{
          ...inert,
          actions: (thread) => (
            <div className="thread-actions">
              <button
                aria-label={`Close ${thread.title}`}
                onClick={() => setItems((current) => current.filter((t) => t.id !== thread.id))}
              />
              <button
                aria-label={`Delete ${thread.title}`}
                onClick={() =>
                  setItems((current) =>
                    current.map((t) => (t.id === thread.id ? { ...t, deleted: true } : t)),
                  )
                }
              />
              <button
                aria-label="Refuse"
                onClick={() =>
                  setItems((current) => [...current.filter((t) => t.id !== 't2'), threads[1]])
                }
              />
            </div>
          ),
        }}
      />
    );
  }
  await act(async () => root.render(<Closing />));
  await type('kubectl');
  await settle();
  const groupTitles = () =>
    [...container.querySelectorAll('.search-thread-row .search-group-title')].map(
      (title) => title.textContent,
    );
  const click = (label: string) =>
    act(async () => container.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!.click());
  expect(groupTitles()).toEqual(['Gateway rollout', 'Shard repair']);

  // Closing the thread of a match without hits removes its row; a refused close restores it.
  await click('Close Shard repair');
  expect(groupTitles()).toEqual(['Gateway rollout']);
  await click('Refuse');
  expect(groupTitles()).toEqual(['Gateway rollout', 'Shard repair']);
  await click('Close Shard repair');

  // Deleting a thread removes its hits too, and the keys can no longer open them.
  await click('Delete Gateway rollout');
  expect(groupTitles()).toEqual([]);
  expect(hits()).toHaveLength(0);
  expect(container.textContent).toContain('No matches');
  await press(box(), 'ArrowDown');
  await press(box(), 'Enter');
  expect(openMatch).not.toHaveBeenCalled();
  expect(backend).toHaveBeenCalledTimes(1);
});

it('clears the box on Escape, then leaves it', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  await render();
  await type('gateway');
  await settle();
  box().focus();

  await press(box(), 'Escape');
  expect(box().value).toBe('');
  expect(container.querySelector('nav[aria-label="Threads"]')).not.toBeNull();
  expect(document.activeElement).toBe(box());

  await press(box(), 'Escape');
  expect(document.activeElement).not.toBe(box());

  await type('gateway');
  await settle();
  await press(hits()[0], 'Escape');
  expect(box().value).toBe('');
  expect(document.activeElement).toBe(box());
});

it('shows a parse error and the indexing progress instead of results', async () => {
  vi.mocked(backend).mockResolvedValue({
    explain: '',
    error: 'Add a word to search for alongside an exclusion',
    groups: [],
    indexing: 0.4,
  });
  await render();
  await type('-only');
  await settle();

  expect(container.querySelector('[role="alert"]')!.textContent).toContain('exclusion');
  expect(container.querySelector('[role="status"]')!.textContent).toContain('40%');
  expect(hits()).toHaveLength(0);
});

it('reruns the search while history is indexed, then stops', async () => {
  vi.mocked(backend)
    .mockResolvedValueOnce({ ...result, groups: [], indexing: 0.5 })
    .mockResolvedValue(result);
  await render();
  await type('gateway');
  await settle();
  expect(hits()).toHaveLength(0);
  expect(container.querySelector('[role="status"]')!.textContent).toContain('50%');

  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();
  expect(hits()).toHaveLength(3);
  expect(container.querySelector('[role="status"]')).toBeNull();
  const calls = vi.mocked(backend).mock.calls.length;
  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();
  expect(vi.mocked(backend).mock.calls).toHaveLength(calls);
});

it('reruns the search when the tool output setting changes', async () => {
  vi.mocked(backend).mockResolvedValue(result);
  await render();
  await type('gateway');
  await settle();
  expect(vi.mocked(backend)).toHaveBeenCalledTimes(1);

  await render(true);
  await settle();
  expect(vi.mocked(backend)).toHaveBeenCalledTimes(2);
});

const peerThreads = [
  ...threads,
  { id: 'p1', title: 'VM gateway', placement: 'active', host: 'vm' },
] as Thread[];

it('fills in an owner’s matches for its threads, by rank, with nothing shown while it is asked', async () => {
  let answer: (value: SearchResult) => void = () => {};
  vi.mocked(backend).mockImplementation((_method, params) => {
    if ((params as { host?: string }).host === 'vm') {
      return new Promise((resolve) => (answer = resolve as (value: SearchResult) => void));
    }
    return Promise.resolve({
      ...result,
      groups: [
        { ...result.groups[0], rank: -3 },
        { ...result.groups[1], rank: -1 },
        {
          threadId: 'p1',
          count: 1,
          rank: -2,
          hits: [{ itemId: 'held', seq: 1, kind: 'agent', snippet: 'held copy' }],
        },
      ],
      hosts: [{ host: 'vm', askable: true }],
    });
  });
  await render(false, peerThreads);
  await type('gateway');
  await settle();

  expect(backend).toHaveBeenCalledWith('search_threads', {
    query: 'gateway',
    context: 12,
    sort: 'relevance',
    host: 'vm',
    toolOutput: false,
  });
  expect(hits().map((hit) => hit.textContent)).toContain('Agentheld copy');
  expect(container.querySelectorAll('.search-status')).toHaveLength(0);

  await act(async () =>
    answer({
      explain: '',
      indexing: null,
      toolOutput: false,
      groups: [
        {
          threadId: 'p1',
          count: 4,
          rank: -4,
          hits: [{ itemId: 'old', seq: 1, kind: 'user', snippet: 'old \u0001gateway\u0002' }],
        },
      ],
    }),
  );
  expect(
    [...container.querySelectorAll('.search-group-header .search-group-title')].map(
      (title) => title.textContent,
    ),
  ).toEqual(['VM gateway', 'Gateway rollout', 'Shard repair']);
  expect(hits().map((hit) => hit.textContent)).not.toContain('Agentheld copy');
  expect(hits()[0].textContent).toBe('Youold gateway');
  expect(container.querySelector('.search-more')!.textContent).toContain('3 more');
});

it('names a host it could not ask, or that failed, in one muted line under the results', async () => {
  vi.mocked(backend).mockImplementation((_method, params) => {
    const host = (params as { host?: string }).host;
    if (host) return Promise.reject(new Error(`${host} did not answer a search within 10s`));
    return Promise.resolve({
      ...result,
      hosts: [
        { host: 'offline-host-id', askable: false },
        { host: 'vm', askable: true },
      ],
    });
  });
  await render(false, peerThreads);
  await type('gateway');
  await settle();

  const notes = [...container.querySelectorAll('.search-results > .search-status')];
  expect(notes).toHaveLength(1);
  expect(notes[0].className).toContain('muted');
  expect(notes[0].textContent).toBe('offline-, vm: partly searched');
  expect(container.querySelector('.search-results')!.lastElementChild).toBe(notes[0]);
  expect(hits()).toHaveLength(3);
});

const held: SearchResult = {
  ...result,
  groups: [
    {
      threadId: 'p1',
      count: 1,
      rank: -2,
      hits: [{ itemId: 'h1', seq: 1, kind: 'agent', snippet: 'held one' }],
    },
    {
      threadId: 'p2',
      count: 1,
      rank: -1,
      hits: [{ itemId: 'h2', seq: 1, kind: 'agent', snippet: 'held two' }],
    },
  ],
  hosts: [{ host: 'vm', askable: true }],
};
const twoPeerThreads = [
  ...peerThreads,
  { id: 'p2', title: 'VM shard', placement: 'active', host: 'vm' },
] as Thread[];

it('keeps the held hits an owner’s partial answer does not cover, and says so', async () => {
  vi.mocked(backend).mockImplementation((_method, params) =>
    Promise.resolve(
      (params as { host?: string }).host
        ? {
            explain: '',
            indexing: null,
            toolOutput: false,
            partial: { scanned: 10 },
            groups: [
              {
                threadId: 'p1',
                count: 2,
                rank: -3,
                hits: [{ itemId: 'o1', seq: 1, kind: 'user', snippet: 'owner one' }],
              },
            ],
          }
        : held,
    ),
  );
  await render(false, twoPeerThreads);
  await type('gateway');
  await settle();

  expect(hits().map((hit) => hit.textContent)).toEqual([
    'Youowner one',
    'Agentheld one',
    'Agentheld two',
  ]);
  expect(container.querySelector('.search-more')).toBeNull();
  expect(container.querySelector('.search-results')!.lastElementChild!.textContent).toBe(
    'vm: partly searched',
  );
});

it('trusts no owner answer that does not say whether it searched tool output', async () => {
  vi.mocked(backend).mockImplementation((_method, params) =>
    Promise.resolve(
      (params as { host?: string }).host
        ? {
            explain: '',
            indexing: null,
            groups: [
              {
                threadId: 'p1',
                count: 1,
                rank: -3,
                hits: [{ itemId: 'o1', seq: 1, kind: 'tool', tool: 'bash', snippet: 'output' }],
              },
            ],
          }
        : held,
    ),
  );
  await render(false, twoPeerThreads);
  await type('gateway');
  await settle();

  expect(hits().map((hit) => hit.textContent)).toEqual(['Agentheld one', 'Agentheld two']);
  expect(container.querySelector('.search-results')!.lastElementChild!.textContent).toBe(
    'vm: partly searched',
  );
});

it('asks an owner once while history is indexed and keeps its answer through each rerun', async () => {
  let answer: (value: SearchResult) => void = () => {};
  vi.mocked(backend).mockImplementation((_method, params) => {
    if ((params as { host?: string }).host) {
      return new Promise((resolve) => (answer = resolve as (value: SearchResult) => void));
    }
    return Promise.resolve({ ...held, indexing: 0.5 });
  });
  await render(false, twoPeerThreads);
  await type('gateway');
  await settle();
  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();

  const asked = () =>
    vi.mocked(backend).mock.calls.filter(([, params]) => (params as { host?: string }).host);
  expect(asked()).toHaveLength(1);
  await act(async () =>
    answer({
      explain: '',
      indexing: null,
      toolOutput: false,
      groups: [
        {
          threadId: 'p1',
          count: 1,
          rank: -3,
          hits: [{ itemId: 'o1', seq: 1, kind: 'user', snippet: 'owner one' }],
        },
      ],
    }),
  );
  expect(hits().map((hit) => hit.textContent)).toEqual(['Youowner one']);
  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();
  expect(asked()).toHaveLength(1);
  expect(hits().map((hit) => hit.textContent)).toEqual(['Youowner one']);
});

it('keeps an indexing owner’s matches in view while it is asked again', async () => {
  let asked = 0;
  vi.mocked(backend).mockImplementation((_method, params) => {
    if (!(params as { host?: string }).host)
      return Promise.resolve({ ...held, groups: [], indexing: 0.5 });
    asked += 1;
    if (asked > 1) return new Promise(() => {});
    return Promise.resolve({
      explain: '',
      indexing: 0.5,
      toolOutput: false,
      groups: [
        {
          threadId: 'p1',
          count: 1,
          rank: -3,
          hits: [{ itemId: 'o1', seq: 1, kind: 'user', snippet: 'owner one' }],
        },
      ],
    });
  });
  await render(false, twoPeerThreads);
  await type('gateway');
  await settle();
  expect(hits().map((hit) => hit.textContent)).toEqual(['Youowner one']);

  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();
  expect(asked).toBe(2);
  expect(hits().map((hit) => hit.textContent)).toEqual(['Youowner one']);
  expect(container.textContent).not.toContain('No matches');
});

it('ignores an owner’s group for a thread that another host owns here', async () => {
  vi.mocked(backend).mockImplementation((_method, params) =>
    Promise.resolve(
      (params as { host?: string }).host
        ? {
            explain: '',
            indexing: null,
            toolOutput: false,
            groups: [
              {
                threadId: 't1',
                count: 1,
                rank: -9,
                hits: [{ itemId: 'stale', seq: 1, kind: 'user', snippet: 'stale copy' }],
              },
            ],
          }
        : { ...result, hosts: [{ host: 'vm', askable: true }] },
    ),
  );
  await render(false, peerThreads);
  await type('gateway');
  await settle();

  expect(hits().map((hit) => hit.textContent)).not.toContain('Youstale copy');
  expect(hits()).toHaveLength(3);
});

it('does not ask a failed owner again while history is indexed', async () => {
  let asked = 0;
  vi.mocked(backend).mockImplementation((_method, params) => {
    if (!(params as { host?: string }).host) return Promise.resolve({ ...held, indexing: 0.5 });
    asked += 1;
    return Promise.reject(new Error('vm did not answer a search within 10s'));
  });
  await render(false, twoPeerThreads);
  await type('gateway');
  await settle();
  await act(async () => new Promise((resolve) => setTimeout(resolve, INDEXING_REFRESH_MS)));
  await settle();

  expect(asked).toBe(1);
  expect(container.querySelector('.search-results')!.lastElementChild!.textContent).toBe(
    'vm: partly searched',
  );
});

it('keeps the keyboard on the chosen match when an owner’s answer moves the rows', async () => {
  let answer: (value: SearchResult) => void = () => {};
  vi.mocked(backend).mockImplementation((_method, params) => {
    if ((params as { host?: string }).host) {
      return new Promise((resolve) => (answer = resolve as (value: SearchResult) => void));
    }
    return Promise.resolve({
      ...result,
      groups: [
        { ...result.groups[0], rank: -3 },
        { ...result.groups[1], rank: -1 },
      ],
      hosts: [{ host: 'vm', askable: true }],
    });
  });
  await render(false, peerThreads);
  await type('gateway');
  await settle();
  for (let step = 0; step < 4; step += 1) await press(box(), 'ArrowDown');
  expect(container.querySelector('[data-active]')!.textContent).toContain('kubectl');

  await act(async () =>
    answer({
      explain: '',
      indexing: null,
      toolOutput: false,
      groups: [
        {
          threadId: 'p1',
          count: 1,
          rank: -9,
          hits: [{ itemId: 'o1', seq: 1, kind: 'user', snippet: 'owner one' }],
        },
      ],
    }),
  );
  expect(hits()[0].textContent).toBe('Youowner one');
  await press(box(), 'Enter');
  expect(openMatch).toHaveBeenCalledWith('t1', 'b');
});

it('says no matches only once every owner asked has answered', async () => {
  let answer: (value: SearchResult) => void = () => {};
  vi.mocked(backend).mockImplementation((_method, params) => {
    if ((params as { host?: string }).host) {
      return new Promise((resolve) => (answer = resolve as (value: SearchResult) => void));
    }
    return Promise.resolve({ ...result, groups: [], hosts: [{ host: 'vm', askable: true }] });
  });
  await render(false, peerThreads);
  await type('zzz');
  await settle();
  expect(container.textContent).not.toContain('No matches');

  await act(async () =>
    answer({
      explain: '',
      indexing: null,
      toolOutput: false,
      groups: [
        {
          threadId: 'p1',
          count: 1,
          rank: -1,
          hits: [{ itemId: 'o1', seq: 1, kind: 'user', snippet: 'owner zzz' }],
        },
      ],
    }),
  );
  expect(hits().map((hit) => hit.textContent)).toEqual(['Youowner zzz']);
  expect(container.textContent).not.toContain('No matches');
});
