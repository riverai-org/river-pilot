// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Item } from '../src/types';

const markdownRenders = new Map<string, number>();

vi.mock('../src/Markdown', async (original) => {
  const mod = await original<typeof import('../src/Markdown')>();
  return {
    ...mod,
    Markdown: (props: { text: string }) => {
      markdownRenders.set(props.text, (markdownRenders.get(props.text) ?? 0) + 1);
      return <div data-testid="md">{props.text}</div>;
    },
  };
});

import { Transcript } from '../src/ThreadChat';
import { ToolOutputLoader } from '../src/Trace';
import { createWorkGrouper, groupWork } from '../src/WorkBlock';
import { createPeerGrouper, groupPeers } from '../src/peerRows';
import { collapseUpdates, createUpdateCollapser } from '../src/transcriptView';
import {
  cachedToolOutput,
  clearToolOutputCache,
  createTranscriptCache,
  fetchToolOutput,
  needsToolOutput,
} from '../src/transcripts';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeItem(id: string, kind: Item['kind'], patch: Partial<Item> = {}): Item {
  return {
    id,
    threadId: 'thread-1',
    kind,
    state: 'complete',
    text: `${kind}:${id}`,
    ...patch,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('incremental transcript grouping & collapsing', () => {
  it('reuses settled prefix WorkRun, PeerRow, and CollapsedSpan references while streaming', () => {
    const workGrouper = createWorkGrouper();
    const peerGrouper = createPeerGrouper();
    const collapser = createUpdateCollapser();

    const base: Item[] = [
      makeItem('u1', 'user', { text: 'Do task' }),
      makeItem('t1', 'tool', { tool: { name: 'bash', arguments: { command: 'ls' } }, text: '' }),
      makeItem('r1', 'reasoning', { text: 'Thinking' }),
      makeItem('p1', 'peer', { from: 'peer-a', text: 'Done' }),
      makeItem('a1', 'assistant', { text: 'First reply' }),
      makeItem('u2', 'user', { text: 'Next task' }),
      makeItem('t2', 'tool', {
        tool: { name: 'read_file', arguments: { path: 'a.ts' } },
        text: '',
      }),
      makeItem('a2', 'assistant', { state: 'running', text: 'Streaming' }),
    ];

    const entries1 = peerGrouper(workGrouper(base, true));
    const rows1 = collapser(entries1, true);

    const updated = [...base.slice(0, -1), { ...base[base.length - 1], text: 'Streaming more!' }];
    const entries2 = peerGrouper(workGrouper(updated, true));
    const rows2 = collapser(entries2, true);

    expect(entries2).toEqual(groupPeers(groupWork(updated, true)));
    expect(rows2).toEqual(collapseUpdates(entries2, true));

    // Every settled prefix entry and collapsed span keeps its exact object reference.
    expect(entries2[1]).toBe(entries1[1]);
    expect(entries2[2]).toBe(entries1[2]);
    expect(rows2[1]).toBe(rows1[1]);
    expect(rows2[4]).toBe(rows1[4]);
  });

  it.each(['create_plan', 'create_brief'] as const)(
    'rebuilds open span when a running %s completes into a visible document card',
    (toolName) => {
      const workGrouper = createWorkGrouper();
      const peerGrouper = createPeerGrouper();
      const collapser = createUpdateCollapser();

      const docOutput = JSON.stringify({ id: 'doc-1', title: 'Doc', summary: 'Summary' });
      const user = makeItem('u1', 'user', { text: 'Write doc' });
      const bash = makeItem('t1', 'tool', {
        text: '',
        tool: { name: 'bash', arguments: { command: 'ls' } },
      });
      const runningDoc = makeItem('doc-call', 'tool', {
        state: 'running',
        text: '',
        tool: { name: toolName, arguments: {} },
      });
      const completedDoc = makeItem('doc-call', 'tool', {
        state: 'complete',
        text: '',
        tool: { name: toolName, arguments: {}, output: docOutput },
      });

      const beforeItems = [user, bash, runningDoc];
      const beforeEntries = peerGrouper(workGrouper(beforeItems, true));
      const beforeRows = collapser(beforeEntries, true);
      expect(beforeRows).toEqual(collapseUpdates(beforeEntries, true));

      const afterItems = [user, bash, completedDoc];
      const afterEntries = peerGrouper(workGrouper(afterItems, false));
      const afterRows = collapser(afterEntries, false);
      expect(afterEntries).toEqual(groupPeers(groupWork(afterItems, false)));
      expect(afterRows).toEqual(collapseUpdates(afterEntries, false));

      // The collapsed span must contain only `bash`, never a duplicate stale running `doc-call`.
      expect(afterRows).toHaveLength(3);
      expect(afterRows[1].kind).toBe('collapsed');
      if (afterRows[1].kind === 'collapsed') {
        const spanItemIds = afterRows[1].entries.flatMap((e) =>
          e.kind === 'work' || e.kind === 'peers' ? e.items.map((i) => i.id) : [e.id],
        );
        expect(spanItemIds).toEqual(['t1']);
        expect(afterRows[1].events).toBe(1);
        expect(afterRows[1].active).toBe(false);
      }
      expect(afterRows[2]).toBe(completedDoc);
    },
  );

  it('matches reference groupWork/groupPeers/collapseUpdates across 200 random transcript mutations', () => {
    const workGrouper = createWorkGrouper();
    const peerGrouper = createPeerGrouper();
    const collapser = createUpdateCollapser();

    let seed = 0x5eed1234;
    const nextRand = () => {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      return seed / 0x100000000;
    };
    const pick = <T,>(list: readonly T[]) => list[Math.floor(nextRand() * list.length)];

    let items: Item[] = [];
    let counter = 0;

    const randomItem = (): Item => {
      const id = `i-${++counter}`;
      const kind = pick(['user', 'assistant', 'tool', 'reasoning', 'peer', 'compaction'] as const);
      const state = pick(['complete', 'running', 'pending'] as const);
      if (kind === 'tool') {
        const name = pick(['bash', 'read_file', 'edit_file', 'create_plan', 'create_brief']);
        const output =
          state === 'complete' && (name === 'create_plan' || name === 'create_brief')
            ? JSON.stringify({ id: `doc-${counter}`, title: 'Doc', summary: 'Summary' })
            : undefined;
        return makeItem(id, 'tool', {
          state,
          text: '',
          tool: { name, arguments: {}, ...(output ? { output } : {}) },
        });
      }
      if (kind === 'peer') {
        return makeItem(id, 'peer', {
          state,
          from: pick(['peer-1', 'peer-2']),
          text: pick(['hello', 'hello world', 'other']),
        });
      }
      if (kind === 'assistant') {
        return makeItem(id, 'assistant', {
          state,
          display: pick(['reply', 'background', undefined]),
          text: pick(['', 'hi', 'some reply text']),
        });
      }
      return makeItem(id, kind, { state, text: `msg ${counter}` });
    };

    for (let step = 0; step < 200; step++) {
      const op = nextRand();
      if (items.length === 0 || op < 0.4) {
        items = [...items, randomItem()];
      } else if (op < 0.7) {
        // Mutate the last item (streaming token / state transition, including doc completion).
        const last = items[items.length - 1];
        const nextState = pick(['complete', 'running', 'pending'] as const);
        const nextTool =
          last.kind === 'tool' &&
          last.tool &&
          (last.tool.name === 'create_plan' || last.tool.name === 'create_brief')
            ? {
                ...last.tool,
                output:
                  nextState === 'complete'
                    ? JSON.stringify({ id: `doc-${last.id}`, title: 'Doc', summary: 'Summary' })
                    : undefined,
              }
            : last.tool;
        items = [
          ...items.slice(0, -1),
          {
            ...last,
            text: `${last.text}!`,
            state: nextState,
            ...(nextTool ? { tool: nextTool } : {}),
          },
        ];
      } else if (op < 0.85) {
        // Prepend earlier history page.
        items = [randomItem(), ...items];
      } else {
        // Remove a middle item.
        const idx = Math.floor(nextRand() * items.length);
        items = [...items.slice(0, idx), ...items.slice(idx + 1)];
      }

      const running = nextRand() < 0.5;
      const busy = running || nextRand() < 0.3;

      const incWork = workGrouper(items, running);
      const refWork = groupWork(items, running);
      expect(incWork).toEqual(refWork);

      const incEntries = peerGrouper(incWork);
      const refEntries = groupPeers(refWork);
      expect(incEntries).toEqual(refEntries);

      // An idle thread may still run a tool call, so it is live.
      const live = busy || nextRand() < 0.5;
      const incRows = collapser(incEntries, busy, live);
      const refRows = collapseUpdates(refEntries, busy, live);
      expect(incRows).toEqual(refRows);
    }
  });
});

describe('Transcript row memoization & lazy tool output', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    markdownRenders.clear();
    clearToolOutputCache();
    globalThis.ResizeObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    clearToolOutputCache();
  });

  it('does not re-render 99 settled items when streaming tokens into item #100', async () => {
    const settled: Item[] = [];
    for (let i = 0; i < 33; i++) {
      settled.push(makeItem(`u-${i}`, 'user', { seq: i * 3 + 1, text: `prompt-${i}` }));
      settled.push(
        makeItem(`t-${i}`, 'tool', {
          seq: i * 3 + 2,
          text: '',
          tool: { name: 'bash', arguments: { command: `echo ${i}` }, outputBytes: 128 },
        }),
      );
      settled.push(makeItem(`a-${i}`, 'assistant', { seq: i * 3 + 3, text: `settled-reply-${i}` }));
    }
    const streaming: Item = makeItem('a-live', 'assistant', {
      seq: 100,
      state: 'running',
      text: 'token-0',
    });

    const openDocument = vi.fn();
    const fail = vi.fn();
    const fork = vi.fn();

    const renderItems = (items: Item[]) =>
      act(async () => {
        root.render(
          <Transcript
            cwd="/repo"
            threadId="thread-1"
            status="running"
            items={items}
            openDocument={openDocument}
            fail={fail}
            fork={fork}
          />,
        );
      });

    await renderItems([...settled, streaming]);
    expect(markdownRenders.get('settled-reply-0')).toBe(1);
    expect(markdownRenders.get('settled-reply-32')).toBe(1);
    expect(markdownRenders.get('token-0')).toBe(1);

    markdownRenders.clear();

    // Stream 10 tokens onto item #100 while keeping settled item references unchanged.
    for (let tok = 1; tok <= 10; tok++) {
      await renderItems([...settled, { ...streaming, text: `token-${tok}` }]);
    }

    for (let i = 0; i < 33; i++) {
      expect(markdownRenders.get(`settled-reply-${i}`)).toBeUndefined();
      expect(markdownRenders.get(`prompt-${i}`)).toBeUndefined();
    }
    for (let tok = 1; tok <= 10; tok++) {
      expect(markdownRenders.get(`token-${tok}`)).toBe(1);
    }
  });

  it('lazy-fetches lean tool output on expand, caches it, and handles errors + inline fallback', async () => {
    const bashDeferred = deferred<string>();
    const readDeferred = deferred<string>();
    let failReadOnce = true;

    const loader = vi.fn(async (_threadId: string, itemId: string) => {
      if (itemId === 'bash-lean') return bashDeferred.promise;
      if (itemId === 'read-lean') {
        if (failReadOnce) {
          failReadOnce = false;
          throw new Error('offline');
        }
        return readDeferred.promise;
      }
      return '';
    });

    const items: Item[] = [
      makeItem('u-1', 'user', { seq: 1, text: 'Run tools' }),
      makeItem('bash-lean', 'tool', {
        seq: 2,
        text: '',
        tool: {
          name: 'bash',
          arguments: { command: 'cargo test' },
          outputBytes: 2048,
          exitCode: 0,
        },
      }),
      makeItem('read-lean', 'tool', {
        seq: 3,
        text: '',
        tool: {
          name: 'read_file',
          arguments: { path: 'src/lib.rs' },
          outputBytes: 1024,
        },
      }),
      makeItem('old-inline', 'tool', {
        seq: 4,
        text: '',
        tool: {
          name: 'search',
          arguments: { query: 'foo' },
          output: 'inline from older daemon',
        },
      }),
      makeItem('a-1', 'assistant', { seq: 5, text: 'All done.' }),
    ];

    const openDocument = vi.fn();
    const fail = vi.fn();
    const fork = vi.fn();

    await act(async () => {
      root.render(
        <ToolOutputLoader.Provider value={loader}>
          <Transcript
            cwd="/repo"
            threadId="thread-1"
            status="idle"
            items={items}
            openDocument={openDocument}
            fail={fail}
            fork={fork}
          />
        </ToolOutputLoader.Provider>,
      );
    });

    // Collapsed by default: zero lazy fetches!
    expect(loader).not.toHaveBeenCalled();

    // Expand CollapsedUpdates span.
    const spanDetails = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
    expect(spanDetails).toBeTruthy();
    await act(async () => {
      spanDetails.open = true;
      spanDetails.dispatchEvent(new Event('toggle'));
    });

    // RunBlock mounts immediately and fetches bash-lean; collapsed ToolGroup does NOT fetch read-lean yet.
    expect(loader).toHaveBeenCalledTimes(1);
    expect(loader).toHaveBeenCalledWith('thread-1', 'bash-lean');
    expect(container.textContent).toContain('Loading output…');

    await act(async () => {
      bashDeferred.resolve('test result: ok. 42 passed');
    });
    expect(container.querySelector('.run-output')?.textContent).toContain(
      'test result: ok. 42 passed',
    );
    expect(cachedToolOutput(items[1])).toBe('test result: ok. 42 passed');

    // Open ToolGroup and expand read-lean ToolLine -> first attempt errors, Retry succeeds.
    const readDetails = container.querySelector<HTMLDetailsElement>(
      'details.tool-line[data-call-id="read-lean"]',
    )!;
    expect(readDetails).toBeTruthy();
    await act(async () => {
      readDetails.open = true;
      readDetails.dispatchEvent(new Event('toggle'));
    });
    expect(loader).toHaveBeenCalledWith('thread-1', 'read-lean');
    expect(container.textContent).toContain('Output unavailable.');

    const retryBtn = [...readDetails.querySelectorAll('button')].find(
      (btn) => btn.textContent === 'Retry',
    )!;
    await act(async () => {
      retryBtn.click();
    });
    await act(async () => {
      readDeferred.resolve('pub fn answer() -> u32 { 42 }');
    });
    expect(readDetails.textContent).toContain('pub fn answer() -> u32 { 42 }');

    // Old-daemon inline tool renders without ever calling loader.
    const inlineDetails = container.querySelector<HTMLDetailsElement>(
      'details.tool-line[data-call-id="old-inline"]',
    )!;
    await act(async () => {
      inlineDetails.open = true;
      inlineDetails.dispatchEvent(new Event('toggle'));
    });
    expect(inlineDetails.textContent).toContain('inline from older daemon');
    expect(loader).not.toHaveBeenCalledWith('thread-1', 'old-inline');

    // Collapse and re-expand CollapsedUpdates: bash-lean hits LRU cache with zero extra fetch.
    const callsBeforeReopen = loader.mock.calls.length;
    await act(async () => {
      spanDetails.open = false;
      spanDetails.dispatchEvent(new Event('toggle'));
    });
    await act(async () => {
      spanDetails.open = true;
      spanDetails.dispatchEvent(new Event('toggle'));
    });
    expect(loader).toHaveBeenCalledTimes(callsBeforeReopen);
    expect(container.querySelector('.run-output')?.textContent).toContain(
      'test result: ok. 42 passed',
    );
  });

  it('deduplicates concurrent tool output fetches and preserves loaded output across lean refreshes', async () => {
    const leanItem = makeItem('tool-1', 'tool', {
      seq: 1,
      text: '',
      tool: { name: 'bash', arguments: { command: 'ls' }, outputBytes: 500 },
    });
    expect(needsToolOutput(leanItem)).toBe(true);

    const inflight = deferred<string>();
    const fetcher = vi.fn(() => inflight.promise);
    const p1 = fetchToolOutput(leanItem, fetcher);
    const p2 = fetchToolOutput(leanItem, fetcher);
    expect(fetcher).toHaveBeenCalledTimes(1);
    inflight.resolve('deduped output');
    expect(await Promise.all([p1, p2])).toEqual(['deduped output', 'deduped output']);

    // Second fetch returns synchronously from cache without invoking fetcher again.
    expect(await fetchToolOutput(leanItem, fetcher)).toBe('deduped output');
    expect(fetcher).toHaveBeenCalledTimes(1);

    // Transcript cache preserves already-loaded tool.output when a lean page refreshes the thread.
    let call = 0;
    const cache = createTranscriptCache(async (threadId) => {
      call += 1;
      if (call === 1) {
        return {
          threadId,
          before: null,
          items: [
            makeItem('tool-1', 'tool', {
              seq: 1,
              text: 'full',
              tool: { name: 'bash', arguments: { command: 'ls' }, output: 'already loaded' },
            }),
          ],
        };
      }
      return {
        threadId,
        before: null,
        items: [leanItem],
      };
    });
    const unsub = cache.subscribe('thread-1', () => {});
    await cache.ensure('thread-1');
    expect(cache.get('thread-1').items[0].tool?.output).toBe('already loaded');

    cache.reread(['thread-1'], true);
    await vi.waitFor(() => expect(call).toBe(2));
    expect(cache.get('thread-1').items[0].tool?.output).toBe('already loaded');
    unsub();
  });

  it('restores PR navigation links on lean PR tool calls whose URL came only from output', async () => {
    const watchDeferred = deferred<string>();
    const loader = vi.fn(async (_threadId: string, itemId: string) => {
      if (itemId === 'watch-no-prurl') return watchDeferred.promise;
      if (itemId === 'status-with-prurl') {
        return JSON.stringify({ pr: { url: 'https://github.com/acme/repo/pull/138' } });
      }
      return '';
    });

    const items: Item[] = [
      makeItem('u-pr', 'user', { seq: 1, text: 'Check PRs' }),
      makeItem('status-with-prurl', 'tool', {
        seq: 2,
        text: '',
        tool: {
          name: 'pr_status',
          arguments: {},
          outputBytes: 1200,
          prUrl: 'https://github.com/acme/repo/pull/138',
        },
      }),
      makeItem('watch-no-prurl', 'tool', {
        seq: 3,
        text: '',
        tool: {
          name: 'watch_pr',
          arguments: {},
          outputBytes: 1400,
        },
      }),
      makeItem('a-pr', 'assistant', { seq: 4, text: 'Checked.' }),
    ];

    await act(async () => {
      root.render(
        <ToolOutputLoader.Provider value={loader}>
          <Transcript
            cwd="/repo"
            threadId="thread-1"
            status="idle"
            items={items}
            openDocument={vi.fn()}
            fail={vi.fn()}
            fork={vi.fn()}
          />
        </ToolOutputLoader.Provider>,
      );
    });

    const spanDetails = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
    await act(async () => {
      spanDetails.open = true;
      spanDetails.dispatchEvent(new Event('toggle'));
    });

    // Preserved `tool.prUrl` renders the PR navigation link immediately with zero fetches.
    const statusRow = container.querySelector('[data-call-id="status-with-prurl"]')!;
    const statusLink = statusRow.querySelector<HTMLAnchorElement>('a.pr-tool-link')!;
    expect(statusLink).toBeTruthy();
    expect(statusLink.href).toBe('https://github.com/acme/repo/pull/138');
    expect(statusLink.textContent).toBe('PR #138');
    expect(loader).not.toHaveBeenCalled();

    // Expanding a lean PR tool without `tool.prUrl` fetches its output and promotes it to a PR link.
    const watchDetails = container.querySelector<HTMLDetailsElement>(
      'details.tool-line[data-call-id="watch-no-prurl"]',
    )!;
    await act(async () => {
      watchDetails.open = true;
      watchDetails.dispatchEvent(new Event('toggle'));
    });
    expect(loader).toHaveBeenCalledWith('thread-1', 'watch-no-prurl');

    await act(async () => {
      watchDeferred.resolve(
        JSON.stringify({ url: 'https://github.com/acme/repo/pull/139', state: 'OPEN' }),
      );
    });

    const watchRow = container.querySelector('[data-call-id="watch-no-prurl"]')!;
    const watchLink = watchRow.querySelector<HTMLAnchorElement>('a.pr-tool-link')!;
    expect(watchLink).toBeTruthy();
    expect(watchLink.href).toBe('https://github.com/acme/repo/pull/139');
    expect(watchLink.textContent).toBe('PR #139');
    expect(watchRow.textContent).toContain('"state":"OPEN"');
  });

  it('does not repopulate tool output cache when cleared while a fetch is pending', async () => {
    const leanItem = makeItem('tool-pending', 'tool', {
      seq: 1,
      text: '',
      tool: { name: 'bash', arguments: { command: 'ls' }, outputBytes: 512 },
    });

    const pendingThread = deferred<string>();
    const p1 = fetchToolOutput(leanItem, () => pendingThread.promise);
    clearToolOutputCache('thread-1');
    pendingThread.resolve('stale output after delete');
    expect(await p1).toBe('stale output after delete');
    expect(cachedToolOutput(leanItem)).toBeUndefined();

    const pendingReset = deferred<string>();
    const p2 = fetchToolOutput(leanItem, () => pendingReset.promise);
    clearToolOutputCache();
    pendingReset.resolve('stale output after reset');
    expect(await p2).toBe('stale output after reset');
    expect(cachedToolOutput(leanItem)).toBeUndefined();
  });
});
