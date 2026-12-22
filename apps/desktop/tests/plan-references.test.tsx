// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { OpenBrief, OpenThread, ThreadDirectory } from '../src/hooks';
import { Markdown } from '../src/Markdown';
import { markdownUrl } from '../src/markdownTree';
import { planReference } from '../src/PlanReference';
import { peerThreadsStore } from '../src/rows';
import type { MentionCandidate } from '../src/threadMentions';
import type { PlanSummary, Thread } from '../src/types';

const workflow = vi.fn();
vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  workflow: (...args: unknown[]) => workflow(...args),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const BUILT = '655030ad-1111-4222-8333-444455556666';
const PLANNING = '9b1c4e2f-aaaa-4bbb-8ccc-dddddddddddd';
const TWIN_A = 'c0ffee00-0000-4000-8000-000000000001';
const TWIN_B = 'c0ffee00-0000-4000-8000-000000000002';
const TRASHED = 'deadbeef-0000-4000-8000-000000000003';
const BRIEF = 'b71ef000-0000-4000-8000-000000000004';

function plan(id: string, title: string, extra: Partial<PlanSummary> = {}): PlanSummary {
  return {
    id,
    threadId: `owner-of-${title}`,
    kind: 'plan',
    title,
    summary: '',
    revision: 3,
    at: '2026-11-20T12:00:00Z',
    ...extra,
  };
}

const plans = [
  plan(BUILT, 'Plan chips', { builtRevision: 3, buildRequest: 'build-1' }),
  plan(PLANNING, 'Remote rollout', { threadId: 'remote-owner' }),
  plan(TWIN_A, 'Twin A'),
  plan(TWIN_B, 'Twin B'),
  plan(TRASHED, 'Gone', { trashed: true }),
  plan(BRIEF, 'Research state', { kind: 'brief', threadId: 'brief-owner' }),
];

let root: Root;
let container: HTMLDivElement;
const open = vi.fn();

