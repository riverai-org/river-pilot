// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { briefSearchableBody } from '../src/briefHtml';
import { BriefList } from '../src/BriefList';
import { resetBriefStateForTest } from '../src/briefState';
import { rememberSavedPlan, resetPlanStoreForTest, type PlanIndex } from '../src/planStore';
import type { Artifact, PlanSummary, Thread, Warp } from '../src/types';

const eventListeners = vi.hoisted(() => new Map<string, Set<() => void>>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, cb: () => void) => {
    const set = eventListeners.get(name) ?? new Set();
    set.add(cb);
    eventListeners.set(name, set);
    return () => set.delete(cb);
  }),
}));
vi.mock('../src/api', () => ({
  workflow: vi.fn(async () => ({})),
  isLinkError: () => false,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.mocked(workflow).mockReset();
  vi.mocked(workflow).mockResolvedValue({});
  localStorage.clear();
  resetBriefStateForTest();
  resetPlanStoreForTest();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const thread = (id: string, title: string, warp: string | null) =>
  ({ id, title, status: 'idle', warp }) as unknown as Thread;

const summaryOf = (
  id: string,
  threadId: string,
  title: string,
  summary: string,
  at: string,
  options: { unread?: boolean; archived?: boolean; revision?: number } = {},
): PlanSummary => ({
  id,
  threadId,
  kind: 'brief',
  title,
  summary,
  revision: options.revision ?? 1,
  at,
  createdAt: at,
  unread: options.unread,
  archived: options.archived,
});

const index: PlanIndex = {
  threads: [thread('chief', 'Brief captain', 'w1'), thread('infra', 'Cluster watch', 'w2')],
  warps: [
    { id: 'w1', name: 'Staff', color: 2 } as Warp,
    { id: 'w2', name: 'Fabrics', color: 4 } as Warp,
  ],
  plans: [
    summaryOf(
      'b-md',
      'chief',
      'Hourly status',
      'Morning summary for leadership',
      '2026-12-07T09:00:00Z',
      { unread: true },
    ),
    summaryOf(
      'b-html',
      'infra',
      'GPU fabric report',
      'Telemetry snapshot',
      '2026-12-07T10:00:00Z',
      { unread: true },
    ),
    summaryOf('b-prose', 'chief', 'Weekly roadmap', 'Planning notes', '2026-12-07T08:00:00Z', {
      unread: false,
    }),
  ],
};

const bodies: Record<string, Artifact> = {
  'b-md': {
    id: 'b-md',
    threadId: 'chief',
    kind: 'brief',
    title: 'Hourly status',
    summary: 'Morning summary for leadership',
    text: '# Morning\n\nAll InfiniBand rails passed burn-in with zero packet drops.',
    revision: 1,
    state: 'active',
    at: '2026-12-07T09:00:00Z',
  },
  'b-html': {
    id: 'b-html',
    threadId: 'infra',
    kind: 'brief',
    title: 'GPU fabric report',
    summary: 'Telemetry snapshot',
    text: '# GPU fabric report',
    html: `<!doctype html><html><head><style>
      :root { --acc-bdr: #334455; --ink-2: #123456; }
      .fabric-card { border-color: var(--acc-bdr); }
    </style><script>const hiddenToken = "script-only-secret";</script></head>
    <body><main>
      <h1>Fabric Health</h1>
      <p>Observed <strong>NVLink</strong> throughput at 98.7%.</p>
      <table><tr><td>rack-04</td><td>rack-09</td></tr></table>
      <svg><defs><linearGradient id="defs-only-token"/></defs><text>p99-latency-ok</text></svg>
    </main></body></html>`,
    revision: 1,
    state: 'active',
    at: '2026-12-07T10:00:00Z',
  },
  'b-prose': {
    id: 'b-prose',
    threadId: 'chief',
    kind: 'brief',
    title: 'Weekly roadmap',
    summary: 'Planning notes',
    text: 'We reviewed the quarterly architecture queue and finalized zero-downtime rollout steps.',
    revision: 1,
    state: 'active',
    at: '2026-12-07T08:00:00Z',
  },
};

const titles = () =>
  [...container.querySelectorAll('.file-list-entry .brief-title')].map((cell) => cell.textContent);

function setSearch(value: string) {
  const input = container.querySelector<HTMLInputElement>('input[type="search"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return input;
}

describe('BriefList full-text search', () => {
  it('strips style, script, defs, and markup from HTML briefs without false positives', () => {
    const plain = briefSearchableBody(bodies['b-html']);
    expect(plain).toContain('Fabric Health');
    expect(plain).toContain('NVLink throughput');
    expect(plain).toContain('rack-04 rack-09');
    expect(plain).toContain('p99-latency-ok');
    expect(plain).not.toContain('--acc-bdr');
    expect(plain).not.toContain('fabric-card');
    expect(plain).not.toContain('script-only-secret');
    expect(plain).not.toContain('defs-only-token');
  });

  it('filters across title, summary, thread, warp, and prefetched Markdown/HTML bodies without CSS or fuzzy false positives', async () => {
    vi.mocked(workflow).mockImplementation(async (_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        return bodies[id] ?? null;
      }
      return {};
    });

    act(() => {
      root.render(
        <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });
    expect(titles()).toEqual(['GPU fabric report', 'Hourly status', 'Weekly roadmap']);

    // Search a term present only in the Rich HTML brief body -> triggers prefetch and matches once loaded.
    setSearch('nvlink');
    await vi.waitFor(() => {
      expect(titles()).toEqual(['GPU fabric report']);
    });

    // Multi-word query combining warp name + body text.
    setSearch('fabrics p99-latency-ok');
    expect(titles()).toEqual(['GPU fabric report']);

    // CSS custom property inside <style> and JS token inside <script> must NOT match.
    setSearch('--acc-bdr');
    expect(titles()).toEqual([]);
    setSearch('script-only-secret');
    expect(titles()).toEqual([]);

    // Word absent from all briefs must NOT fuzzy-subsequence match long prose
    // ("quarterly ... queue ... zero-downtime" contains q-u-a-r-t-z in order).
    setSearch('quartz');
    expect(titles()).toEqual([]);

    // Body text inside Markdown brief matches case-insensitively.
    setSearch('infiniband burn-in');
    expect(titles()).toEqual(['Hourly status']);

    // Summary, thread title, and warp name all match.
    setSearch('leadership');
    expect(titles()).toEqual(['Hourly status']);
    setSearch('Cluster watch');
    expect(titles()).toEqual(['GPU fabric report']);

    // Escape clears non-empty query.
    const input = container.querySelector<HTMLInputElement>('input[type="search"]')!;
    act(() => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(input.value).toBe('');
    expect(titles()).toEqual(['GPU fabric report', 'Hourly status', 'Weekly roadmap']);
  });

  it('preserves query across hidden toggle (open -> Back) and scopes bulk actions strictly to visible search results', async () => {
    // Pre-seed bodies in planStore cache so body search is synchronous.
    for (const artifact of Object.values(bodies)) {
      rememberSavedPlan(artifact);
    }
    vi.mocked(workflow).mockImplementation(async (_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        return bodies[id] ?? null;
      }
      return {};
    });

    act(() => {
      root.render(
        <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Select Weekly roadmap before filtering.
    const roadmapCheck = container.querySelector<HTMLInputElement>(
      'input[aria-label="Select Weekly roadmap"]',
    )!;
    act(() => roadmapCheck.click());

    // Filter down to GPU fabric report via body text.
    setSearch('nvlink');
    await vi.waitFor(() => {
      expect(titles()).toEqual(['GPU fabric report']);
    });

    // Simulate opening the brief in-place (`hidden={true}`) and clicking Back (`hidden={false}`).
    act(() => {
      root.render(
        <BriefList
          index={index}
          error=""
          retry={vi.fn()}
          threadId="chief"
          hidden={true}
          open={vi.fn()}
        />,
      );
    });
    act(() => {
      root.render(
        <BriefList
          index={index}
          error=""
          retry={vi.fn()}
          threadId="chief"
          hidden={false}
          open={vi.fn()}
        />,
      );
    });
    expect(container.querySelector<HTMLInputElement>('input[type="search"]')!.value).toBe('nvlink');
    expect(titles()).toEqual(['GPU fabric report']);

    // Select all visible results (only GPU fabric report) and Archive -> Weekly roadmap must NOT be archived!
    const selectAll = container.querySelector<HTMLInputElement>('input[aria-label="Select all"]')!;
    act(() => selectAll.click());
    expect(container.querySelector('.brief-bulk-count')?.textContent).toBe('1 selected');

    vi.mocked(workflow).mockClear();
    const archiveBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.brief-bulk-button'),
    ].find((btn) => btn.textContent === 'Archive')!;
    await act(async () => archiveBtn.click());

    expect(workflow).toHaveBeenCalledWith('infra', 'set_brief_state', {
      id: 'b-html',
      archived: true,
    });
    expect(workflow).not.toHaveBeenCalledWith(
      'chief',
      'set_brief_state',
      expect.objectContaining({ id: 'b-prose' }),
    );
  });

  it('indexes brief bodies returned inline by legacy daemons without the plan operation', async () => {
    vi.mocked(workflow).mockImplementation(async (_threadId, method) => {
      if (method === 'plan') {
        throw new Error('Unknown River Pilot operation: plan');
      }
      return {};
    });

    const legacyIndex: PlanIndex = {
      threads: index.threads,
      warps: index.warps,
      plans: [
        {
          ...index.plans[0],
          text: '# Legacy Markdown\n\nContains legacy-zircon-needle in body.',
        } as unknown as PlanSummary,
        {
          ...index.plans[1],
          text: '<!doctype html><html><head><style>:root{--acc-bdr:#111}</style></head><body><p>Legacy HTML topaz-signal</p></body></html>',
        } as unknown as PlanSummary,
      ],
    };

    act(() => {
      root.render(
        <BriefList index={legacyIndex} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    setSearch('legacy-zircon-needle');
    expect(titles()).toEqual(['Hourly status']);

    setSearch('topaz-signal');
    expect(titles()).toEqual(['GPU fabric report']);

    setSearch('--acc-bdr');
    expect(titles()).toEqual([]);
  });

  it('searches across more than 512 briefs without evicting active results or refetch looping', async () => {
    const count = 520;
    const manyPlans: PlanSummary[] = [];
    const fetchCounts = new Map<string, number>();
    for (let i = 0; i < count; i++) {
      const id = `brief-${String(i).padStart(3, '0')}`;
      manyPlans.push(
        summaryOf(
          id,
          'chief',
          `Brief ${i}`,
          '',
          `2026-12-07T00:${String(i % 60).padStart(2, '0')}:00Z`,
        ),
      );
    }
    vi.mocked(workflow).mockImplementation(async (_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        fetchCounts.set(id, (fetchCounts.get(id) ?? 0) + 1);
        return {
          id,
          threadId: 'chief',
          kind: 'brief',
          title: `Brief ${id}`,
          summary: '',
          text:
            id === 'brief-000' || id === 'brief-519'
              ? `Body with needle-520 in ${id}`
              : `Plain body ${id}`,
          revision: 1,
          state: 'active',
          at: '2026-12-07T00:00:00Z',
        } satisfies Artifact;
      }
      return {};
    });

    const bigIndex: PlanIndex = {
      threads: [thread('chief', 'Brief captain', 'w1')],
      warps: [{ id: 'w1', name: 'Staff', color: 2 } as Warp],
      plans: manyPlans,
    };

    act(() => {
      root.render(
        <BriefList index={bigIndex} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    setSearch('needle-520');
    await vi.waitFor(
      () => {
        expect(titles()).toHaveLength(2);
      },
      { timeout: 5000 },
    );
    expect(titles()).toEqual(expect.arrayContaining(['Brief 0', 'Brief 519']));
    // Let any stray microtasks settle, then verify no brief was fetched more than once.
    await act(async () => void (await new Promise((done) => setTimeout(done, 40))));
    for (const [, calls] of fetchCounts) {
      expect(calls).toBe(1);
    }
  });

  it('applies !exclusion tokens against bodies on metadata hits and negative-only queries', async () => {
    for (const artifact of Object.values(bodies)) {
      rememberSavedPlan(artifact);
    }
    act(() => {
      root.render(
        <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Title matches "report", but body contains "NVLink" -> excluded by "!nvlink".
    setSearch('report !nvlink');
    expect(titles()).toEqual([]);

    // Negative-only "!nvlink" keeps the two briefs whose bodies lack "nvlink" and excludes GPU fabric report.
    setSearch('!nvlink');
    expect(titles()).toEqual(['Hourly status', 'Weekly roadmap']);

    // OR queries (`a | b`) match briefs containing either token in their body.
    setSearch('infiniband | zero-downtime');
    expect(titles()).toEqual(['Hourly status', 'Weekly roadmap']);

    // OR with negation (`!nvlink | report`) preserves a brief titled "GPU fabric report"
    // even though its body contains "nvlink", because the `report` branch holds.
    setSearch('!nvlink | report');
    expect(titles()).toEqual(['GPU fabric report', 'Hourly status', 'Weekly roadmap']);

    // Anchored prefix (`^report`) must NOT match a brief titled "GPU fabric report"
    // even once its body is loaded.
    setSearch('^report');
    expect(titles()).toEqual([]);
    setSearch('^fabric');
    expect(titles()).toEqual(['GPU fabric report']);
  });

  it('completes queued body fetches even after switching filters mid-search', async () => {
    const resolvers = new Map<string, (value: Artifact) => void>();
    const withArchived: PlanIndex = {
      ...index,
      plans: [
        ...index.plans,
        summaryOf('b-arch', 'chief', 'Archived brief', 'Old note', '2026-12-01T00:00:00Z', {
          archived: true,
        }),
      ],
    };
    vi.mocked(workflow).mockImplementation((_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        return new Promise<Artifact>((resolve) => {
          resolvers.set(id, resolve);
        });
      }
      return Promise.resolve({});
    });

    act(() => {
      root.render(
        <BriefList index={withArchived} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Start searching in All: b-md and b-html enter in-flight (concurrency 2), b-prose stays queued.
    setSearch('zero-downtime');
    await vi.waitFor(() => {
      expect(resolvers.size).toBe(2);
    });

    // Switch to Archived and back to All while b-prose is still queued.
    const archivedBtn = container.querySelector<HTMLButtonElement>('button.brief-archive-toggle')!;
    act(() => archivedBtn.click());
    act(() => archivedBtn.click());

    // Resolve all fetches as they arrive; b-prose must NOT have been dropped.
    await act(async () => {
      for (const [id, resolve] of [...resolvers]) {
        resolvers.delete(id);
        resolve(
          bodies[id] ?? {
            id,
            threadId: 'chief',
            kind: 'brief',
            title: 'Archived brief',
            summary: '',
            text: 'Old body',
            revision: 1,
            state: 'active',
            at: '2026-12-01T00:00:00Z',
          },
        );
      }
    });
    await vi.waitFor(() => {
      expect(resolvers.size).toBeGreaterThan(0);
    });
    await act(async () => {
      for (const [id, resolve] of [...resolvers]) {
        resolvers.delete(id);
        resolve(
          bodies[id] ?? {
            id,
            threadId: 'chief',
            kind: 'brief',
            title: 'Archived brief',
            summary: '',
            text: 'Old body',
            revision: 1,
            state: 'active',
            at: '2026-12-01T00:00:00Z',
          },
        );
      }
    });

    await vi.waitFor(() => {
      expect(titles()).toEqual(['Weekly roadmap']);
    });
  });

  it('falls back to a single full plans fetch for multiple queued legacy briefs without disabling modern owners', async () => {
    let modernPlanCalls = 0;
    let fullPlansCalls = 0;
    const legacyBodies: Record<string, Artifact> = {
      ...bodies,
      'b-legacy-1': {
        id: 'b-legacy-1',
        threadId: 'infra',
        kind: 'brief',
        title: 'Legacy one',
        summary: '',
        text: 'Legacy first body with ruby-token',
        revision: 1,
        state: 'active',
        at: '2026-12-07T07:00:00Z',
      },
      'b-legacy-2': {
        id: 'b-legacy-2',
        threadId: 'infra',
        kind: 'brief',
        title: 'Legacy two',
        summary: '',
        text: 'Legacy second body with sapphire-token',
        revision: 1,
        state: 'active',
        at: '2026-12-07T06:00:00Z',
      },
      'b-legacy-3': {
        id: 'b-legacy-3',
        threadId: 'infra',
        kind: 'brief',
        title: 'Legacy three',
        summary: '',
        text: 'Legacy third body with emerald-token',
        revision: 1,
        state: 'active',
        at: '2026-12-07T05:00:00Z',
      },
    };
    const mixedIndex: PlanIndex = {
      ...index,
      plans: [
        ...index.plans,
        summaryOf('b-legacy-1', 'infra', 'Legacy one', '', '2026-12-07T07:00:00Z'),
        summaryOf('b-legacy-2', 'infra', 'Legacy two', '', '2026-12-07T06:00:00Z'),
        summaryOf('b-legacy-3', 'infra', 'Legacy three', '', '2026-12-07T05:00:00Z'),
      ],
    };
    vi.mocked(workflow).mockImplementation(async (_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        if (id === 'b-html' || id.startsWith('b-legacy-')) {
          throw new Error('Unknown River Pilot operation: plan');
        }
        modernPlanCalls += 1;
        return legacyBodies[id] ?? null;
      }
      if (method === 'plans') {
        fullPlansCalls += 1;
        return { plans: Object.values(legacyBodies) };
      }
      return {};
    });

    act(() => {
      root.render(
        <BriefList index={mixedIndex} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Search matches a queued legacy brief via a SINGLE full `plans` fetch (not N fetches).
    setSearch('emerald-token');
    await vi.waitFor(() => {
      expect(titles()).toEqual(['Legacy three']);
    });
    await act(async () => void (await new Promise((done) => setTimeout(done, 40))));
    expect(fullPlansCalls).toBe(1);

    // Modern owner's brief still fetches normally via `plan` and matches.
    setSearch('infiniband');
    await vi.waitFor(() => {
      expect(titles()).toEqual(['Hourly status']);
    });
    expect(modernPlanCalls).toBeGreaterThan(0);
    expect(fullPlansCalls).toBe(1);
  });

  it('retries failed body prefetches automatically after river-pilot-resync', async () => {
    let online = false;
    vi.mocked(workflow).mockImplementation(async (_threadId, method, input) => {
      if (method === 'plan') {
        if (!online) throw new Error('host unreachable');
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        return bodies[id] ?? null;
      }
      return {};
    });

    act(() => {
      root.render(
        <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Offline search fails to fetch bodies, so no match yet.
    setSearch('nvlink');
    await act(async () => void (await new Promise((done) => setTimeout(done, 40))));
    expect(titles()).toEqual([]);

    // Link recovers and emits `river-pilot-resync` -> retries missing bodies without clearing search.
    online = true;
    await act(async () => {
      for (const listener of eventListeners.get('river-pilot-resync') ?? []) listener();
    });
    await vi.waitFor(() => {
      expect(titles()).toEqual(['GPU fabric report']);
    });
  });

  it('upgrades an already in-flight idle prefetch to legacy fallback when search starts', async () => {
    let rejectInFlight!: (error: Error) => void;
    vi.mocked(workflow).mockImplementation((_threadId, method) => {
      if (method === 'plan') {
        return new Promise<Artifact>((_resolve, reject) => {
          rejectInFlight = reject;
        });
      }
      if (method === 'plans') {
        return Promise.resolve({ plans: [bodies['b-html']] });
      }
      return Promise.resolve({});
    });

    // Simulate RecordPane starting an idle prefetch (allowLegacyFallback omitted/false).
    const { prefetchBriefs } = await import('../src/planStore');
    prefetchBriefs([{ id: 'b-html', revision: 1, threadId: 'infra' }]);

    const singleLegacyIndex: PlanIndex = {
      threads: [thread('infra', 'Cluster watch', 'w2')],
      warps: [{ id: 'w2', name: 'Fabrics', color: 4 } as Warp],
      plans: [index.plans[1]],
    };
    act(() => {
      root.render(
        <BriefList
          index={singleLegacyIndex}
          error=""
          retry={vi.fn()}
          threadId="infra"
          open={vi.fn()}
        />,
      );
    });

    // User begins searching while the idle prefetch is still in flight.
    setSearch('nvlink');
    expect(titles()).toEqual([]);

    // The in-flight `plan` call fails with Unknown operation -> must upgrade to legacy `plans` fallback!
    await act(async () => {
      rejectInFlight(new Error('Unknown River Pilot operation: plan'));
    });

    await vi.waitFor(() => {
      expect(titles()).toEqual(['GPU fabric report']);
    });
  });

  it('requeues a newer revision requested while an older revision fetch is still in flight', async () => {
    const pending: Array<(artifact: Artifact) => void> = [];
    vi.mocked(workflow).mockImplementation((_threadId, method) => {
      if (method === 'plan') {
        return new Promise<Artifact>((resolve) => {
          pending.push(resolve);
        });
      }
      return Promise.resolve({});
    });

    const rev1Index: PlanIndex = {
      threads: [thread('chief', 'Brief captain', 'w1')],
      warps: [{ id: 'w1', name: 'Staff', color: 2 } as Warp],
      plans: [
        summaryOf('b-md', 'chief', 'Hourly status', 'Morning summary', '2026-12-07T09:00:00Z', {
          revision: 1,
        }),
      ],
    };
    act(() => {
      root.render(
        <BriefList index={rev1Index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Start searching while revision 1 fetch is in flight.
    setSearch('rev2-only-needle');
    await vi.waitFor(() => {
      expect(pending).toHaveLength(1);
    });

    // Summary advances to revision 2 before revision 1 resolves.
    const rev2Index: PlanIndex = {
      ...rev1Index,
      plans: [
        summaryOf('b-md', 'chief', 'Hourly status', 'Morning summary', '2026-12-07T09:05:00Z', {
          revision: 2,
        }),
      ],
    };
    act(() => {
      root.render(
        <BriefList index={rev2Index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Resolve the stale revision-1 fetch -> store must automatically requeue revision 2!
    await act(async () => {
      pending.shift()!({ ...bodies['b-md'], revision: 1 });
    });
    await vi.waitFor(() => {
      expect(pending).toHaveLength(1);
    });

    // Resolve revision 2 containing the needle -> brief matches.
    await act(async () => {
      pending.shift()!({
        ...bodies['b-md'],
        revision: 2,
        text: '# Updated\n\nContains rev2-only-needle now.',
      });
    });
    await vi.waitFor(() => {
      expect(titles()).toEqual(['Hourly status']);
    });
  });

  it('holds back briefs with unloaded bodies on !exclusion queries until bodies finish loading', async () => {
    const resolvers = new Map<string, (artifact: Artifact) => void>();
    vi.mocked(workflow).mockImplementation((_threadId, method, input) => {
      if (method === 'plan') {
        const id = String((input as { id?: string } | undefined)?.id ?? '');
        return new Promise<Artifact>((resolve) => {
          resolvers.set(id, resolve);
        });
      }
      return Promise.resolve({});
    });

    act(() => {
      root.render(
        <BriefList index={index} error="" retry={vi.fn()} threadId="chief" open={vi.fn()} />,
      );
    });

    // Typing "!nvlink" before bodies load must NOT include unloaded briefs (fail closed).
    setSearch('!nvlink');
    expect(titles()).toEqual([]);

    // Resolve b-html (contains nvlink -> stays excluded) and b-md (no nvlink -> appears!).
    await vi.waitFor(() => {
      expect(resolvers.size).toBe(2);
    });
    await act(async () => {
      for (const [id, resolve] of [...resolvers]) {
        resolvers.delete(id);
        resolve(bodies[id]);
      }
    });
    await vi.waitFor(() => {
      expect(titles()).toContain('Hourly status');
    });
    expect(titles()).not.toContain('GPU fabric report');

    // Resolve the remaining b-prose -> appears as well.
    await vi.waitFor(() => {
      expect(resolvers.has('b-prose')).toBe(true);
    });
    await act(async () => {
      resolvers.get('b-prose')!(bodies['b-prose']);
    });
    await vi.waitFor(() => {
      expect(titles()).toEqual(['Hourly status', 'Weekly roadmap']);
    });
  });

  it('keeps unreachable legacy briefs retryable instead of caching null when plans returns partial hosts', async () => {
    let peerOnline = false;
    vi.mocked(workflow).mockImplementation(async (_threadId, method) => {
      if (method === 'plan') {
        throw new Error('Unknown River Pilot operation: plan');
      }
      if (method === 'plans') {
        return peerOnline
          ? { plans: [bodies['b-html']] }
          : { plans: [], unreachable: [{ name: 'peer-legacy', error: 'timeout' }] };
      }
      return {};
    });

    const singleLegacyIndex: PlanIndex = {
      threads: [thread('infra', 'Cluster watch', 'w2')],
      warps: [{ id: 'w2', name: 'Fabrics', color: 4 } as Warp],
      plans: [index.plans[1]],
    };
    act(() => {
      root.render(
        <BriefList
          index={singleLegacyIndex}
          error=""
          retry={vi.fn()}
          threadId="infra"
          open={vi.fn()}
        />,
      );
    });

    // While peer-legacy is unreachable, the partial `plans` reply must not cache `null`.
    setSearch('nvlink');
    await act(async () => void (await new Promise((done) => setTimeout(done, 40))));
    expect(titles()).toEqual([]);

    // Once peer-legacy recovers and resync fires, the brief retries and matches.
    peerOnline = true;
    await act(async () => {
      for (const listener of eventListeners.get('river-pilot-resync') ?? []) listener();
    });
    await vi.waitFor(() => {
      expect(titles()).toEqual(['GPU fabric report']);
    });
  });
});
