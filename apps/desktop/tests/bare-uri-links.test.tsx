// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DecisionDock } from '../src/DecisionDock';
import { OpenBrief, OpenThread, ThreadDirectory, ThreadTitles } from '../src/hooks';
import { Markdown } from '../src/Markdown';
import { parseMarkdownTree } from '../src/markdownTree';
import { NeedsYou } from '../src/NeedsYou';
import { planReference } from '../src/PlanReference';
import { resetPlanStoreForTest } from '../src/planStore';
import { QuestionCard } from '../src/QuestionCard';
import type { Item, NeedsHuman, PlanSummary, Thread } from '../src/types';

const workflow = vi.fn();
vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  act: vi.fn(async () => ({})),
  workflow: (...args: unknown[]) => workflow(...args),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const BRIEF_UUID = 'c0485a13-d3de-4dc4-b990-bd990f3cb8d0';
const HEX_BRIEF_ID = 'a1b2c3d4e5f600001111222233334444';
const PLAN_UUID = '655030ad-1111-4222-8333-444455556666';
const THREAD_UUID = '4eef9043-7df0-448e-839d-e36ed9b0c2f6';
const UNKNOWN_THREAD_UUID = '99999999-8888-4777-8666-555555555555';

const PLANS: PlanSummary[] = [
  {
    id: BRIEF_UUID,
    threadId: 'brief-owner',
    kind: 'brief',
    title: 'Cluster Audit Brief',
    summary: 'Audit details',
    revision: 1,
    at: '2026-12-08T09:36:00Z',
  },
  {
    id: HEX_BRIEF_ID,
    threadId: 'brief-owner',
    kind: 'brief',
    title: 'Hex Prefixed Brief',
    summary: 'Non-UUID hex ID',
    revision: 1,
    at: '2026-12-08T09:37:00Z',
  },
  {
    id: PLAN_UUID,
    threadId: 'plan-owner',
    kind: 'plan',
    title: 'Rollout Plan',
    summary: '',
    revision: 2,
    at: '2026-12-08T09:38:00Z',
  },
];

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  resetPlanStoreForTest();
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
  workflow.mockImplementation(async (thread: string, operation: string) => {
    if (thread === '' && operation === 'plans') return { plans: PLANS };
    if (operation === 'prs' || operation === 'pr_index') return { prs: [], threads: [] };
    throw new Error(`unexpected ${operation}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function collectHastLinks(tree: unknown): Array<{ href: string; text: string }> {
  const found: Array<{ href: string; text: string }> = [];
  const walk = (node: unknown) => {
    if (!node || typeof node !== 'object') return;
    const el = node as {
      tagName?: string;
      properties?: { href?: string };
      children?: unknown[];
      value?: string;
    };
    if (el.tagName === 'a') {
      const text = (el.children ?? [])
        .map((child) => (child as { value?: string }).value ?? '')
        .join('');
      found.push({ href: String(el.properties?.href ?? ''), text });
    }
    for (const child of el.children ?? []) walk(child);
  };
  walk(tree);
  return found;
}

describe('bare brief:, plan:, artifact:, and thread: URI auto-linking', () => {
  it('parses planReference for full UUIDs, 8-char prefixes, >=8 hex prefixes, and UUID prefixes', () => {
    expect(planReference(`brief:${BRIEF_UUID}`)).toBe(BRIEF_UUID);
    expect(planReference('brief:c0485a13')).toBe('c0485a13');
    expect(planReference('brief:c0485a13-d3de')).toBe('c0485a13-d3de');
    expect(planReference('brief:a1b2c3d4e5f6')).toBe('a1b2c3d4e5f6');
    expect(planReference(`BRIEF:${BRIEF_UUID.toUpperCase()}`)).toBe(BRIEF_UUID);
    expect(planReference(`plan:${PLAN_UUID}`)).toBe(PLAN_UUID);
    expect(planReference('artifact:655030ad')).toBe('655030ad');
    expect(planReference('brief:1234567')).toBeUndefined();
    expect(planReference('plan:not-a-plan')).toBeUndefined();
  });

  it('auto-links bare brief:, plan:, artifact:, and thread: URIs in parseMarkdownTree without swallowing trailing punctuation or touching code/links', () => {
    const markdown = [
      `Details: brief:${BRIEF_UUID}.`,
      `Short (brief:c0485a13), prefix brief:a1b2c3d4e5f6; plan:${PLAN_UUID}: artifact:655030ad.`,
      `Thread: thread:${THREAD_UUID}, upper BRIEF:${BRIEF_UUID.toUpperCase()};`,
      'Inline code `brief:c0485a13`, all-digit `brief:12345678`, and `thread:4eef9043-7df0-448e-839d-e36ed9b0c2f6`.',
      `Explicit [My Brief](brief:${BRIEF_UUID}) and [brief:c0485a13](https://example.com).`,
      '```\n' + `brief:${BRIEF_UUID}\nplan:${PLAN_UUID}\nthread:${THREAD_UUID}\n` + '```',
    ].join('\n\n');

    const tree = parseMarkdownTree(markdown);
    expect(collectHastLinks(tree)).toEqual([
      { href: `brief:${BRIEF_UUID}`, text: `brief:${BRIEF_UUID}` },
      { href: 'brief:c0485a13', text: 'brief:c0485a13' },
      { href: 'brief:a1b2c3d4e5f6', text: 'brief:a1b2c3d4e5f6' },
      { href: `plan:${PLAN_UUID}`, text: `plan:${PLAN_UUID}` },
      { href: 'artifact:655030ad', text: 'artifact:655030ad' },
      { href: `thread:${THREAD_UUID}`, text: `thread:${THREAD_UUID}` },
      { href: `brief:${BRIEF_UUID}`, text: `BRIEF:${BRIEF_UUID.toUpperCase()}` },
      { href: `brief:${BRIEF_UUID}`, text: 'My Brief' },
      { href: 'https://example.com', text: 'brief:c0485a13' },
    ]);
  });

  it('keeps bare brief:<id> clickable as an internal link while the plan index is cold/unavailable', async () => {
    const openBrief = vi.fn();
    const openThread = vi.fn();
    // Simulate cold/in-flight plan index on first render.
    let resolveIndex!: (reply: { plans: PlanSummary[] }) => void;
    workflow.mockImplementationOnce(
      () =>
        new Promise<{ plans: PlanSummary[] }>((resolve) => {
          resolveIndex = resolve;
        }),
    );

    await act(async () => {
      root.render(
        <OpenBrief value={openBrief}>
          <OpenThread value={openThread}>
            <Markdown text={`Details: brief:${BRIEF_UUID}.`} breaks />
          </OpenThread>
        </OpenBrief>,
      );
    });

    const fallback = container.querySelector<HTMLAnchorElement>('a.internal-link');
    expect(fallback).not.toBeNull();
    expect(fallback!.getAttribute('href')).toBe(`brief:${BRIEF_UUID}`);
    expect(fallback!.textContent).toBe(`brief:${BRIEF_UUID}`);
    expect(container.textContent).toBe(`Details: brief:${BRIEF_UUID}.`);

    // Clicking while cold resolves the index on demand and opens via OpenBrief without jumping threads.
    await act(async () => {
      fallback!.click();
      resolveIndex({ plans: PLANS });
    });
    await vi.waitFor(() => expect(openBrief).toHaveBeenCalledTimes(1));
    expect(openBrief).toHaveBeenCalledWith(expect.objectContaining({ id: BRIEF_UUID }));
    expect(openThread).not.toHaveBeenCalled();
  });

  it('auto-links bare brief:, plan:, and thread: URIs in chat Markdown without double-linking code or explicit links', async () => {
    const openBrief = vi.fn();
    const openThread = vi.fn();
    const text = [
      `Details: brief:${BRIEF_UUID}.`,
      `Prefixes: (brief:c0485a13), brief:a1b2c3d4e5f6; plan:${PLAN_UUID}: thread:${THREAD_UUID}.`,
      `Unknown thread: thread:${UNKNOWN_THREAD_UUID}.`,
      'Code: `brief:c0485a13` and `brief:12345678`',
      `Explicit: [My Brief](brief:${BRIEF_UUID}) and [brief:c0485a13](https://example.com).`,
      '```\n' + `brief:${BRIEF_UUID}\n` + '```',
    ].join('\n\n');

    await act(async () => {
      root.render(
        <OpenBrief value={openBrief}>
          <OpenThread value={openThread}>
            <ThreadTitles value={{ [THREAD_UUID]: 'Devbox Chief of Staff' }}>
              <ThreadDirectory value={[]}>
                <Markdown text={text} breaks repoUrl="https://github.com/acme/app" />
              </ThreadDirectory>
            </ThreadTitles>
          </OpenThread>
        </OpenBrief>,
      );
    });
    await act(async () => {});

    const briefButtons = [
      ...container.querySelectorAll<HTMLButtonElement>('[data-link-kind="brief"]'),
    ];
    expect(briefButtons.map((b) => b.dataset.linkId)).toEqual([
      BRIEF_UUID,
      BRIEF_UUID,
      HEX_BRIEF_ID,
      BRIEF_UUID,
    ]);
    // Trailing `.` stays outside the first bare brief link.
    const firstParagraph = container.querySelector('p')!;
    expect(firstParagraph.textContent).toBe('Details: Cluster Audit BriefBrief.');
    expect(firstParagraph.lastChild?.textContent).toBe('.');

    // Clicking the bare brief link opens in the side pane without jumping threads.
    await act(async () => briefButtons[0].click());
    expect(openBrief).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ id: BRIEF_UUID, kind: 'brief', threadId: 'brief-owner' }),
    );
    expect(openThread).not.toHaveBeenCalled();

    // Bare plan:<uuid> links to its owner thread.
    const planButton = container.querySelector<HTMLButtonElement>('[data-link-kind="plan"]')!;
    expect(planButton.dataset.linkId).toBe(PLAN_UUID);
    await act(async () => planButton.click());
    expect(openThread).toHaveBeenCalledWith('plan-owner', {
      document: {
        id: `plan:${PLAN_UUID}`,
        kind: 'plan',
        threadId: 'plan-owner',
        artifactId: PLAN_UUID,
        artifactKind: 'plan',
      },
    });

    // Known bare thread:<uuid> opens that thread; unknown bare thread:<uuid> stays plain text.
    const threadButtons = [
      ...container.querySelectorAll<HTMLButtonElement>('[data-link-kind="thread"]'),
    ];
    expect(threadButtons).toHaveLength(1);
    expect(threadButtons[0].dataset.linkId).toBe(THREAD_UUID);
    expect(threadButtons[0].textContent).toBe('@Devbox Chief of Staff');
    await act(async () => threadButtons[0].click());
    expect(openThread).toHaveBeenCalledWith(THREAD_UUID);
    expect(container.textContent).toContain(`Unknown thread: thread:${UNKNOWN_THREAD_UUID}.`);

    // Inline code and fenced code blocks are not turned into links or PathChips.
    const inlineCodes = [...container.querySelectorAll('p code')];
    expect(inlineCodes.map((el) => el.textContent)).toEqual(['brief:c0485a13', 'brief:12345678']);
    expect(container.querySelectorAll('p a[href^="brief:"]')).toHaveLength(0);
    expect(container.querySelector('pre code')?.textContent).toBe(`brief:${BRIEF_UUID}\n`);

    // Explicit web link whose label looks like a bare brief URI is not double-linked.
    const webLinks = [...container.querySelectorAll<HTMLAnchorElement>('a.web-link')];
    expect(webLinks).toHaveLength(1);
    expect(webLinks[0].getAttribute('href')).toBe('https://example.com');
    expect(webLinks[0].textContent).toBe('brief:c0485a13');
  });

  it('auto-links bare brief:<uuid> in QuestionCard, NeedsYou context, and DecisionDock context and opens via OpenBrief without jumping threads', async () => {
    const openBrief = vi.fn();
    const openThread = vi.fn();
    const fail = (error: unknown) => {
      throw error;
    };
    const questionItem: Item = {
      id: 'q-item-1',
      seq: 1,
      threadId: 'chief',
      kind: 'question',
      state: 'pending',
      text: `Approve rollout? Details: brief:${BRIEF_UUID}.`,
      request: {
        id: 'req-1',
        question: true,
        questions: [
          {
            id: 'q1',
            question: `Approve rollout? Details: brief:${BRIEF_UUID}.`,
            options: ['Yes', 'No'],
          },
        ],
      },
    };
    const need: NeedsHuman = {
      id: 'need-bare-brief',
      dismissed: false,
      version: '1',
      threadId: 'chief',
      threadTitle: 'Devbox Chief of Staff',
      kind: 'decision',
      title: 'Approve rollout',
      blockedOn: 'Confirm rollout after reviewing brief.',
      context: `Details: brief:${BRIEF_UUID}. Inline \`brief:c0485a13\` stays code.`,
      question: questionItem,
      url: '',
      since: '2026-12-08T09:36:00Z',
      priority: 'p1',
    };

    await act(async () => {
      root.render(
        <OpenBrief value={openBrief}>
          <OpenThread value={openThread}>
            <ThreadDirectory value={[]}>
              <div className="question-only">
                <QuestionCard item={questionItem} fail={fail} alwaysOpen />
              </div>
              <div className="needs-only">
                <NeedsYou
                  needs={[need]}
                  threads={[
                    { id: 'chief', title: 'Devbox Chief of Staff', status: 'idle' } as Thread,
                  ]}
                  warps={[]}
                  openThread={openThread}
                  fail={fail}
                />
              </div>
              <div className="dock-only">
                <DecisionDock
                  threadId="chief"
                  decisions={[{ item: questionItem, need }]}
                  reveal={questionItem.id}
                  fail={fail}
                />
              </div>
            </ThreadDirectory>
          </OpenThread>
        </OpenBrief>,
      );
    });
    await act(async () => {});

    for (const selector of [
      '.question-only .question-prompt',
      '.needs-only .need-brief',
      '.dock-only .dock-context',
    ]) {
      const scope = container.querySelector(selector)!;
      expect(scope, selector).not.toBeNull();
      const chip = scope.querySelector<HTMLButtonElement>(
        `[data-link-kind="brief"][data-link-id="${BRIEF_UUID}"]`,
      );
      expect(chip, selector).not.toBeNull();
      expect(chip!.textContent).toBe('Cluster Audit BriefBrief');
      // Trailing `.` stays outside the clickable brief chip.
      expect(chip!.nextSibling?.textContent?.startsWith('.')).toBe(true);

      openBrief.mockClear();
      openThread.mockClear();
      await act(async () => chip!.click());
      expect(openBrief).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({ id: BRIEF_UUID, kind: 'brief', threadId: 'brief-owner' }),
      );
      expect(openThread).not.toHaveBeenCalled();
    }

    // Inline code inside NeedsYou context is not linkified.
    const needCode = container.querySelector('.needs-only .need-brief code');
    expect(needCode?.textContent).toBe('brief:c0485a13');
    expect(needCode?.closest('a, button')).toBeNull();
  });
});