beforeEach(() => {
  workflow.mockImplementation(async (thread: string, operation: string) => {
    if (thread === '' && operation === 'plans') return { plans };
    throw new Error(`unexpected ${operation}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

async function render(text: string, repoUrl?: string, directory: MentionCandidate[] = []) {
  await act(async () => {
    root.render(
      <OpenThread value={open}>
        <ThreadDirectory value={directory}>
          <Markdown text={text} breaks repoUrl={repoUrl} />
        </ThreadDirectory>
      </OpenThread>,
    );
  });
  await act(async () => {});
}

const chips = () =>
  [...container.querySelectorAll<HTMLButtonElement>('[data-link-kind="plan"]')].map((chip) => [
    chip.dataset.linkId,
    chip.textContent,
  ]);

it('renders plan links and bare known IDs as chips that open the plan in its owner thread', async () => {
  await render(
    `See [the plan](plan:${BUILT}) and 9b1c4e2f, then ${PLANNING} again.\n\n` +
      'Unknown 12345678, ambiguous c0ffee00, trashed deadbeef, `9b1c4e2f` and\n\n```\n655030ad\n```',
  );
  expect(chips()).toEqual([
    [BUILT, 'Plan chipsApproved'],
    [PLANNING, 'Remote rolloutPlanning'],
    [PLANNING, 'Remote rolloutPlanning'],
  ]);
  expect(container.textContent).toContain('Unknown 12345678, ambiguous c0ffee00, trashed deadbeef');
  expect(container.querySelector('code')?.textContent).toBe('9b1c4e2f');
  expect(container.querySelector('pre')?.textContent).toContain('655030ad');
  expect(container.querySelectorAll('a')).toHaveLength(0);
  expect(workflow.mock.calls.filter(([, operation]) => operation === 'plans')).toHaveLength(1);

  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-link-kind="plan"]')!.click(),
  );
  expect(open).toHaveBeenCalledWith(`owner-of-Plan chips`, {
    document: {
      id: `plan:${BUILT}`,
      kind: 'plan',
      threadId: 'owner-of-Plan chips',
      artifactId: BUILT,
      artifactKind: 'plan',
    },
  });
});

it('takes a plan prefix the PR linker read as a commit SHA, and leaves an unknown link plain', async () => {
  await render(
    `Plan 655030ad landed; [old plan](plan:${'0'.repeat(8)}) is gone.`,
    'https://github.com/acme/app',
  );
  expect(chips()).toEqual([[BUILT, 'Plan chipsApproved']]);
  expect(container.textContent).toContain('old plan is gone.');
});

it('keeps a commit named as owner/repo@sha a commit, even when a plan ID starts with it', async () => {
  await render('Fixed in acme/hardware@655030ad.', 'https://github.com/acme/app');
  expect(chips()).toEqual([]);
  expect(container.textContent).toBe('Fixed in acme/hardware@655030ad.');
});

it('shows Building while the owner works on the request Build started, and Approved after', async () => {
  const owner = (status: MentionCandidate['status']): MentionCandidate[] => [
    {
      id: 'owner-of-Plan chips',
      title: 'Owner',
      placement: 'active',
      status,
      requestId: 'build-1',
    },
  ];
  await render(`See ${BUILT}.`, undefined, owner('running'));
  expect(chips()).toEqual([[BUILT, 'Plan chipsBuilding']]);
  await render(`See ${BUILT}.`, undefined, owner('idle'));
  expect(chips()).toEqual([[BUILT, 'Plan chipsApproved']]);
});

it('updates Building to Approved from peerThreadsStore when a remote owner finishes without changing ThreadDirectory', async () => {
  const peerBase = {
    id: 'owner-of-Plan chips',
    title: 'Owner',
    placement: 'active',
    host: 'vm-remote',
    requestId: 'build-1',
  } as Thread;
  try {
    peerThreadsStore.set([{ ...peerBase, status: 'running' }]);
    await render(`See ${BUILT}.`, undefined, []);
    expect(chips()).toEqual([[BUILT, 'Plan chipsBuilding']]);
    await act(async () => {
      peerThreadsStore.set([{ ...peerBase, status: 'idle' }]);
    });
    expect(chips()).toEqual([[BUILT, 'Plan chipsApproved']]);
  } finally {
    peerThreadsStore.set([]);
  }
});

it('reads only plan IDs from plan links', () => {
  expect(planReference(`plan:${BUILT}`)).toBe(BUILT);
  expect(planReference('plan:655030ad')).toBe('655030ad');
  expect(planReference('plan:not-a-plan')).toBeUndefined();
  expect(markdownUrl(`plan:${BUILT}`, 'href')).toBe(`plan:${BUILT}`);
});

it('renders a brief link as a brief chip that opens via OpenBrief without jumping threads when provided, and falls back to OpenThread otherwise', async () => {
  const openBrief = vi.fn();
  await act(async () => {
    root.render(
      <OpenBrief value={openBrief}>
        <OpenThread value={open}>
          <ThreadDirectory value={[]}>
            <Markdown text={`Read [the brief](brief:${BRIEF}) and ${BRIEF.slice(0, 8)}.`} breaks />
          </ThreadDirectory>
        </OpenThread>
      </OpenBrief>,
    );
  });
  await act(async () => {});
  const briefChips = container.querySelectorAll<HTMLButtonElement>('[data-link-kind="brief"]');
  expect(briefChips).toHaveLength(2);
  expect([briefChips[0].dataset.linkId, briefChips[0].textContent]).toEqual([
    BRIEF,
    'Research stateBrief',
  ]);
  expect(briefChips[0].querySelector('.plan-state.brief')).not.toBeNull();
  expect(markdownUrl(`brief:${BRIEF}`, 'href')).toBe(`brief:${BRIEF}`);

  await act(async () => briefChips[0].click());
  expect(openBrief).toHaveBeenCalledTimes(1);
  expect(openBrief).toHaveBeenCalledWith(
    expect.objectContaining({ id: BRIEF, kind: 'brief', threadId: 'brief-owner' }),
  );
  expect(open).not.toHaveBeenCalled();

  await act(async () => briefChips[1].click());
  expect(openBrief).toHaveBeenCalledTimes(2);
  expect(open).not.toHaveBeenCalled();

  // Without OpenBrief context, falls back to OpenThread.
  await render(`Read [the brief](brief:${BRIEF}).`);
  const fallbackChip = container.querySelector<HTMLButtonElement>('[data-link-kind="brief"]')!;
  await act(async () => fallbackChip.click());
  expect(open).toHaveBeenCalledWith('brief-owner', {
    document: {
      id: `plan:${BRIEF}`,
      kind: 'plan',
      threadId: 'brief-owner',
      artifactId: BRIEF,
      artifactKind: 'brief',
    },
  });
});
