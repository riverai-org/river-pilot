// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { RepoUrls } from '../src/githubRepositories';
import { DaemonCapabilities } from '../src/hooks';
import {
  clearThreadPrsForTest,
  countPrFilters,
  filterPrEntries,
  formatShortAge,
  isSafeHttpUrl,
  prVisualState,
  type ThreadPrsReply,
} from '../src/mentionedPrs';
import { openLink } from '../src/openLink';
import { RecordPane } from '../src/RecordPane';
import { ThreadPrsPane } from '../src/ThreadPrsPane';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => ({})) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(async () => {}) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn(),
  act: vi.fn(async () => ({})),
  isLinkError: () => false,
}));
vi.mock('../src/openLink', () => ({
  openLink: vi.fn(async () => {}),
}));
vi.mock('../src/clipboard', () => ({
  copyText: vi.fn(async () => {}),
}));

const mockedWorkflow = vi.mocked(workflow);
const mockedOpenLink = vi.mocked(openLink);

const baseThread: Thread = {
  id: 't-storage',
  title: 'Storage WAL & sync audit',
  cwd: '/repo',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  rev: 1,
};

function sampleReply(): ThreadPrsReply {
  const now = new Date().toISOString();
  return {
    repoUrl: 'https://github.com/acme/app',
    owned: [
      {
        url: 'https://github.com/acme/app/pull/418',
        owner: 'acme',
        repo: 'app',
        number: 418,
        owned: true,
        lastMentionedAt: now,
        mentionCount: 1,
        mentions: [
          { itemId: 'm1', at: now, kind: 'assistant', snippet: 'Owned PR #418 is green.' },
        ],
        pr: {
          id: 'https://github.com/acme/app/pull/418',
          threadId: 't-storage',
          url: 'https://github.com/acme/app/pull/418',
          number: 418,
          title: 'Set WAL synchronous=NORMAL on store init',
          state: 'OPEN',
          isDraft: false,
          headRefName: 'rp/wal-sync',
          headRefOid: 'abc1234',
          baseRefName: 'main',
          checks: 'passed',
          checkDetails: [
            {
              name: 'cargo-clippy',
              state: 'passed',
              link: 'https://github.com/acme/app/actions/runs/1',
            },
          ],
          reviewDecision: 'REVIEW_REQUIRED',
          mergeable: 'MERGEABLE',
          mergedAt: null,
          lastCheckedAt: now,
          error: null,
        },
        cachedAt: now,
        needsRefresh: false,
      },
    ],
    mentioned: [
      {
        url: 'https://github.com/acme/infra/pull/92',
        owner: 'acme',
        repo: 'infra',
        number: 92,
        owned: false,
        lastMentionedAt: now,
        mentionCount: 2,
        mentions: [
          { itemId: 'm3', at: now, kind: 'assistant', snippet: 'Watching acme/infra#92 soak run.' },
          { itemId: 'm2', at: now, kind: 'user', snippet: 'Does it depend on acme/infra#92?' },
        ],
        pr: undefined,
        needsRefresh: true,
      },
      {
        url: 'https://github.com/acme/app/pull/412',
        owner: 'acme',
        repo: 'app',
        number: 412,
        owned: false,
        lastMentionedAt: now,
        mentionCount: 1,
        mentions: [{ itemId: 'm2', at: now, kind: 'assistant', snippet: '#412 already merged.' }],
        pr: {
          id: 'https://github.com/acme/app/pull/412',
          threadId: '',
          url: 'https://github.com/acme/app/pull/412',
          number: 412,
          title: 'Persist deferred replica cursors',
          state: 'MERGED',
          isDraft: false,
          headRefName: 'rp/cursors',
          headRefOid: 'def5678',
          baseRefName: 'main',
          checks: 'passed',
          reviewDecision: 'APPROVED',
          mergeable: 'UNKNOWN',
          mergedAt: now,
          lastCheckedAt: now,
          error: null,
        },
        cachedAt: now,
        needsRefresh: false,
      },
      {
        url: 'https://github.com/acme/app/pull/700',
        owner: 'acme',
        repo: 'app',
        number: 700,
        owned: false,
        lastMentionedAt: now,
        mentionCount: 1,
        mentions: [{ itemId: 'm1', at: now, kind: 'user', snippet: 'Also check issue #700.' }],
        pr: undefined,
        needsRefresh: true,
      },
    ],
    totalMentioned: 3,
    hasMore: false,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  if (typeof CSS === 'undefined' || !CSS.escape) {
    vi.stubGlobal('CSS', { escape: (v: string) => v.replace(/["\\]/g, '\\$&') });
  }
  localStorage.clear();
  clearThreadPrsForTest();
  mockedWorkflow.mockReset();
  mockedOpenLink.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

describe('mentionedPrs helpers', () => {
  it('validates external URLs strictly to http/https', () => {
    expect(isSafeHttpUrl('https://github.com/acme/app/pull/418')).toBe(true);
    expect(isSafeHttpUrl('http://localhost:8080/pr')).toBe(true);
    expect(isSafeHttpUrl('javascript:alert(1)')).toBe(false);
    expect(isSafeHttpUrl('data:text/html,hi')).toBe(false);
    expect(isSafeHttpUrl('file:///etc/passwd')).toBe(false);
    expect(isSafeHttpUrl('')).toBe(false);
  });

  it('counts and filters PR entries across states', () => {
    const reply = sampleReply();
    const counts = countPrFilters(reply);
    // Counts verified PRs only so `all === open + merged + closed` always holds.
    expect(counts).toEqual({ all: 2, open: 1, merged: 1, closed: 0 });
    // Specific state filters return only matching verified PRs (no unhydrated or unavailable noise).
    expect(filterPrEntries(reply.mentioned, 'merged').map((e) => e.number)).toEqual([412]);
    expect(filterPrEntries(reply.owned, 'merged')).toEqual([]);
    expect(filterPrEntries([{ ...reply.mentioned[0], unavailable: true }], 'all')).toEqual([]);
    expect(prVisualState(reply.owned[0])).toBe('open');
    expect(prVisualState(reply.mentioned[1])).toBe('merged');
    expect(prVisualState(reply.mentioned[0])).toBe('unknown');
  });

  it('formats short ages cleanly', () => {
    const now = Date.parse('2026-12-09T21:00:00Z');
    expect(formatShortAge('2026-12-09T20:59:40Z', now)).toBe('just now');
    expect(formatShortAge('2026-12-09T20:55:00Z', now)).toBe('5m ago');
    expect(formatShortAge('2026-12-09T18:00:00Z', now)).toBe('3h ago');
    expect(formatShortAge('2026-12-07T21:00:00Z', now)).toBe('2d ago');
  });
});

describe('ThreadPrsPane', () => {
  it('hydrates only uncached mentioned PRs, drops notPr items, separates Owned vs Mentioned, and supports click/cmd-click/jump/multi-mention', async () => {
    const reply = sampleReply();
    const onJump = vi.fn();
    mockedWorkflow.mockImplementation(async (_tid, operation, input) => {
      if (operation === 'thread_prs') return reply;
      if (operation === 'pr_preview') {
        const url = (input as { url?: string })?.url;
        if (url === 'https://github.com/acme/infra/pull/92') {
          return {
            pr: {
              id: url,
              url,
              number: 92,
              title: 'Update soak-test PVC mount options',
              state: 'OPEN',
              isDraft: false,
              headRefName: 'infra/soak-pvc',
              headRefOid: '999aaaa',
              baseRefName: 'main',
              checks: 'pending',
              checkDetails: [
                {
                  name: 'soak-dryrun',
                  state: 'pending',
                  link: 'https://github.com/acme/infra/actions/runs/9',
                },
              ],
              reviewDecision: 'APPROVED',
              mergeable: 'MERGEABLE',
              mergedAt: null,
            },
            checkedAt: new Date().toISOString(),
          };
        }
        if (url === 'https://github.com/acme/app/pull/700') {
          return { notPr: true, checkedAt: new Date().toISOString() };
        }
      }
      return {};
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active onJumpToMention={onJump} fail={vi.fn()} />
        </DaemonCapabilities>,
      );
    });
    // Flush lazy hydration promises
    await act(async () => {
      await Promise.resolve();
    });

    // Fresh MERGED PR #412 should NOT have triggered pr_preview
    const previewUrls = mockedWorkflow.mock.calls
      .filter(([, op]) => op === 'pr_preview')
      .map(([, , input]) => (input as { url?: string })?.url);
    expect(previewUrls).toContain('https://github.com/acme/infra/pull/92');
    expect(previewUrls).toContain('https://github.com/acme/app/pull/700');
    expect(previewUrls).not.toContain('https://github.com/acme/app/pull/412');

    // #700 (notPr) was removed cleanly
    expect(container.textContent).not.toContain('#700');
    expect(container.textContent).toContain('Owned by this thread');
    expect(container.textContent).toContain('Mentioned recently');

    // Initially #418 (Owned) is selected -> shows Detach button
    const inspector = container.querySelector('.thread-prs-inspector')!;
    expect(inspector.textContent).toContain('Owned by this thread');
    expect(inspector.textContent).toContain('Detach');

    // Regular click on infra#92 selects it in inspector and hides Detach (strictly non-owned)
    const infraRow = container.querySelector<HTMLElement>(
      '[role="option"][data-pr-url="https://github.com/acme/infra/pull/92"]',
    )!;
    await act(async () => {
      infraRow.click();
    });
    expect(inspector.textContent).toContain('Mentioned in thread · not owned');
    expect(inspector.textContent).toContain('Update soak-test PVC mount options');
    expect(inspector.textContent).not.toContain('Detach');
    expect(inspector.textContent).toContain('2 mentions · 1/2');

    // No buttons are nested inside role="option" (axe nested-interactive)
    for (const option of container.querySelectorAll('[role="option"]')) {
      expect(option.querySelector('button')).toBeNull();
    }

    // Enter on a row's Jump button does NOT get hijacked by the listbox to open GitHub
    const rowJumpBtn = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Jump to mention of PR #92"]',
    )!;
    mockedOpenLink.mockClear();
    await act(async () => {
      rowJumpBtn.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Enter' }));
    });
    expect(mockedOpenLink).not.toHaveBeenCalled();

    // Cycle to older mention and click Jump to mention
    const olderBtn = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Older mention"]',
    )!;
    await act(async () => {
      olderBtn.click();
    });
    expect(inspector.textContent).toContain('2 mentions · 2/2');

    const jumpBtn = [...inspector.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('Jump to mention'),
    )!;
    await act(async () => {
      jumpBtn.click();
    });
    expect(onJump).toHaveBeenCalledWith('t-storage', 'm2');

    // Ctrl-click (Linux/Win) opens GitHub directly without mutating ownership
    const mergedRow = container.querySelector<HTMLElement>(
      '[role="option"][data-pr-url="https://github.com/acme/app/pull/412"]',
    )!;
    await act(async () => {
      mergedRow.dispatchEvent(new MouseEvent('click', { bubbles: true, ctrlKey: true }));
    });
    expect(mockedOpenLink).toHaveBeenCalledWith(
      'https://github.com/acme/app/pull/412',
      expect.objectContaining({ externalBrowser: true }),
    );

    // Forced refresh skips already-MERGED PRs
    mockedWorkflow.mockClear();
    const refreshBtn = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh pull request statuses"]',
    )!;
    await act(async () => {
      refreshBtn.click();
      await Promise.resolve();
      await Promise.resolve();
    });
    const refreshedPreviewUrls = mockedWorkflow.mock.calls
      .filter(([, op]) => op === 'pr_preview')
      .map(([, , input]) => (input as { url?: string })?.url);
    expect(refreshedPreviewUrls).not.toContain('https://github.com/acme/app/pull/412');

    // Keyboard navigation: Home/ArrowDown moves selection, j jumps to mention, Enter opens GitHub
    const listbox = container.querySelector<HTMLElement>('[role="listbox"]')!;
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Home' }));
    });
    expect(inspector.textContent).toContain('Owned by this thread');
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'ArrowDown' }));
    });
    expect(inspector.textContent).toContain('Update soak-test PVC mount options');
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'j' }));
    });
    expect(onJump).toHaveBeenLastCalledWith('t-storage', 'm3');
    mockedOpenLink.mockClear();
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Enter' }));
    });
    expect(mockedOpenLink).toHaveBeenCalledWith(
      'https://github.com/acme/infra/pull/92',
      expect.anything(),
    );

    // Filter to Merged -> hides open PRs
    const mergedSeg = [...container.querySelectorAll<HTMLButtonElement>('.thread-prs-seg')].find(
      (b) => b.textContent?.startsWith('Merged'),
    )!;
    await act(async () => {
      mergedSeg.click();
    });
    expect(container.querySelectorAll('[role="option"]').length).toBe(1);
    expect(container.querySelector('[role="option"]')?.getAttribute('data-pr-url')).toBe(
      'https://github.com/acme/app/pull/412',
    );
  });

  it('keeps hydration errors out of raw UI text and preserves pending limit increases while a read is in flight', async () => {
    let resolveFirst: ((value: ThreadPrsReply) => void) | undefined;
    let calls = 0;
    const baseReply: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/app',
      owned: [],
      mentioned: [
        {
          url: 'https://github.com/acme/app/pull/555',
          owner: 'acme',
          repo: 'app',
          number: 555,
          owned: false,
          mentionCount: 1,
          mentions: [{ itemId: 'm1', kind: 'user', snippet: 'Check #555' }],
          needsRefresh: true,
        },
      ],
      totalMentioned: 20,
      hasMore: true,
    };

    mockedWorkflow.mockImplementation((_tid, operation, input) => {
      if (operation === 'thread_prs') {
        calls += 1;
        if (calls === 1) {
          return new Promise<ThreadPrsReply>((resolve) => {
            resolveFirst = resolve;
          });
        }
        return Promise.resolve({ ...baseReply, hasMore: false });
      }
      if (operation === 'pr_preview') {
        return Promise.reject(new Error('SECRET_INTERNAL_STDERR_STACK'));
      }
      void input;
      return Promise.resolve({});
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
    });

    // Trigger a higher-limit read while the first read is still in flight
    const { refreshThreadPrs } = await import('../src/mentionedPrs');
    refreshThreadPrs(baseThread.id, { limit: 30, hydrate: false });

    await act(async () => {
      resolveFirst?.(baseReply);
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    // Pending limit=30 read must have been replayed once the first read settled
    const limits = mockedWorkflow.mock.calls
      .filter(([, op]) => op === 'thread_prs')
      .map(([, , input]) => (input as { limit?: number })?.limit);
    expect(limits).toContain(30);

    // Raw stderr/stack string must NEVER render in the UI, and transient failure collapses quietly.
    expect(container.textContent).not.toContain('SECRET_INTERNAL_STDERR_STACK');
    expect(container.textContent).toContain('1 unavailable right now');
    expect(container.querySelector('.thread-prs-inspector')).toBeNull();
  });

  it('refills the page when notPr hydration empties the first page and keeps pagination/refresh visible while hasMore is true', async () => {
    let threadPrsCalls = 0;
    const firstPage: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/app',
      owned: [],
      mentioned: [
        {
          url: 'https://github.com/acme/app/pull/701',
          owner: 'acme',
          repo: 'app',
          number: 701,
          owned: false,
          mentionCount: 1,
          mentions: [{ itemId: 'm1', kind: 'user', snippet: 'Issue #701' }],
          needsRefresh: true,
        },
      ],
      totalMentioned: 2,
      hasMore: true,
    };
    const refilledPage: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/app',
      owned: [],
      mentioned: [
        {
          url: 'https://github.com/acme/app/pull/412',
          owner: 'acme',
          repo: 'app',
          number: 412,
          owned: false,
          mentionCount: 1,
          mentions: [{ itemId: 'm0', kind: 'assistant', snippet: 'Merged #412' }],
          pr: {
            id: 'https://github.com/acme/app/pull/412',
            url: 'https://github.com/acme/app/pull/412',
            number: 412,
            title: 'Older real PR uncovered after notPr refill',
            state: 'MERGED',
            isDraft: false,
            headRefName: 'rp/older',
            headRefOid: 'abc123',
            baseRefName: 'main',
            checks: 'passed',
            reviewDecision: 'APPROVED',
            mergeable: 'UNKNOWN',
            mergedAt: '2026-12-09T19:00:00Z',
            threadId: '',
            lastCheckedAt: '2026-12-09T20:00:00Z',
            error: null,
          },
          cachedAt: '2026-12-09T20:00:00Z',
          needsRefresh: false,
        },
      ],
      totalMentioned: 1,
      hasMore: false,
    };

    mockedWorkflow.mockImplementation((_tid, operation, input) => {
      if (operation === 'thread_prs') {
        threadPrsCalls += 1;
        return Promise.resolve(threadPrsCalls === 1 ? firstPage : refilledPage);
      }
      if (operation === 'pr_preview') {
        const url = (input as { url?: string })?.url;
        if (url === 'https://github.com/acme/app/pull/701') {
          return Promise.resolve({ notPr: true });
        }
      }
      return Promise.resolve({});
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(threadPrsCalls).toBeGreaterThanOrEqual(2);
    expect(container.textContent).toContain('Older real PR uncovered after notPr refill');
    expect(container.textContent).not.toContain('#701');
    // Verify `pr_preview` routed with `baseThread.id` (same host as `thread_prs`), never empty `''`.
    const previewCall = mockedWorkflow.mock.calls.find(([, op]) => op === 'pr_preview');
    expect(previewCall?.[0]).toBe(baseThread.id);

    // Defense-in-depth: even if a disconnected/switching host returns the same `notPr` page on
    // refill at limit=15, the client strips known `notPr` entries and advances `limit` to 30
    // instead of looping at limit=15.
    clearThreadPrsForTest();
    mockedWorkflow.mockReset();
    const seenLimits: number[] = [];
    mockedWorkflow.mockImplementation((_tid, operation, input) => {
      if (operation === 'thread_prs') {
        const limit = (input as { limit?: number })?.limit ?? 15;
        seenLimits.push(limit);
        if (limit <= 15) {
          return Promise.resolve(firstPage);
        }
        return Promise.resolve({
          ...refilledPage,
          mentioned: [...firstPage.mentioned, ...refilledPage.mentioned],
          totalMentioned: 2,
          hasMore: false,
        });
      }
      if (operation === 'pr_preview') {
        return Promise.resolve({ notPr: true });
      }
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-host-switch' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 8; i += 1) await Promise.resolve();
    });
    expect(seenLimits).toEqual([15, 15, 30]);
    expect(container.textContent).toContain('Older real PR uncovered after notPr refill');
    expect(container.textContent).not.toContain('#701');

    // Also verify when hasMore is true and loaded page is empty, Show older & Refresh remain rendered.
    clearThreadPrsForTest();
    mockedWorkflow.mockResolvedValue({
      repoUrl: 'https://github.com/acme/app',
      owned: [],
      mentioned: [],
      totalMentioned: 5,
      hasMore: true,
    } satisfies ThreadPrsReply);
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-more' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(
      container.querySelector('button[aria-label="Refresh pull request statuses"]'),
    ).not.toBeNull();
    expect(container.textContent).toContain('Show 5 older…');
  });

  it('forwards GitHub listed repositories for the thread owners to thread_prs', async () => {
    mockedWorkflow.mockImplementation((_tid, operation, input) => {
      if (operation === 'github_repositories') {
        const owner = (input as { owner?: string })?.owner;
        if (owner === 'acme') {
          return Promise.resolve({ repositories: ['acme/webapp', 'acme/hardware'] });
        }
      }
      if (operation === 'thread_prs') {
        return Promise.resolve({
          repoUrl: 'https://github.com/acme/webapp',
          owned: [],
          mentioned: [],
          totalMentioned: 0,
          hasMore: false,
        } satisfies ThreadPrsReply);
      }
      return Promise.resolve({});
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'github_repositories']}>
          <RepoUrls value={{ [baseThread.id]: 'https://github.com/acme/webapp' }}>
            <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
          </RepoUrls>
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });

    const threadPrsInputs = mockedWorkflow.mock.calls
      .filter(([, op]) => op === 'thread_prs')
      .map(([, , input]) => input as { listed?: string[] });
    expect(
      threadPrsInputs.some(
        (input) =>
          input.listed?.includes('https://github.com/acme/hardware') &&
          input.listed?.includes('https://github.com/acme/webapp'),
      ),
    ).toBe(true);
  });

  it('offers PRs in RecordPane Views menu only when daemon advertises thread_prs capability', async () => {
    mockedWorkflow.mockResolvedValue({
      owned: [],
      mentioned: [],
      totalMentioned: 0,
      hasMore: false,
    });
    const renderWithCaps = async (caps: string[]) => {
      await act(async () => {
        root.render(
          <DaemonCapabilities value={caps}>
            <RecordPane
              save={vi.fn()}
              finish={vi.fn()}
              actionsTarget={document.body as HTMLDivElement}
              config={defaultConfig}
              warps={[]}
              threads={[baseThread]}
              reveal={() => {}}
              thread={baseThread}
              openPalette={() => {}}
              fail={vi.fn()}
              select={() => {}}
              dates={{ from: '', to: '' }}
              setDates={() => {}}
            />
          </DaemonCapabilities>,
        );
      });
      const plus = container.querySelector<HTMLButtonElement>('button[aria-label="Views"]')!;
      await act(async () => {
        plus.click();
      });
    };

    await renderWithCaps([]);
    expect(
      [...document.querySelectorAll('[role="menuitem"]')].some((el) =>
        el.textContent?.includes('PRs'),
      ),
    ).toBe(false);
    // Close menu before re-rendering with thread_prs capability
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });

    await renderWithCaps(['thread_prs', 'pr_preview']);
    const prsItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
      (el) => el.textContent?.includes('PRs'),
    );
    expect(prsItem).toBeDefined();
  });

  it('keeps filter counts consistent, never auto-selects unavailable mentions as hero card, and collapses unavailable rows quietly', async () => {
    const now = new Date().toISOString();
    const reply: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/workspace',
      owned: [],
      mentioned: [
        {
          url: 'https://github.com/org/repo/pull/101',
          owner: 'org',
          repo: 'repo',
          number: 101,
          owned: false,
          lastMentionedAt: now,
          mentionCount: 2,
          mentions: [{ itemId: 'm1', at: now, kind: 'assistant', snippet: 'Transient error #101' }],
          needsRefresh: true,
        },
        {
          url: 'https://github.com/acme/workspace/pull/30936',
          owner: 'acme',
          repo: 'workspace',
          number: 30936,
          owned: false,
          lastMentionedAt: now,
          mentionCount: 1,
          mentions: [{ itemId: 'm2', at: now, kind: 'peer', snippet: 'PR #30936 merged.' }],
          pr: {
            id: 'https://github.com/acme/workspace/pull/30936',
            threadId: '',
            url: 'https://github.com/acme/workspace/pull/30936',
            number: 30936,
            title: 'river-pilot: harden peer workflow privacy',
            state: 'MERGED',
            isDraft: false,
            headRefName: 'fix/privacy',
            headRefOid: '257f416',
            baseRefName: 'main',
            checks: 'passed',
            reviewDecision: 'APPROVED',
            mergeable: 'UNKNOWN',
            mergedAt: now,
            lastCheckedAt: now,
            error: null,
          },
          cachedAt: now,
          needsRefresh: false,
        },
        {
          url: 'https://github.com/secret-org/private/pull/2',
          owner: 'secret-org',
          repo: 'private',
          number: 2,
          owned: false,
          lastMentionedAt: now,
          mentionCount: 1,
          mentions: [{ itemId: 'm3', at: now, kind: 'assistant', snippet: 'Transient error #2' }],
          needsRefresh: true,
        },
      ],
      totalMentioned: 3,
      hasMore: false,
    };

    mockedWorkflow.mockImplementation(async (_tid, operation, input) => {
      if (operation === 'thread_prs') return reply;
      if (operation === 'pr_preview') {
        const url = (input as { url?: string })?.url;
        if (url?.includes('org/repo') || url?.includes('secret-org')) {
          throw new Error('HTTP 503 Service Unavailable');
        }
      }
      return {};
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });

    // Filter counts MUST add up: All 1 === Open 0 + Merged 1 + Closed 0 (NOT All 3!).
    const segTexts = [...container.querySelectorAll('.thread-prs-seg')].map((el) =>
      el.textContent?.trim(),
    );
    expect(segTexts).toEqual(['All 1', 'Open 0', 'Merged 1', 'Closed 0']);

    // Hero inspector MUST select verified #30936 and NEVER render a broken unavailable hero card.
    const inspector = container.querySelector('.thread-prs-inspector')!;
    expect(inspector.textContent).toContain('#30936');
    expect(inspector.textContent).toContain('river-pilot: harden peer workflow privacy');
    expect(inspector.textContent).not.toContain('Status unavailable right now');

    // Main list contains only the verified PR, never raw URL text as title.
    const rows = [...container.querySelectorAll('[role="option"]')];
    expect(rows.length).toBe(1);
    expect(rows[0].getAttribute('data-pr-url')).toBe(
      'https://github.com/acme/workspace/pull/30936',
    );
    expect(container.textContent).not.toContain('https://github.com/org/repo/pull/101');

    // Transient unavailable mentions collapse quietly into a disclosure bar at the bottom.
    const unavailableBar = container.querySelector('.thread-prs-unavailable');
    expect(unavailableBar).not.toBeNull();
    expect(unavailableBar?.textContent).toContain('2 unavailable');
  });

  it('sorts OPEN PRs above MERGED PRs after hydration and displays bounded owned counts cleanly', async () => {
    const now = new Date().toISOString();
    const reply: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/app',
      owned: [
        {
          url: 'https://github.com/acme/app/pull/501',
          owner: 'acme',
          repo: 'app',
          number: 501,
          owned: true,
          mentionCount: 0,
          mentions: [],
          pr: {
            id: 'https://github.com/acme/app/pull/501',
            threadId: baseThread.id,
            url: 'https://github.com/acme/app/pull/501',
            number: 501,
            title: 'Recent merged owned PR',
            state: 'MERGED',
            isDraft: false,
            headRefName: 'feat/merged',
            headRefOid: '1111111',
            baseRefName: 'main',
            checks: 'passed',
            reviewDecision: 'APPROVED',
            mergeable: 'UNKNOWN',
            mergedAt: now,
            lastCheckedAt: now,
            error: null,
          },
          cachedAt: now,
          needsRefresh: false,
        },
        {
          url: 'https://github.com/acme/app/pull/500',
          owner: 'acme',
          repo: 'app',
          number: 500,
          owned: true,
          mentionCount: 0,
          mentions: [],
          pr: {
            id: 'https://github.com/acme/app/pull/500',
            threadId: baseThread.id,
            url: 'https://github.com/acme/app/pull/500',
            number: 500,
            title: 'Active open owned PR',
            state: 'OPEN',
            isDraft: false,
            headRefName: 'feat/open',
            headRefOid: '2222222',
            baseRefName: 'main',
            checks: 'pending',
            reviewDecision: 'REVIEW_REQUIRED',
            mergeable: 'MERGEABLE',
            mergedAt: null,
            lastCheckedAt: now,
            error: null,
          },
          cachedAt: now,
          needsRefresh: false,
        },
      ],
      totalOwned: 700,
      hasMoreOwned: true,
      mentioned: [],
      totalMentioned: 0,
      hasMore: false,
      isPersistent: true,
    };

    mockedWorkflow.mockResolvedValue(reply);
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });

    const rowUrls = [...container.querySelectorAll('[role="option"]')].map((el) =>
      el.getAttribute('data-pr-url'),
    );
    expect(rowUrls).toEqual([
      'https://github.com/acme/app/pull/500',
      'https://github.com/acme/app/pull/501',
    ]);
    // Bounded owned count shows "2 recent of 700" and keeps "Show older" available.
    expect(container.textContent).toContain('2 recent of 700');
    expect(container.querySelector('.thread-prs-more')).not.toBeNull();
  });

  it('sends includeNotPr=true on manual Refresh so negative-cached private repos can recover', async () => {
    const nowIso = new Date().toISOString();
    mockedWorkflow.mockImplementation(async (_tid, operation) => {
      if (operation === 'thread_prs') {
        return {
          repoUrl: 'https://github.com/acme/app',
          owned: [],
          mentioned: [
            {
              url: 'https://github.com/acme/app/pull/420',
              owner: 'acme',
              repo: 'app',
              number: 420,
              owned: false,
              lastMentionedAt: nowIso,
              mentionCount: 1,
              mentions: [{ itemId: 'm1', at: nowIso, kind: 'assistant', snippet: 'Check #420' }],
              pr: {
                id: 'https://github.com/acme/app/pull/420',
                threadId: '',
                url: 'https://github.com/acme/app/pull/420',
                number: 420,
                title: 'Active PR #420',
                state: 'OPEN',
                isDraft: false,
                headRefName: 'feat/420',
                headRefOid: '1111111',
                baseRefName: 'main',
                checks: 'passed',
                reviewDecision: 'APPROVED',
                mergeable: 'MERGEABLE',
                mergedAt: null,
                lastCheckedAt: nowIso,
                error: null,
              },
              cachedAt: nowIso,
              needsRefresh: false,
            },
          ],
          totalMentioned: 1,
          hasMore: false,
        } satisfies ThreadPrsReply;
      }
      return {};
    });
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={baseThread} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });

    mockedWorkflow.mockClear();
    const refreshBtn = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh pull request statuses"]',
    )!;
    await act(async () => {
      refreshBtn.click();
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    expect(
      mockedWorkflow.mock.calls.some(
        ([, op, input]) =>
          op === 'thread_prs' && (input as { includeNotPr?: boolean })?.includeNotPr === true,
      ),
    ).toBe(true);
  });

  it('keeps keyboard navigation (ArrowDown, Enter, j, tabIndex) working across pending rows', async () => {
    const now = new Date().toISOString();
    const onJump = vi.fn();
    const reply: ThreadPrsReply = {
      repoUrl: 'https://github.com/acme/app',
      owned: [],
      mentioned: [
        {
          url: 'https://github.com/acme/app/pull/501',
          owner: 'acme',
          repo: 'app',
          number: 501,
          owned: false,
          lastMentionedAt: now,
          mentionCount: 1,
          mentions: [{ itemId: 'm-501', at: now, kind: 'assistant', snippet: 'Open #501' }],
          pr: {
            id: 'https://github.com/acme/app/pull/501',
            threadId: '',
            url: 'https://github.com/acme/app/pull/501',
            number: 501,
            title: 'Verified open PR',
            state: 'OPEN',
            isDraft: false,
            headRefName: 'feat/open',
            headRefOid: '1111111',
            baseRefName: 'main',
            checks: 'passed',
            reviewDecision: 'APPROVED',
            mergeable: 'MERGEABLE',
            mergedAt: null,
            lastCheckedAt: now,
            error: null,
          },
          cachedAt: now,
          needsRefresh: false,
        },
        {
          url: 'https://github.com/acme/app/pull/502',
          owner: 'acme',
          repo: 'app',
          number: 502,
          owned: false,
          lastMentionedAt: now,
          mentionCount: 1,
          mentions: [{ itemId: 'm-502', at: now, kind: 'assistant', snippet: 'Pending #502' }],
          needsRefresh: true,
          hydrating: true,
        },
      ],
      totalMentioned: 2,
      hasMore: false,
    };

    mockedWorkflow.mockResolvedValue(reply);
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs']}>
          <ThreadPrsPane thread={baseThread} active onJumpToMention={onJump} fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });

    const listbox = container.querySelector<HTMLElement>('[role="listbox"]')!;
    const options = [...container.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(options.length).toBe(2);
    expect(options[0].getAttribute('tabindex')).toBe('0');

    // ArrowDown onto pending #502 focuses it and keeps Enter/j targeting #502, while hero stays on verified #501.
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'ArrowDown' }));
    });
    expect(options[1].getAttribute('tabindex')).toBe('0');
    expect(container.querySelector('.thread-prs-inspector')?.textContent).toContain('#501');

    mockedOpenLink.mockClear();
    await act(async () => {
      options[1].dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Enter' }));
    });
    expect(mockedOpenLink).toHaveBeenCalledWith(
      'https://github.com/acme/app/pull/502',
      expect.anything(),
    );

    await act(async () => {
      options[1].dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'j' }));
    });
    expect(onJump).toHaveBeenCalledWith(baseThread.id, 'm-502');

    // When every row is pending, row 0 still has tabIndex=0 so the listbox is keyboard-reachable.
    clearThreadPrsForTest();
    mockedWorkflow.mockResolvedValue({
      ...reply,
      mentioned: [reply.mentioned[1]],
      totalMentioned: 1,
    } satisfies ThreadPrsReply);
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-all-pending' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    const pendingOnly = container.querySelector<HTMLElement>('[role="option"]')!;
    expect(pendingOnly.getAttribute('tabindex')).toBe('0');
  });

  it('scopes notPr failures to the failing thread, keeps Refresh in the empty state for recovery, and expands all owned PRs via boundOwned=false', async () => {
    const nowIso = new Date().toISOString();
    const sharedUrl = 'https://github.com/acme/private/pull/42';
    let hostBAccessFixed = false;

    mockedWorkflow.mockImplementation(async (tid, operation, input) => {
      if (operation === 'thread_prs') {
        const inc = (input as { includeNotPr?: boolean })?.includeNotPr;
        if (tid === 't-host-a') {
          return {
            repoUrl: 'https://github.com/acme/private',
            owned: [],
            mentioned: [
              {
                url: sharedUrl,
                owner: 'acme',
                repo: 'private',
                number: 42,
                owned: false,
                lastMentionedAt: nowIso,
                mentionCount: 1,
                mentions: [{ itemId: 'a1', at: nowIso, kind: 'assistant', snippet: 'See #42' }],
                pr: {
                  id: sharedUrl,
                  threadId: '',
                  url: sharedUrl,
                  number: 42,
                  title: 'Verified on Host A',
                  state: 'OPEN',
                  isDraft: false,
                  headRefName: 'feat/a',
                  headRefOid: '1111111',
                  baseRefName: 'main',
                  checks: 'passed',
                  reviewDecision: 'APPROVED',
                  mergeable: 'MERGEABLE',
                  mergedAt: null,
                  lastCheckedAt: nowIso,
                  error: null,
                },
                cachedAt: nowIso,
                needsRefresh: false,
              },
            ],
            totalMentioned: 1,
            hasMore: false,
          } satisfies ThreadPrsReply;
        }
        if (tid === 't-host-b') {
          if (!hostBAccessFixed || !inc) {
            return {
              repoUrl: 'https://github.com/acme/private',
              owned: [],
              mentioned: [
                {
                  url: sharedUrl,
                  owner: 'acme',
                  repo: 'private',
                  number: 42,
                  owned: false,
                  lastMentionedAt: nowIso,
                  mentionCount: 1,
                  mentions: [{ itemId: 'b1', at: nowIso, kind: 'assistant', snippet: 'See #42' }],
                  needsRefresh: true,
                },
              ],
              totalMentioned: 1,
              hasMore: false,
            } satisfies ThreadPrsReply;
          }
          return {
            repoUrl: 'https://github.com/acme/private',
            owned: [],
            mentioned: [
              {
                url: sharedUrl,
                owner: 'acme',
                repo: 'private',
                number: 42,
                owned: false,
                lastMentionedAt: nowIso,
                mentionCount: 1,
                mentions: [{ itemId: 'b1', at: nowIso, kind: 'assistant', snippet: 'See #42' }],
                needsRefresh: true,
              },
            ],
            totalMentioned: 1,
            hasMore: false,
          } satisfies ThreadPrsReply;
        }
        if (tid === 't-many-owned') {
          const boundOwned = (input as { boundOwned?: boolean })?.boundOwned;
          return {
            repoUrl: 'https://github.com/acme/app',
            owned: [
              {
                url: 'https://github.com/acme/app/pull/1',
                owner: 'acme',
                repo: 'app',
                number: 1,
                owned: true,
                mentionCount: 0,
                mentions: [],
                pr: {
                  id: 'https://github.com/acme/app/pull/1',
                  threadId: tid,
                  url: 'https://github.com/acme/app/pull/1',
                  number: 1,
                  title: 'Owned PR #1',
                  state: 'OPEN',
                  isDraft: false,
                  headRefName: 'feat/1',
                  headRefOid: '1111111',
                  baseRefName: 'main',
                  checks: 'passed',
                  reviewDecision: 'APPROVED',
                  mergeable: 'MERGEABLE',
                  mergedAt: null,
                  lastCheckedAt: nowIso,
                  error: null,
                },
                cachedAt: nowIso,
                needsRefresh: false,
              },
            ],
            totalOwned: 700,
            hasMoreOwned: boundOwned !== false,
            mentioned: [],
            totalMentioned: 0,
            hasMore: false,
          } satisfies ThreadPrsReply;
        }
      }
      if (operation === 'pr_preview') {
        if (tid === 't-host-b' && !hostBAccessFixed) {
          return { notPr: true };
        }
        return {
          pr: {
            id: sharedUrl,
            url: sharedUrl,
            number: 42,
            title: 'Recovered on Host B',
            state: 'OPEN',
            isDraft: false,
          },
          checkedAt: nowIso,
        };
      }
      return {};
    });

    // 1. Hydrate Thread A (Host A has access -> verified).
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-host-a' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });
    expect(container.textContent).toContain('Verified on Host A');

    // 2. Switch to Thread B (Host B lacks access -> returns notPr, emptying panel).
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-host-b' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });
    expect(container.textContent).toContain('No pull requests owned or mentioned');
    expect(
      container.querySelector('button[aria-label="Refresh pull request statuses"]'),
    ).not.toBeNull();

    // 3. Switch back to Thread A BEFORE refreshing Host B -> Host B's notPr MUST NOT erase
    //    Thread A's already-verified PR or filter subsequent replies for Thread A!
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-host-a' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });
    expect(container.textContent).toContain('Verified on Host A');

    // 4. Switch back to Thread B, fix Host B credentials, and click Refresh right from the
    //    empty state -> recovers PR #42 via `includeNotPr: true` + `force: true`!
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-host-b' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });
    const emptyRefresh = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh pull request statuses"]',
    )!;
    hostBAccessFixed = true;
    await act(async () => {
      emptyRefresh.click();
      for (let i = 0; i < 8; i += 1) await Promise.resolve();
    });
    expect(container.textContent).toContain('Recovered on Host B');

    // 5. Clicking "Show all 700 owned PRs…" sends `boundOwned: false` so all owned PRs are reachable.
    mockedWorkflow.mockClear();
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-many-owned' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    const showAllOwned = [...container.querySelectorAll<HTMLButtonElement>('.thread-prs-more')].find(
      (b) => b.textContent?.includes('Show all 700 owned PRs'),
    );
    expect(showAllOwned).toBeDefined();
    await act(async () => {
      showAllOwned!.click();
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    expect(
      mockedWorkflow.mock.calls.some(
        ([tid, op, input]) =>
          tid === 't-many-owned' &&
          op === 'thread_prs' &&
          (input as { boundOwned?: boolean })?.boundOwned === false,
      ),
    ).toBe(true);

    // 6. Concurrent deferred hydration across two threads/hosts: Host A's in-flight `pr_preview`
    //    returning `notPr` must NOT block Host B from running its own independent `pr_preview`
    //    and hydrating the same PR cleanly.
    clearThreadPrsForTest();
    let resolveHostAPreview: ((v: unknown) => void) | undefined;
    mockedWorkflow.mockImplementation((tid, operation) => {
      if (operation === 'thread_prs') {
        return Promise.resolve({
          repoUrl: 'https://github.com/acme/private',
          owned: [],
          mentioned: [
            {
              url: sharedUrl,
              owner: 'acme',
              repo: 'private',
              number: 42,
              owned: false,
              lastMentionedAt: nowIso,
              mentionCount: 1,
              mentions: [{ itemId: 'c1', at: nowIso, kind: 'assistant', snippet: 'See #42' }],
              needsRefresh: true,
            },
          ],
          totalMentioned: 1,
          hasMore: false,
        } satisfies ThreadPrsReply);
      }
      if (operation === 'pr_preview') {
        if (tid === 't-concurrent-a') {
          return new Promise((resolve) => {
            resolveHostAPreview = resolve;
          });
        }
        return Promise.resolve({
          pr: {
            id: sharedUrl,
            url: sharedUrl,
            number: 42,
            title: 'Hydrated independently on Host B',
            state: 'OPEN',
            isDraft: false,
          },
          checkedAt: nowIso,
        });
      }
      return Promise.resolve({});
    });

    // Start hydrating on Thread A (stays pending/in-flight), then switch to Thread B while A is pending.
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-concurrent-a' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    expect(resolveHostAPreview).toBeDefined();

    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane thread={{ ...baseThread, id: 't-concurrent-b' }} active fail={vi.fn()} />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    });
    // Now finish Host A with `notPr`: Thread B must already show its own hydrated PR and stay intact.
    await act(async () => {
      resolveHostAPreview!({ notPr: true });
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    expect(container.textContent).toContain('Hydrated independently on Host B');

    // 7. Clicking Refresh when `owned` is empty on the default persistent page (`totalOwned > 0`)
    //    must still invoke `refresh_prs` so reopened owned PRs can be rediscovered.
    clearThreadPrsForTest();
    mockedWorkflow.mockReset();
    mockedWorkflow.mockImplementation(async (_tid, operation) => {
      if (operation === 'thread_prs') {
        return {
          repoUrl: 'https://github.com/acme/app',
          owned: [],
          totalOwned: 12,
          hasMoreOwned: true,
          mentioned: [],
          totalMentioned: 0,
          hasMore: false,
          isPersistent: true,
        } satisfies ThreadPrsReply;
      }
      return {};
    });
    await act(async () => {
      root.render(
        <DaemonCapabilities value={['thread_prs', 'pr_preview']}>
          <ThreadPrsPane
            thread={{ ...baseThread, id: 't-hidden-owned' }}
            active
            fail={vi.fn()}
          />
        </DaemonCapabilities>,
      );
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    mockedWorkflow.mockClear();
    const hiddenOwnedRefresh = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh pull request statuses"]',
    )!;
    await act(async () => {
      hiddenOwnedRefresh.click();
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
    });
    expect(
      mockedWorkflow.mock.calls.some(([tid, op]) => tid === 't-hidden-owned' && op === 'refresh_prs'),
    ).toBe(true);
  });
});
