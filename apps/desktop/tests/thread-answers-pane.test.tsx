// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { RecordPane } from '../src/RecordPane';
import { report } from '../src/report';
import {
  autoAckAnswersOnJump,
  clearThreadAnswersForTest,
  type ThreadAnswersReply,
} from '../src/threadAnswers';
import { excerptPlainText, ThreadAnswersPane } from '../src/ThreadAnswersPane';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => ({})) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(async () => {}) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn(),
  act: vi.fn(async () => ({})),
  isLinkError: () => false,
}));
vi.mock('../src/report', () => ({
  report: vi.fn(),
}));

const mockedWorkflow = vi.mocked(workflow);
const mockedReport = vi.mocked(report);

const baseThread: Thread = {
  id: 't-answers',
  title: 'Release readiness',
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

function sampleReply(): ThreadAnswersReply {
  const now = new Date().toISOString();
  return {
    entries: [
      {
        id: 'u-inflight',
        seq: 50,
        kind: 'user-question',
        source: 'in_progress',
        at: now,
        questionItemId: 'u-inflight',
        question: 'Did Bazel remote cache hit rate recover?',
        ackable: false,
        acked: false,
        pending: true,
      },
      {
        id: 'q-open',
        seq: 40,
        kind: 'agent-question',
        source: 'decision',
        at: now,
        questionItemId: 'q-open',
        question: 'Ship batch hydration enabled by default?',
        answer: 'Options: Default on · Behind toggle',
        ackable: false,
        acked: false,
        pending: true,
      },
      {
        id: 'a-mid',
        seq: 30,
        kind: 'answer',
        source: 'notify_user',
        at: now,
        questionItemId: 'u-mid',
        question: 'Does brief read state migration need a restart?',
        answer:
          'No restart required. Additive columns run on startup and older daemons fall back to local storage until upgraded across every host in the fleet, verified with mixed-version integration tests.',
        ackable: true,
        acked: false,
        rawUnacked: true,
      },
      {
        id: 'a-proactive',
        seq: 20,
        kind: 'answer',
        source: 'notify_user',
        at: now,
        answer: 'All 6 required checks passed on #33084.',
        ackable: true,
        acked: false,
        rawUnacked: true,
      },
      {
        id: 'a-old',
        seq: 10,
        kind: 'answer',
        source: 'reply',
        at: now,
        questionItemId: 'u-old',
        question: 'Check Wayland e2e runner stability.',
        answer: '10/10 passed with zero flakes.',
        ackable: true,
        acked: true,
        rawUnacked: null,
      },
    ],
    totalAnswers: 3,
    unackedCount: 2,
    totalQuestions: 4,
    hasMore: false,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.clear();
  if (typeof globalThis.ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
  autoAckAnswersOnJump.set('off');
  clearThreadAnswersForTest();
  mockedWorkflow.mockReset();
  mockedReport.mockReset();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  clearThreadAnswersForTest();
});

describe('ThreadAnswersPane', () => {
  it('renders filters, long-answer expand, manual Ack/Un-ack, Ack all + Undo, and jump callback', async () => {
    const reply = sampleReply();
    const ackRequests: unknown[] = [];
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        return {
          ...reply,
          entries: reply.entries.map((entry) => ({ ...entry })),
          unackedCount: reply.entries.filter((entry) => entry.ackable && !entry.acked).length,
        };
      }
      if (op === 'set_answer_acks') {
        ackRequests.push(input);
        const body = input as { updates?: Array<{ id: string; acked: boolean }>; ackAll?: boolean };
        if (body.ackAll) {
          const changed: Array<{ id: string; acked: boolean; rawUnacked: boolean }> = [];
          for (const entry of reply.entries) {
            if (entry.ackable && !entry.acked) {
              entry.acked = true;
              entry.rawUnacked = false;
              changed.push({ id: entry.id, acked: true, rawUnacked: false });
            }
          }
          return {
            updated: changed,
            unsupported: [],
            unsupportedAll: false,
            failed: [],
          };
        }
        const updated: Array<{ id: string; acked: boolean; rawUnacked: boolean }> = [];
        for (const u of body.updates ?? []) {
          const entry = reply.entries.find((e) => e.id === u.id);
          if (entry) {
            entry.acked = u.acked;
            entry.rawUnacked = !u.acked;
          }
          updated.push({ id: u.id, acked: u.acked, rawUnacked: !u.acked });
        }
        return {
          updated,
          unsupported: [],
          unsupportedAll: false,
          failed: [],
        };
      }
      return {};
    });

    const onJumpToItem = vi.fn();
    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active onJumpToItem={onJumpToItem} />);
    });

    // All 5 entries render newest first.
    const rows = container.querySelectorAll('.thread-answers-row');
    expect(rows).toHaveLength(5);
    expect(rows[0].getAttribute('data-answer-id')).toBe('u-inflight');
    expect(rows[2].getAttribute('data-answer-id')).toBe('a-mid');

    // Expand long answer inline without triggering jump.
    const moreBtn = container.querySelector<HTMLButtonElement>(
      '[data-answer-id="a-mid"] .thread-answers-expand',
    )!;
    expect(moreBtn.textContent).toBe('More');
    await act(async () => {
      moreBtn.click();
    });
    expect(moreBtn.textContent).toBe('Less');
    expect(onJumpToItem).not.toHaveBeenCalled();

    // Clicking a row jumps to chat; with Auto-ack Off it does NOT ack.
    await act(async () => {
      container.querySelector<HTMLElement>('[data-answer-id="a-mid"]')!.click();
    });
    expect(onJumpToItem).toHaveBeenCalledWith('t-answers', 'a-mid');
    expect(ackRequests).toHaveLength(0);

    // Filter to Questions shows grouped Open + Answered sections.
    const questionsBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Questions'))!;
    await act(async () => {
      questionsBtn.click();
    });
    expect(container.textContent).toContain('Open / awaiting reply');
    expect(container.textContent).toContain('Answered questions');
    expect(container.querySelectorAll('.thread-answers-row')).toHaveLength(4);

    // Filter to Unacked shows only the 2 unacked answers.
    const unackedBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    await act(async () => {
      unackedBtn.click();
    });
    expect(container.querySelectorAll('.thread-answers-row')).toHaveLength(2);

    // Manual Ack inside Unacked keeps the just-acked row visible in place so accidental clicks can un-ack.
    const ackBtn = container.querySelector<HTMLButtonElement>(
      '[data-answer-id="a-mid"] .thread-answers-ack-btn',
    )!;
    await act(async () => {
      ackBtn.click();
    });
    expect(ackRequests).toHaveLength(1);
    expect(container.querySelectorAll('.thread-answers-row')).toHaveLength(2);
    expect(ackBtn.textContent).toContain('Acked');

    // Un-ack restores it to unacked.
    await act(async () => {
      ackBtn.click();
    });
    expect(ackRequests).toHaveLength(2);
    expect(ackBtn.textContent).toContain('Ack');

    // Ack all clears all unacked and shows Undo; clicking Undo restores them.
    const ackAllBtn = container.querySelector<HTMLButtonElement>(
      '.thread-answers-tool-btn.ack-all',
    )!;
    await act(async () => {
      ackAllBtn.click();
    });
    expect(container.textContent).toContain('All caught up');
    const undoBtn = container.querySelector<HTMLButtonElement>('.thread-answers-tool-btn.undo')!;
    await act(async () => {
      undoBtn.click();
    });
    expect(ackRequests.at(-1)).toEqual({
      updates: [
        { id: 'a-mid', acked: false },
        { id: 'a-proactive', acked: false },
      ],
      ackAll: false,
    });
  });

  it('auto-acks on click when Auto-ack toggle is enabled and supports keyboard navigation', async () => {
    const reply = sampleReply();
    const ackRequests: unknown[] = [];
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return reply;
      if (op === 'set_answer_acks') {
        ackRequests.push(input);
        const body = input as { updates?: Array<{ id: string; acked: boolean }> };
        return {
          updated: (body.updates ?? []).map((u) => ({
            id: u.id,
            acked: u.acked,
            rawUnacked: !u.acked,
          })),
          unsupported: [],
          unsupportedAll: false,
          failed: [],
        };
      }
      return {};
    });

    const onJumpToItem = vi.fn();
    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active onJumpToItem={onJumpToItem} />);
    });

    // Toggle Auto-ack on.
    const autoAckBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-tool-btn'),
    ].find((b) => b.textContent?.includes('Auto-ack'))!;
    await act(async () => {
      autoAckBtn.click();
    });
    expect(autoAckBtn.getAttribute('aria-pressed')).toBe('true');

    // Clicking an unacked answer now both jumps and auto-acks it.
    await act(async () => {
      container.querySelector<HTMLElement>('[data-answer-id="a-proactive"]')!.click();
    });
    expect(onJumpToItem).toHaveBeenCalledWith('t-answers', 'a-proactive');
    expect(ackRequests).toEqual([{ updates: [{ id: 'a-proactive', acked: true }], ackAll: false }]);

    // Pressing 'a' on the selected answer toggles it back to unacked.
    const listbox = container.querySelector<HTMLElement>('[role="listbox"]')!;
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
    });
    expect(ackRequests).toHaveLength(2);
    expect(ackRequests[1]).toEqual({
      updates: [{ id: 'a-proactive', acked: false }],
      ackAll: false,
    });
  });

  it('offers Answers in RecordPane Views menu only with thread_answers capability and shows live tab badge', async () => {
    const reply = sampleReply();
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') return reply;
      if (op === 'set_answer_acks') {
        const body = input as { updates?: Array<{ id: string; acked: boolean }> };
        return {
          updated: (body.updates ?? []).map((u) => ({
            id: u.id,
            acked: u.acked,
            rawUnacked: !u.acked,
          })),
          unsupported: [],
          unsupportedAll: false,
          failed: [],
        };
      }
      return {};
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
        el.textContent?.includes('Answers'),
      ),
    ).toBe(false);

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });

    await renderWithCaps(['thread_answers']);
    const answersMenuItem = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
    ].find((el) => el.textContent?.includes('Answers'));
    expect(answersMenuItem).toBeDefined();

    await act(async () => {
      answersMenuItem!.click();
    });

    // Live tab badge displays 2 unacked answers and exposes an accessible label on the tab button.
    const tabBtn = container.querySelector<HTMLButtonElement>('.editor-tab.active [role="tab"]')!;
    const badge = container.querySelector('.editor-tab-answers-badge');
    expect(badge?.textContent).toBe('2');
    expect(badge?.getAttribute('aria-hidden')).toBe('true');
    expect(tabBtn.getAttribute('aria-label')).toBe('Answers, 2 unacknowledged answers');

    // Ack one answer and confirm the tab badge and accessible label drop immediately to 1.
    const ackBtn = container.querySelector<HTMLButtonElement>(
      '[data-answer-id="a-mid"] .thread-answers-ack-btn',
    )!;
    await act(async () => {
      ackBtn.click();
    });
    expect(container.querySelector('.editor-tab-answers-badge')?.textContent).toBe('1');
    expect(tabBtn.getAttribute('aria-label')).toBe('Answers, 1 unacknowledged answer');
  });

  it('strips Markdown headings, emphasis, links, and blank lines in collapsed excerpts', () => {
    expect(
      excerptPlainText(
        '# Result\n\nAgent **completed** [this thread](https://example.com) with `zero` errors.\n\n- Inspected the code\n- Verified the result',
      ),
    ).toBe(
      'Result · Agent completed this thread with zero errors. · Inspected the code · Verified the result',
    );
  });

  it('immediately updates row UI for stalled optimistic acks and legacy localStorage fallbacks', async () => {
    const reply = sampleReply();
    let resolvePending!: (value: unknown) => void;
    const stalled = new Promise((res) => {
      resolvePending = res;
    });
    let writeCall = 0;
    mockedWorkflow.mockImplementation((_tid, op) => {
      if (op === 'thread_answers') return Promise.resolve(reply);
      writeCall++;
      if (writeCall === 1) return stalled;
      return Promise.resolve({
        updated: [],
        unsupported: ['a-proactive'],
        unsupportedAll: false,
        failed: [],
      });
    });

    await act(async () => {
      root.render(<ThreadAnswersPane thread={{ ...baseThread, host: 'peer-old' }} active />);
    });

    // 1. Stalled IPC must still flip row to Acked immediately on click (optimistic).
    const firstAckBtn = container.querySelector<HTMLButtonElement>(
      '[data-answer-id="a-mid"] .thread-answers-ack-btn',
    )!;
    expect(firstAckBtn.textContent).toContain('Ack');
    await act(async () => {
      firstAckBtn.click();
    });
    expect(
      container.querySelector('[data-answer-id="a-mid"] .thread-answers-ack-btn')?.textContent,
    ).toContain('Acked');
    expect(
      container.querySelector('[data-answer-id="a-mid"]')?.classList.contains('is-acked'),
    ).toBe(true);

    await act(async () => {
      resolvePending({
        updated: [{ id: 'a-mid', acked: true, rawUnacked: false }],
        unsupported: [],
        unsupportedAll: false,
        failed: [],
        totalAnswers: 3,
        unackedCount: 1,
      });
      await stalled;
    });

    // 2. Legacy unsupported fallback must also re-render the row as Acked via version bump.
    const secondAckBtn = container.querySelector<HTMLButtonElement>(
      '[data-answer-id="a-proactive"] .thread-answers-ack-btn',
    )!;
    await act(async () => {
      secondAckBtn.click();
    });
    expect(
      container.querySelector('[data-answer-id="a-proactive"] .thread-answers-ack-btn')
        ?.textContent,
    ).toContain('Acked');
    expect(
      container.querySelector('[data-answer-id="a-proactive"]')?.classList.contains('is-acked'),
    ).toBe(true);
  });

  it('never shows "All caught up" when unacked answers exist on older pages and offers Load older', async () => {
    const page1: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-recent-acked',
          seq: 50,
          kind: 'answer',
          source: 'reply',
          question: 'Recent Q',
          answer: 'Recent A',
          ackable: true,
          acked: true,
          rawUnacked: false,
        },
      ],
      totalAnswers: 3,
      unackedCount: 2,
      totalQuestions: 3,
      hasMore: true,
      nextBeforeSeq: 50,
    };
    mockedWorkflow.mockResolvedValue(page1);

    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active />);
    });

    const unackedBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    await act(async () => {
      unackedBtn.click();
    });

    expect(container.textContent).not.toContain('All caught up');
    expect(container.textContent).toContain('Unacknowledged answers on older pages');
    const loadOlderButtons = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-more'),
    ];
    expect(loadOlderButtons).toHaveLength(1);
    expect(loadOlderButtons[0].textContent).toBe('Load older answers');
  });

  it('navigates Questions filter in display order (open questions before answered questions)', async () => {
    const outOfSeqOrder: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-newer',
          seq: 30,
          kind: 'answer',
          source: 'reply',
          question: 'Newer answered Q',
          answer: 'Newer answer',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
        {
          id: 'q-older-open',
          seq: 10,
          kind: 'agent-question',
          source: 'decision',
          question: 'Older still-open decision?',
          answer: 'Options: Yes · No',
          ackable: false,
          acked: false,
          pending: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 2,
      hasMore: false,
    };
    mockedWorkflow.mockResolvedValue(outOfSeqOrder);
    const onJumpToItem = vi.fn();

    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active onJumpToItem={onJumpToItem} />);
    });

    const questionsBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Questions'))!;
    await act(async () => {
      questionsBtn.click();
    });

    const renderedIds = [...container.querySelectorAll('.thread-answers-row')].map((el) =>
      el.getAttribute('data-answer-id'),
    );
    expect(renderedIds).toEqual(['q-older-open', 'a-newer']);
    expect(
      container.querySelector('.thread-answers-row.selected')?.getAttribute('data-answer-id'),
    ).toBe('q-older-open');

    const listbox = container.querySelector<HTMLElement>('[role="listbox"]')!;
    await act(async () => {
      listbox.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    });
    expect(onJumpToItem).toHaveBeenLastCalledWith('t-answers', 'a-newer');
    expect(
      container.querySelector('.thread-answers-row.selected')?.getAttribute('data-answer-id'),
    ).toBe('a-newer');
  });

  it('shows partial count suffix and avoids "All caught up" when legacy counts are partial', async () => {
    const partialPage: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-acked-1',
          seq: 120,
          kind: 'answer',
          source: 'reply',
          question: 'Q1',
          answer: 'A1',
          ackable: true,
          acked: true,
          rawUnacked: null,
        },
      ],
      totalAnswers: 50,
      unackedCount: 0,
      totalQuestions: 50,
      hasMore: true,
      nextBeforeSeq: 120,
      countsPartial: true,
    };
    mockedWorkflow.mockResolvedValue(partialPage);

    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active />);
    });

    const unackedBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    await act(async () => {
      unackedBtn.click();
    });

    expect(container.textContent).not.toContain('All caught up');
    expect(container.textContent).toContain('Loaded answers acknowledged');
    expect(container.textContent).toContain('Load older answers');
  });

  it('keeps older-page pagination available in Questions filter when loaded page has only standalone notifications', async () => {
    const notificationsOnlyPage: ThreadAnswersReply = {
      entries: [
        {
          id: 'n-only-1',
          seq: 20,
          kind: 'answer',
          source: 'notify_user',
          answer: 'Proactive status update with no question.',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 2,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: true,
      nextBeforeSeq: 20,
    };
    const seenInputs: unknown[] = [];
    mockedWorkflow.mockImplementation(async (_tid, _op, input) => {
      seenInputs.push(input);
      return notificationsOnlyPage;
    });

    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active />);
    });

    const questionsBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Questions'))!;
    await act(async () => {
      questionsBtn.click();
    });

    expect(container.textContent).not.toContain('No questions yet');
    expect(container.textContent).toContain('No questions on loaded pages');
    const loadOlder = container.querySelector<HTMLButtonElement>('.thread-answers-more')!;
    expect(loadOlder).not.toBeNull();
    expect(loadOlder.textContent).toBe('Load older answers');

    await act(async () => {
      loadOlder.click();
    });
    expect(seenInputs).toContainEqual({ limit: 50, beforeSeq: 20 });
  });

  it('keeps Ack all enabled and badge visible for an empty partial legacy window with saved unread override', async () => {
    const emptyPartial: ThreadAnswersReply = {
      entries: [],
      totalAnswers: 0,
      unackedCount: 0,
      totalQuestions: 0,
      hasMore: true,
      nextBeforeSeq: 400,
      countsPartial: true,
    };
    localStorage.setItem(
      'river-pilot-answer-ack:peer-empty-ui',
      JSON.stringify({
        't-empty-ui\0a-older-1': { acked: false, baseRawUnacked: null },
      }),
    );
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return emptyPartial;
      return { updated: [], unsupported: [], unsupportedAll: true, failed: [] };
    });

    await act(async () => {
      root.render(
        <ThreadAnswersPane
          thread={{ ...baseThread, id: 't-empty-ui', host: 'peer-empty-ui' }}
          active
        />,
      );
    });

    const unackedSeg = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    expect(unackedSeg.textContent).toContain('1+');

    const ackAllBtn = container.querySelector<HTMLButtonElement>(
      '.thread-answers-tool-btn.ack-all',
    )!;
    expect(ackAllBtn.disabled).toBe(false);

    await act(async () => {
      ackAllBtn.click();
    });
    expect(unackedSeg.textContent).toBe('Unacked0');
  });

  it('keeps unread badge and Ack all active when an unscanned off-page legacy override is acked', async () => {
    const partialWithUnread: ThreadAnswersReply = {
      entries: [
        {
          id: 'a-recent-unread',
          seq: 900,
          kind: 'answer',
          source: 'reply',
          question: 'Recent Q',
          answer: 'Recent unread answer',
          ackable: true,
          acked: false,
          rawUnacked: true,
        },
      ],
      totalAnswers: 1,
      unackedCount: 1,
      totalQuestions: 1,
      hasMore: true,
      nextBeforeSeq: 900,
      countsPartial: true,
    };
    localStorage.setItem(
      'river-pilot-answer-ack:peer-rollback-ui',
      JSON.stringify({
        't-rollback-ui\0a-older-acked': { acked: true, baseRawUnacked: true },
      }),
    );
    mockedWorkflow.mockImplementation(async (_tid, op) => {
      if (op === 'thread_answers') return partialWithUnread;
      return { updated: [], unsupported: [], unsupportedAll: true, failed: [] };
    });

    await act(async () => {
      root.render(
        <ThreadAnswersPane
          thread={{ ...baseThread, id: 't-rollback-ui', host: 'peer-rollback-ui' }}
          active
        />,
      );
    });

    const unackedSeg = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    expect(unackedSeg.textContent).toContain('1+');

    const ackAllBtn = container.querySelector<HTMLButtonElement>(
      '.thread-answers-tool-btn.ack-all',
    )!;
    expect(ackAllBtn.disabled).toBe(false);

    await act(async () => {
      ackAllBtn.click();
    });
    expect(unackedSeg.textContent).toBe('Unacked0');
  });

  it('surfaces incomplete status, Retry Ack all, and Undo when legacy Ack all disconnects mid-pagination', async () => {
    const all120 = Array.from({ length: 120 }, (_, idx) => ({
      id: `a-${120 - idx}`,
      seq: 120 - idx,
      kind: 'answer' as const,
      source: 'reply' as const,
      question: `Q ${120 - idx}`,
      answer: `Answer ${120 - idx}`,
      ackable: true,
      acked: false,
      rawUnacked: true,
    }));
    const page1: ThreadAnswersReply = {
      entries: all120.slice(0, 50),
      totalAnswers: 50,
      unackedCount: 50,
      totalQuestions: 50,
      hasMore: true,
      nextBeforeSeq: 71,
      countsPartial: true,
    };
    const page2: ThreadAnswersReply = {
      entries: all120.slice(50, 120),
      totalAnswers: 70,
      unackedCount: 70,
      totalQuestions: 70,
      hasMore: false,
      countsPartial: true,
    };

    let disconnected = true;
    mockedWorkflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'thread_answers') {
        const req = (input ?? {}) as { beforeSeq?: number };
        if (req.beforeSeq === 71) {
          if (disconnected) throw new Error('peer disconnected');
          return page2;
        }
        return page1;
      }
      const body = (input ?? {}) as { updates?: Array<{ id: string }>; ackAll?: boolean };
      return {
        updated: [],
        unsupported: body.ackAll ? [] : (body.updates ?? []).map((u) => u.id),
        unsupportedAll: Boolean(body.ackAll),
        failed: [],
      };
    });

    await act(async () => {
      root.render(
        <ThreadAnswersPane
          thread={{ ...baseThread, id: 't-disc-ui', host: 'peer-disc-ui' }}
          active
        />,
      );
    });

    // Click Ack all while page 2 disconnects -> shows incomplete banner + Retry Ack all + Undo.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.thread-answers-tool-btn.ack-all')!.click();
    });
    expect(container.querySelector('.thread-answers-notice')?.textContent).toContain(
      'Ack all paused before reaching older pages',
    );
    const retryBtn = container.querySelector<HTMLButtonElement>('.thread-answers-tool-btn.resume');
    const undoBtn = container.querySelector<HTMLButtonElement>('.thread-answers-tool-btn.undo');
    expect(retryBtn?.textContent).toContain('Retry Ack all');
    expect(undoBtn?.textContent).toContain('Undo');

    // Reconnect and click Retry Ack all -> completes remaining 70 answers, clears banner, keeps full Undo.
    disconnected = false;
    await act(async () => {
      retryBtn!.click();
    });
    expect(container.querySelector('.thread-answers-notice')).toBeNull();
    expect(container.querySelector('.thread-answers-tool-btn.resume')).toBeNull();
    const fullUndoBtn = container.querySelector<HTMLButtonElement>(
      '.thread-answers-tool-btn.undo',
    )!;
    expect(fullUndoBtn).not.toBeNull();

    // Clicking Undo reverses all 120 answers (50 + 70).
    await act(async () => {
      fullUndoBtn.click();
    });
    const unackedSeg = [
      ...container.querySelectorAll<HTMLButtonElement>('.thread-answers-seg'),
    ].find((b) => b.textContent?.includes('Unacked'))!;
    expect(unackedSeg.textContent).toContain('120+');
  });

  it('reports fetch failures via report() instead of rendering raw error text', async () => {
    mockedWorkflow.mockRejectedValue(new Error('boom'));
    await act(async () => {
      root.render(<ThreadAnswersPane thread={baseThread} active />);
    });
    expect(mockedReport).toHaveBeenCalledTimes(1);
    expect(container.textContent).not.toContain('boom');
    expect(container.textContent).toContain('Answers for this thread could not be loaded.');
  });
});
