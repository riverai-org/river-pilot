// @vitest-environment jsdom
import { setHostsForTest } from '../src/hosts';
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Actions, DaemonCapabilities, Files } from '../src/hooks';
import { NeedsYou, openNeeds, threadNeedCounts, threadNeeds } from '../src/NeedsYou';
import {
  declaredNeedId,
  latestHumanItem,
  followNotificationClicks,
  needTarget,
  notificationDestination,
  type NotificationTarget,
} from '../src/needNavigation';
import { Transcript } from '../src/ThreadChat';
import { revealTranscriptItem } from '../src/transcriptAnchor';
import { Daily } from '../src/Daily';
import { QuestionCard } from '../src/QuestionCard';
import { backend } from '../src/api';
import { applyMetadataEvent } from '../src/state';
import {
  defaultConfig,
  type Item,
  type NeedsHuman,
  type PullRequest,
  type Snapshot,
  type Thread,
  type Warp,
} from '../src/types';
import { RecordPane } from '../src/RecordPane';
import { OPEN_WORKSPACE_VIEW } from '../src/workspace';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
const heard = new Map<string, Set<() => void>>();
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    const handlers = heard.get(event) ?? new Set();
    handlers.add(handler);
    heard.set(event, handlers);
    return () => handlers.delete(handler);
  }),
}));
vi.mock('../src/api', () => ({
  act: vi.fn(),
  backend: vi.fn(),
  workflow: vi.fn().mockResolvedValue({
    events: [],
    before: null,
    stats: {
      threads: { running: 0, waiting: 0, idle: 0, failed: 0 },
      warpsActive: 0,
      prs: { open: 0, green: 0, awaitingApproval: 0 },
      questionsPending: 0,
      workersSpawnedToday: 0,
      prsMergedToday: 0,
    },
  }),
}));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));

const thread = (id: string, parent?: string): Thread => ({
  id,
  parent,
  title: id,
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
});
const mergeReadyPr: PullRequest = {
  id: 'pr',
  threadId: 'owner',
  url: 'https://github.com/acme/app/pull/1234',
  title: 'Ready change',
  number: 1234,
  state: 'OPEN',
  isDraft: false,
  headRefName: 'work',
  headRefOid: 'abc',
  baseRefName: 'main',
  reviewDecision: 'APPROVED',
  checks: 'passed',
  checkDetails: [{ name: 'Tests', state: 'passed', link: '' }],
  mergeable: 'MERGEABLE',
  mergeStateStatus: 'CLEAN',
  readyToMerge: true,
  mergedAt: null,
  lastCheckedAt: new Date().toISOString(),
  error: null,
};
const need = (kind: NeedsHuman['kind'], threadId = 'owner'): NeedsHuman => ({
  id: kind,
  kind,
  pr: kind === 'pr_approval' ? mergeReadyPr : undefined,
  dismissed: false,
  version: 'v1',
  threadId,
  threadTitle: `Thread ${threadId}`,
  title: `Title ${kind}`,
  url: kind.startsWith('pr_') ? 'https://github.com/acme/app/pull/1234' : `thread:${threadId}`,
  since: '2026-10-20T12:00:00Z',
  itemId: `${kind}-item`,
});
const all = ['pr_approval', 'question', 'approval', 'decision'].map((kind) =>
  need(kind as NeedsHuman['kind']),
);
let container: HTMLDivElement;
let root: Root;
const openThread = vi.fn();
const fail = vi.fn();
const action = vi.fn().mockResolvedValue({});
const answer = vi.fn().mockResolvedValue(undefined);

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  for (const observer of ['ResizeObserver', 'IntersectionObserver'])
    vi.stubGlobal(
      observer,
      class {
        observe() {}
        disconnect() {}
      },
    );
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.clearAllMocks();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});
/** This window's daemon's capabilities; Done needs `complete_need`. */
let hub: readonly string[] = ['complete_need'];
const render = (
  needs: NeedsHuman[],
  selectedThreadId?: string,
  threads: Thread[] = [thread('owner')],
  warps: Warp[] = [],
) =>
  act(async () =>
    root.render(
      <DaemonCapabilities value={hub}>
        <Actions.Provider value={{ act: action, answer, explain: vi.fn() }}>
          <NeedsYou
            needs={needs}
            threads={threads}
            warps={warps}
            selectedThreadId={selectedThreadId}
            openThread={openThread}
            filesOf={() => ({ host: null, openDocument: vi.fn() })}
            fail={fail}
          />
        </Actions.Provider>
      </DaemonCapabilities>,
    ),
  );

it("shows a picture in a decision's context, read from its declaring thread's folder", async () => {
  const readImage = vi.fn().mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const decision: NeedsHuman = {
    ...need('decision'),
    context: 'Two builds, side by side.\n\n![both builds](out/compare.png)',
    question: {
      id: 'decision-item',
      threadId: 'owner',
      kind: 'question',
      state: 'pending',
      text: 'Which build?',
      request: {
        id: 'which',
        question: true,
        blocking: false,
        questions: [{ id: 'which', question: 'Which build?', options: ['Left', 'Right'] }],
      },
    } as Item,
  };
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: false, readImage }}>
        <Actions.Provider value={{ act: action, answer, explain: vi.fn() }}>
          <NeedsYou
            needs={[decision]}
            threads={[thread('owner')]}
            warps={[]}
            openThread={openThread}
            filesOf={() => ({ cwd: '/work/owner', host: null, openDocument: vi.fn() })}
            fail={fail}
          />
        </Actions.Provider>
      </Files.Provider>,
    ),
  );
  await act(async () => {});

  expect(readImage).toHaveBeenCalledWith('out/compare.png', '/work/owner', null);
  const picture = container.querySelector('.need-brief img');
  expect(picture?.getAttribute('alt')).toBe('both builds');
  expect(picture?.getAttribute('src')).toBe('data:image/png;base64,AAAA');
  expect(fail).not.toHaveBeenCalled();
});

it('opens grouped needs in the workspace through its view, badge event, shortcut and document request', async () => {
  const reveal = vi.fn();
  const renderPane = (document = '', needs = all) =>
    act(async () =>
      root.render(
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={null}
          config={{ ...defaultConfig, keys: { open_needs: 'mod+alt+n' } }}
          warps={[]}
          threads={[thread('owner')]}
          thread={{ ...thread('owner'), document }}
          reveal={reveal}
          openPalette={vi.fn()}
          fail={fail}
          select={openThread}
          openNeed={openThread}
          dates={{ from: '2026-10-20', to: '2026-10-21' }}
          setDates={vi.fn()}
          needsHuman={needs}
        />,
      ),
    );
  const close = async () => {
    await act(async () =>
      container.querySelector<HTMLButtonElement>('[aria-label="Close Status board"]')!.click(),
    );
    expect(container.querySelector('.needs-human')).toBeNull();
  };
  const checkPane = () => {
    expect(
      container.querySelector('.document-pane #panel-needs:not([hidden]) .needs-human'),
    ).not.toBeNull();
    expect(container.querySelectorAll('#panel-needs [data-need-id]')).toHaveLength(all.length);
  };
  await renderPane('', [...all].reverse());
  expect(container.querySelector('.needs-human')).toBeNull();
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.workspace-empty button[aria-label="Status board"]')!
      .click(),
  );
  checkPane();
  expect(
    [...container.querySelectorAll('.needs-group')].map((group) =>
      group.getAttribute('aria-label'),
    ),
  ).toEqual(['PR approvals', 'Decisions']);
  expect(container.querySelector('[data-need-id]')?.getAttribute('data-kind')).toBe('pr_approval');
  await close();
  await act(async () =>
    window.dispatchEvent(new CustomEvent(OPEN_WORKSPACE_VIEW, { detail: 'needs' })),
  );
  checkPane();
  expect(reveal).toHaveBeenCalled();
  await close();
  const shortcut = new KeyboardEvent('keydown', {
    key: 'n',
    code: 'KeyN',
    ctrlKey: true,
    altKey: true,
    cancelable: true,
  });
  await act(async () => window.dispatchEvent(shortcut));
  expect(shortcut.defaultPrevented).toBe(true);
  checkPane();
  await close();
  await renderPane('needs');
  checkPane();
  await renderPane('needs', []);
  expect(container.querySelector('#panel-needs')?.textContent).toContain('Nothing needs you.');
  await close();
  await act(async () =>
    window.dispatchEvent(new CustomEvent(OPEN_WORKSPACE_VIEW, { detail: 'status' })),
  );
  expect(container.querySelector('#panel-needs:not([hidden]) .status-board')).not.toBeNull();
  await close();
  await renderPane('status');
  checkPane();
  expect(fail).not.toHaveBeenCalled();
});

it('shows global needs only to delegates, and owned/subtree/via needs elsewhere', () => {
  const owner = thread('owner');
  const child = thread('child', 'owner');
  const grandchild = thread('grandchild', 'child');
  const other = thread('other');
  const threads = [grandchild, other, child, owner];
  const needs = [
    need('question'),
    need('approval', 'grandchild'),
    need('decision', 'other'),
    { ...need('pr_approval'), via: 'grandchild' },
  ];
  expect(threadNeeds(needs, { ...other, delegate: true }, threads)).toEqual(needs);
  expect(threadNeeds(needs, owner, threads)).toEqual([needs[0], needs[1], needs[3]]);
  expect(threadNeeds(needs, child, threads)).toEqual([needs[1], needs[3]]);
  expect(threadNeeds(needs, other, threads)).toEqual([needs[2]]);
  expect(
    threadNeeds(needs, { ...owner, parent: 'grandchild' }, [
      ...threads.slice(0, -1),
      { ...owner, parent: 'grandchild' },
    ]),
  ).toEqual([needs[0], needs[1], needs[3]]);
});

it('counts open in-thread items per thread, matching DecisionDock and ApprovalPanel while keeping global Needs you intact', () => {
  const pendingDecision = (threadId: string, id: string, ownerHost?: string): NeedsHuman => ({
    ...need('decision', threadId),
    id: `decision:${threadId}:${id}`,
    declaredKind: 'decision',
    ownerHost,
    question: {
      id,
      threadId,
      kind: 'question',
      state: 'pending',
      text: `Decide ${id}?`,
      request: {
        id,
        question: true,
        blocking: false,
        questions: [{ id, question: `Decide ${id}?`, options: ['Yes', 'No'] }],
      },
    },
  });
  const chiefDecisions = Array.from({ length: 16 }, (_, index) =>
    pendingDecision('eda-chief', `q-${index}`, 'eda'),
  );
  const needs: NeedsHuman[] = [
    ...chiefDecisions,
    // Non-in-thread items on eda-chief stay in global Needs you, not the per-thread badge.
    { ...need('pr_approval', 'eda-chief'), id: 'eda-pr', ownerHost: 'eda' },
    {
      ...need('decision', 'eda-chief'),
      id: 'eda-legacy',
      declaredKind: 'decision',
      legacy: true,
      ownerHost: 'eda',
    },
    {
      ...need('decision', 'eda-chief'),
      id: 'eda-action',
      declaredKind: 'action',
      ownerHost: 'eda',
    },
    { ...pendingDecision('eda-chief', 'q-dismissed', 'eda'), dismissed: true },
    {
      ...pendingDecision('eda-chief', 'q-already-answered', 'eda'),
      question: {
        ...pendingDecision('eda-chief', 'q-already-answered', 'eda').question!,
        state: 'resolved',
      },
    },
    { ...need('pr_blocked', 'eda-chief'), id: 'eda-ci', ownerHost: 'eda' },
    // Sibling and retired threads on the same host get their own badges, never rolled onto Chief of Staff.
    {
      ...need('question', 'eda-sibling'),
      id: 'item:eda-sibling:sq-1',
      itemId: 'sq-1',
      ownerHost: 'eda',
    },
    {
      ...need('approval', 'eda-sibling'),
      id: 'item:eda-sibling:sa-1',
      itemId: 'sa-1',
      ownerHost: 'eda',
    },
    pendingDecision('eda-retired', 'rq-1', 'eda'),
    // Other hosts each keep their own exact counts.
    pendingDecision('vm-chief', 'vm-q-1', 'vm'),
    pendingDecision('mac-worker', 'mac-q-1', 'mac'),
  ];
  const counts = threadNeedCounts(needs);
  expect(counts.get('eda-chief')).toBe(16);
  expect(counts.get('eda-sibling')).toBe(2);
  expect(counts.get('eda-retired')).toBe(1);
  expect(counts.get('vm-chief')).toBe(1);
  expect(counts.get('mac-worker')).toBe(1);
  // Global Needs you still lists pr_approval, legacy, action, the un-reconciled answered decision,
  // sibling, retired, and other hosts (all undismissed human needs).
  expect(openNeeds(needs)).toHaveLength(16 + 3 + 1 + 2 + 1 + 1 + 1);

  // Open control items merge without double-counting, resolved items drop, dismissed cards whose
  // question item is still pending stay counted (matching DecisionDock), and held answers subtract.
  const dismissedQuestion = pendingDecision('eda-chief', 'q-dismissed', 'eda').question!;
  const items: Item[] = [
    // Duplicate of eda-chief's q-0: must not double-count.
    chiefDecisions[0].question!,
    // q-1 resolved in state.items before needsHuman refreshed: drops immediately.
    { ...chiefDecisions[1].question!, state: 'resolved' },
    // Dismissed decision whose question item is still pending in state.items: counted like DecisionDock.
    dismissedQuestion,
    // Pending question only in state.items (e.g. peer sync before needsHuman arrives): counted.
    { id: 'item-only-q', threadId: 'vm-chief', kind: 'question', state: 'pending', text: 'Wait?' },
    // Pending approval only in state.items: counted.
    { id: 'item-only-a', threadId: 'mac-worker', kind: 'approval', state: 'pending', text: 'Run?' },
  ];
  const held = new Map<string, ReadonlySet<string>>([['eda-chief', new Set(['q-2'])]]);
  const merged = threadNeedCounts(needs, items, held);
  expect(merged.get('eda-chief')).toBe(15); // 16 - q-1 (resolved) - q-2 (held) + q-dismissed (still pending in items)
  expect(merged.get('vm-chief')).toBe(2); // vm-q-1 + item-only-q
  expect(merged.get('mac-worker')).toBe(2); // mac-q-1 + item-only-a
  expect(threadNeedCounts([]).size).toBe(0);
});

it('reveals saved answers restored before hosts load once the host list arrives', async () => {
  vi.resetModules();
  const outbox = await import('../src/outbox');
  const hosts = await import('../src/hosts');
  const drafts = await import('../src/composerDrafts');
  expect(drafts.currentComposeHosts()).toBeUndefined();
  const peerHostId = '11111111-1111-1111-1111-111111111111';
  // Production startup order: restore saved outbox answers before mounting App or loading hosts.
  outbox.loadOutbox(
    [],
    [
      {
        id: 'saved-ans-1',
        host: peerHostId,
        threadId: 'eda-chief',
        question: 'eda-q-0',
        answers: { 'eda-q-0': { selected: ['Yes'], text: '' } },
        createdAt: '2026-12-07T00:01:00Z',
      },
    ],
  );
  let allHeld: ReadonlyMap<string, ReadonlySet<string>> = new Map();
  let threadHeld: ReadonlySet<string> = new Set();
  function Probe() {
    allHeld = outbox.useAllHeldAnswers();
    threadHeld = outbox.useHeldAnswers('eda-chief');
    return null;
  }
  await act(async () => root.render(<Probe />));
  // Before hosts are known, saved peer answers stay hidden without poisoning the cache.
  expect(allHeld.size).toBe(0);
  expect(threadHeld.size).toBe(0);
  // Loading hosts without another outbox event immediately invalidates the cache and reveals the answer.
  await act(async () =>
    hosts.setHostsForTest({
      self: { id: '22222222-2222-2222-2222-222222222222', name: 'mac' },
      hosts: [{ id: peerHostId, name: 'eda', state: 'reconnecting', synced: false }],
      config: { defaultHost: '', hosts: [] },
    }),
  );
  expect([...(allHeld.get('eda-chief') ?? [])]).toEqual(['eda-q-0']);
  expect([...threadHeld]).toEqual(['eda-q-0']);
  expect(outbox.answerSnapshot('eda-chief', 'eda-q-0')?.state).toBe('waiting');
});

it('keeps blocked and pending PR needs in owning, subtree and via views but not the global delegate view', () => {
  const owner = thread('owner');
  const child = thread('child', 'owner');
  const other = thread('other');
  const needs = [
    need('pr_blocked'),
    need('pr_pending', 'child'),
    { ...need('pr_blocked', 'other'), via: 'child' },
    need('pr_pending', 'other'),
    need('decision', 'other'),
  ];
  const threads = [owner, child, other];
  expect(threadNeeds(needs, { ...other, delegate: true }, threads)).toEqual([needs[4]]);
  expect(threadNeeds(needs, owner, threads)).toEqual(needs.slice(0, 3));
  expect(threadNeeds(needs, child, threads)).toEqual(needs.slice(1, 3));
  expect(threadNeeds(needs, other, threads)).toEqual(needs.slice(2));
});

it('excludes blocked and pending PR needs from global needs, counts and dismissed needs', async () => {
  const reviews = ['pr_blocked', 'pr_pending'].flatMap((kind) =>
    [false, true].map((dismissed) => ({
      ...need(kind as NeedsHuman['kind']),
      id: `${kind}-${dismissed}`,
      dismissed,
    })),
  );
  await render(reviews);
  expect(container.children).toHaveLength(0);
  await render([...reviews, need('question'), { ...need('pr_approval'), dismissed: true }]);
  expect(container.querySelector('.count')?.textContent).toBe('1');
  const toggle = container.querySelector<HTMLButtonElement>(
    '.needs-dismissed > h2.section-heading > .section-toggle',
  )!;
  expect(toggle.textContent).toContain('Dismissed');
  expect(toggle.querySelector('.count')?.textContent).toBe('1');
  await act(async () => toggle.click());
  expect(
    [...container.querySelectorAll('[data-kind]')].map((item) => item.getAttribute('data-kind')),
  ).toEqual(['question', 'pr_approval']);
  await render([need('pr_approval')]);
  expect(container.querySelector('.need-kind')?.textContent).toContain('PR');
  expect(container.querySelector('.count')?.textContent).toBe('1');
});

const decisionQuestion = (): NeedsHuman => ({
  ...need('decision'),
  blockedOn: 'The release target determines which validation job can run.',
  question: {
    id: 'decision-question',
    threadId: 'owner',
    kind: 'question',
    state: 'pending',
    text: 'Which release target should I validate?',
    request: {
      id: 'decision-question',
      question: true,
      blocking: false,
      questions: [
        {
          id: 'target',
          question: 'Which release target should I validate?',
          options: ['Staging', 'Production'],
        },
      ],
    },
  },
});

it('answers a non-blocking decision inline and removes it on the needs update', async () => {
  const decision = decisionQuestion();
  const approval = { ...need('pr_approval'), action: 'merge' as const };
  await render([decision, approval]);
  const groups = [...container.querySelectorAll('.needs-group')];
  expect(groups.map((group) => group.getAttribute('aria-label'))).toEqual([
    'PR approvals',
    'Decisions',
  ]);
  const card = container.querySelector('.need-question')!;
  expect(card.textContent).toContain(decision.question!.text);
  expect(card.querySelector('.need-why')?.textContent).toBe(`Why: ${decision.blockedOn}`);
  expect(card.querySelector('.need-thread')?.textContent).toBe('@Thread owner');
  expect(card.querySelector('.question-paused')).toBeNull();
  expect(card.querySelector('.need-done, .need-dismiss')).toBeNull();
  await act(async () => card.querySelector('summary')!.click());
  const options = [...card.querySelectorAll<HTMLButtonElement>('.question-option')];
  expect(options.map((option) => option.querySelector('.markdown')?.textContent)).toEqual([
    'Staging',
    'Production',
  ]);
  const input = card.querySelector<HTMLTextAreaElement>('textarea')!;
  await act(async () => options[0].click());
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      'Use the release candidate.',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => card.querySelector<HTMLButtonElement>('button[type="submit"]')!.click());
  expect(answer).toHaveBeenCalledExactlyOnceWith('owner', 'decision-question', {
    target: { selected: ['Staging'], text: 'Use the release candidate.' },
  });
  // The card reads as answered on submit rather than sitting disabled.
  expect(card.querySelector('fieldset')).toBeNull();
  expect(card.querySelector('.question-answered-value')?.textContent).toBe(
    'Staging · Use the release candidate.',
  );
  expect(action).not.toHaveBeenCalled();
  await render([approval]);
  expect(container.querySelector('.need-question')).toBeNull();
  expect(container.querySelector('.count')?.textContent).toBe('1');
  expect(fail).not.toHaveBeenCalled();
});

it('keys a PR row as the daemon does: whole numeric segment, case-sensitive scheme and host', async () => {
  const prNeed = (id: string, url: string): NeedsHuman => ({
    ...need('pr_approval'),
    id,
    url,
    pr: undefined,
  });
  await render([prNeed('a', 'https://github.com/acme/app/pull/1234')]);
  const row = container.querySelector('[data-kind="pr_approval"]');
  for (const url of [
    'https://github.com/acme/app/pull/1234abc',
    'HTTPS://GITHUB.COM/acme/app/pull/1234',
  ]) {
    await render([prNeed('b', url)]);
    expect(container.querySelector('[data-kind="pr_approval"]')).not.toBe(row);
  }
});

it('keeps a PR row in place and in order when another host or URL form represents it', async () => {
  const prNeed = (id: string, number: number, url: string, prUrl?: string): NeedsHuman => ({
    ...need('pr_approval'),
    id,
    url,
    pr: prUrl ? { ...mergeReadyPr, number, url: prUrl } : undefined,
  });
  const other = prNeed(
    'pr_approval:other',
    77,
    'https://github.com/acme/app/pull/77',
    'https://github.com/acme/app/pull/77',
  );
  const order = () =>
    [...container.querySelectorAll<HTMLLIElement>('[data-kind="pr_approval"]')].map(
      (row) => row.dataset.needId,
    );
  const row = () => container.querySelectorAll<HTMLLIElement>('[data-kind="pr_approval"]')[0];
  await render([
    prNeed('pr_approval:vm', 1234, 'https://github.com/acme/app/pull/1234/files'),
    other,
  ]);
  const before = row();
  expect(order()).toEqual(['pr_approval:vm', 'pr_approval:other']);
  for (const [id, url, prUrl] of [
    [
      'pr_approval:vm',
      'https://github.com/acme/app/pull/1234/files',
      'https://github.com/acme/app/pull/1234',
    ],
    ['pr_approval:alpha', 'https://github.com/ACME/App/pull/1234', undefined],
    ['pr_approval:beta', 'https://github.com/acme/app/pull/001234/files', undefined],
  ] as const) {
    await render([other, prNeed(id, 1234, url, prUrl)]);
    expect(row()).toBe(before);
    expect(order()).toEqual([id, 'pr_approval:other']);
  }
});

it('keeps rows where they were first shown and puts a new need after them', async () => {
  const first: NeedsHuman = { ...need('decision'), id: 'decision-1', title: 'First' };
  const second: NeedsHuman = { ...need('decision'), id: 'decision-2', title: 'Second' };
  const third: NeedsHuman = { ...need('decision'), id: 'decision-3', title: 'Third' };
  await render([first, second]);
  const rows = () => [...container.querySelectorAll<HTMLLIElement>('.needs-group li')];
  const before = rows();
  await render([third, second, first]);
  expect(rows().map((row) => row.dataset.needId)).toEqual([
    'decision-1',
    'decision-2',
    'decision-3',
  ]);
  expect(rows()[0]).toBe(before[0]);
  expect(rows()[1]).toBe(before[1]);
  await render([third, second]);
  expect(rows().map((row) => row.dataset.needId)).toEqual(['decision-2', 'decision-3']);
});

it('forgets a need that left, so it comes back after the rows shown meanwhile', async () => {
  const decision = (id: string): NeedsHuman => ({ ...need('decision'), id, title: id });
  const ids = () =>
    [...container.querySelectorAll<HTMLLIElement>('.needs-group li')].map(
      (row) => row.dataset.needId,
    );
  await render([decision('one'), decision('two'), decision('three')]);
  await render([decision('one'), decision('three')]);
  expect(ids()).toEqual(['one', 'three']);
  await render([decision('four'), decision('three'), decision('one')]);
  expect(ids()).toEqual(['one', 'three', 'four']);
  await render([decision('two'), decision('one'), decision('three'), decision('four')]);
  expect(ids()).toEqual(['one', 'three', 'four', 'two']);
});

const prioritized = (id: string, priority?: NeedsHuman['priority']): NeedsHuman => ({
  ...need('decision'),
  id,
  title: id,
  priority,
});
const cards = () => [...container.querySelectorAll<HTMLLIElement>('.needs-group > ul > li')];
const cardIds = () => cards().map((row) => row.dataset.needId);

it('orders cards by priority, p0 first and one without a priority last, behind what pauses a thread', async () => {
  await render([
    prioritized('none'),
    prioritized('p3', 'p3'),
    { ...need('approval'), id: 'approval' },
    prioritized('p1', 'p1'),
    prioritized('p0', 'p0'),
    prioritized('p2', 'p2'),
    { ...need('question'), id: 'question' },
  ]);
  expect(cardIds()).toEqual(['approval', 'question', 'p0', 'p1', 'p2', 'p3', 'none']);
});

it('keeps cards of one priority where they were first shown and puts a new one after them', async () => {
  await render([prioritized('a', 'p1'), prioritized('b', 'p2'), prioritized('c', 'p1')]);
  expect(cardIds()).toEqual(['a', 'c', 'b']);
  const [a, c, b] = cards();
  await render([
    prioritized('d', 'p1'),
    prioritized('e'),
    prioritized('c', 'p1'),
    prioritized('urgent', 'p0'),
    prioritized('b', 'p2'),
    prioritized('a', 'p1'),
  ]);
  expect(cardIds()).toEqual(['urgent', 'a', 'c', 'd', 'b', 'e']);
  expect(cards()[1]).toBe(a);
  expect(cards()[2]).toBe(c);
  expect(cards()[4]).toBe(b);
});

it('moves a card whose priority changes to its new priority once, then keeps it there', async () => {
  await render([
    prioritized('a', 'p1'),
    prioritized('b', 'p2'),
    prioritized('c', 'p2'),
    prioritized('d', 'p1'),
  ]);
  expect(cardIds()).toEqual(['a', 'd', 'b', 'c']);
  const moved = cards()[3];
  // A board update raises c to p1: it goes after the cards already there, as a new p1 card would.
  const raised = { ...prioritized('c', 'p1'), version: 'v2' };
  await render([prioritized('a', 'p1'), prioritized('b', 'p2'), raised, prioritized('d', 'p1')]);
  expect(cardIds()).toEqual(['a', 'd', 'c', 'b']);
  expect(cards()[2]).toBe(moved);
  // Refreshes in another order and a new card of its priority leave it there.
  for (const needs of [
    [prioritized('d', 'p1'), raised, prioritized('b', 'p2'), prioritized('a', 'p1')],
    [
      prioritized('e', 'p1'),
      prioritized('d', 'p1'),
      raised,
      prioritized('b', 'p2'),
      prioritized('a', 'p1'),
    ],
  ])
    await render(needs);
  expect(cardIds()).toEqual(['a', 'd', 'c', 'e', 'b']);
  expect(cards()[2]).toBe(moved);
  // Lowered to p3, it goes after the p2 card.
  await render([
    { ...raised, priority: 'p3', version: 'v3' },
    prioritized('e', 'p1'),
    prioritized('d', 'p1'),
    prioritized('b', 'p2'),
    prioritized('a', 'p1'),
  ]);
  expect(cardIds()).toEqual(['a', 'd', 'e', 'b', 'c']);
  expect(cards()[4]).toBe(moved);
});

describe('a card being answered on Needs you', () => {
  const port: NeedsHuman = { ...decisionQuestion(), id: 'port', priority: 'p2' };
  const other = prioritized('other', 'p3');
  const first = prioritized('first', 'p1');
  const raised = (needs: NeedsHuman[]) =>
    needs.map((each) =>
      each.id === 'other' ? { ...each, priority: 'p0' as const, version: 'v2' } : each,
    );

  // Each case changes the list around `port` while its answer is being typed, then a board update
  // raises a card above it and a new p0 card arrives; it keeps its card, what was typed and focus.
  it.each([
    { when: 'as it first shows', start: [port, other], change: (held: NeedsHuman[]) => held },
    {
      when: 'after a priority change sorts a card above it',
      start: [port, other],
      change: raised,
    },
    {
      when: 'after a more urgent card arrives above it',
      start: [port, other],
      change: (held: NeedsHuman[]) => [prioritized('urgent', 'p0'), ...held],
    },
    {
      when: 'after a card above it is dismissed',
      start: [first, port, other],
      change: (held: NeedsHuman[]) => held.map((each) => ({ ...each, dismissed: each === first })),
    },
  ])('keeps it $when', async ({ start, change }) => {
    await render(start);
    const card = () => container.querySelector<HTMLLIElement>('[data-need-id="port"]')!;
    const row = card();
    await act(async () => row.querySelector('summary')!.click());
    const field = row.querySelector<HTMLTextAreaElement>('textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        field,
        'Half an answer',
      );
      field.dispatchEvent(new Event('input', { bubbles: true }));
    });
    field.focus();
    const held = change(start);
    await render(held);
    await render([prioritized('newest', 'p0'), ...raised(held)]);
    expect(cardIds().indexOf('port')).toBeGreaterThan(0);
    expect(card()).toBe(row);
    expect(row.querySelector('textarea')).toBe(field);
    expect(field.value).toBe('Half an answer');
    expect(document.activeElement).toBe(field);
  });
});

it('keeps a redeclared decision in its row with a clean card for the new question', async () => {
  const first = decisionQuestion();
  await render([first]);
  const row = container.querySelector<HTMLLIElement>('.need-question')!;
  await act(async () => row.querySelector('summary')!.click());
  const input = row.querySelector<HTMLTextAreaElement>('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      'Half an answer',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const redeclared: NeedsHuman = {
    ...first,
    version: 'decision-question-2',
    question: {
      ...first.question!,
      id: 'decision-question-2',
      text: 'Which region should I deploy?',
      request: {
        ...first.question!.request!,
        id: 'decision-question-2',
        questions: [
          { id: 'region', question: 'Which region should I deploy?', options: ['East', 'West'] },
        ],
      },
    },
  };
  await render([redeclared]);
  expect(container.querySelector('.need-question')).toBe(row);
  expect(row.querySelector('.question-preview')?.textContent).toBe(redeclared.question!.text);
  expect(row.querySelector<HTMLTextAreaElement>('textarea')?.value ?? '').toBe('');
  expect(row.textContent).not.toContain('Half an answer');
});

it('collapses each decision by default and expands only the clicked one across remounts', async () => {
  const first = decisionQuestion();
  const second: NeedsHuman = {
    ...decisionQuestion(),
    id: 'decision-2',
    question: {
      ...first.question!,
      id: 'decision-question-2',
      text: 'Which region should I deploy?',
      request: { ...first.question!.request!, id: 'decision-question-2' },
    },
  };
  await render([first, second]);
  const cards = () => [...container.querySelectorAll<HTMLDetailsElement>('.need-question details')];
  const toggle = (card: HTMLDetailsElement) =>
    act(async () => {
      const toggled = new Promise((resolve) =>
        card.addEventListener('toggle', resolve, { once: true }),
      );
      card.querySelector('summary')!.click();
      await toggled;
    });
  expect(cards().map((card) => card.open)).toEqual([false, false]);
  expect(cards().map((card) => card.querySelector('.question-preview')?.textContent)).toEqual([
    first.question!.text,
    second.question!.text,
  ]);
  await toggle(cards()[0]);
  expect(cards().map((card) => card.open)).toEqual([true, false]);
  expect(cards()[0].querySelector('.question-preview')?.textContent).toBe('');
  await act(async () => root.unmount());
  root = createRoot(container);
  await render([first, second]);
  expect(cards().map((card) => card.open)).toEqual([true, false]);
  await toggle(cards()[0]);
  await act(async () => root.unmount());
  root = createRoot(container);
  await render([first, second]);
  expect(cards().map((card) => card.open)).toEqual([false, false]);
  expect(fail).not.toHaveBeenCalled();
});

it('starts every Needs you question collapsed after its transcript card opened or old state', async () => {
  const decision = decisionQuestion();
  const question = (id: string) => ({
    ...decision.question!,
    id,
    request: { ...decision.question!.request!, id },
  });
  const approval: NeedsHuman = {
    ...need('pr_approval'),
    id: 'approval',
    question: question('approval-question'),
  };
  const asked: NeedsHuman = {
    ...decisionQuestion(),
    id: 'asked',
    question: {
      ...question('asked-question'),
      request: { ...question('asked-question').request, blocking: true },
    },
  };
  await act(async () => root.render(<QuestionCard item={decision.question!} fail={fail} />));
  await act(() => new Promise((resolve) => setTimeout(resolve, 0)));
  expect(container.querySelector('details')?.open).toBe(true);
  await act(async () => root.unmount());
  localStorage.setItem('river-pilot:question:owner:approval-question:collapsed', 'false');
  root = createRoot(container);
  await render([decision, approval, asked]);
  const cards = [...container.querySelectorAll<HTMLDetailsElement>('.need-question details')];
  expect(cards.map((card) => [card.closest('li')!.dataset.needId, card.open])).toEqual([
    ['approval', false],
    ['decision', false],
    ['asked', false],
  ]);
  expect(fail).not.toHaveBeenCalled();
});

it('keeps a failed inline answer editable and uses the question item for thread navigation', async () => {
  const decision = decisionQuestion();
  const error = new Error('Answer was not saved');
  answer.mockRejectedValueOnce(error);
  await render([decision]);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.need-declaration .status-link-thread')!.click(),
  );
  expect(openThread).toHaveBeenCalledWith('owner', 'decision-question', decision.id);
  const input = container.querySelector<HTMLTextAreaElement>('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      'Keep both targets out of scope.',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(),
  );
  expect(fail).toHaveBeenCalledWith(error);
  expect(input.value).toBe('Keep both targets out of scope.');
  expect(input.disabled).toBe(false);
  expect(container.querySelector('fieldset')?.disabled).toBe(false);
  expect(localStorage.getItem('river-pilot:question:owner:target')).toContain(input.value);
  expect(container.querySelector('.need-question')).not.toBeNull();
});

it('dismisses legacy decisions together and never offers to restore them', async () => {
  const legacy = ['old-a', 'old-b'].map((id) => ({ ...need('decision'), id, legacy: true }));
  const current = decisionQuestion();
  await render([...legacy, current]);
  const group = container.querySelector('[aria-label="Legacy decisions"]')!;
  expect(group.querySelectorAll('li')).toHaveLength(2);
  expect(group.querySelectorAll('button:not(.status-link-thread)')).toHaveLength(1);
  const dismiss = group.querySelector<HTMLButtonElement>('.needs-group-heading button')!;
  expect(dismiss.textContent).toBe('Dismiss all');
  let finish!: () => void;
  action.mockImplementationOnce(() => new Promise<void>((resolve) => (finish = resolve)));
  await act(async () => {
    dismiss.click();
    dismiss.click();
  });
  expect(dismiss.disabled).toBe(true);
  expect(action).toHaveBeenCalledTimes(2);
  for (const item of legacy)
    expect(action).toHaveBeenCalledWith({
      action: 'dismiss_need',
      id: item.threadId,
      need: item.id,
      version: item.version,
    });
  await act(async () => finish());
  const dismissed = legacy.map((item) => ({ ...item, dismissed: true }));
  await render([...dismissed, current]);
  expect(container.querySelector('[aria-label="Legacy decisions"]')).toBeNull();
  expect(container.querySelector('.needs-dismissed')).toBeNull();
  expect(container.querySelector('.count')?.textContent).toBe('1');
  await render(dismissed);
  expect(container.children).toHaveLength(0);
});

it('reports failed legacy dismissals and leaves those items available for retry', async () => {
  const legacy = ['old-a', 'old-b'].map((id) => ({ ...need('decision'), id, legacy: true }));
  const error = new Error('Could not dismiss old-b');
  action.mockResolvedValueOnce({}).mockRejectedValueOnce(error);
  await render(legacy);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.needs-group-heading button')!.click(),
  );
  expect(fail).toHaveBeenCalledExactlyOnceWith(error);
  await render([{ ...legacy[0], dismissed: true }, legacy[1]]);
  const retry = container.querySelector<HTMLButtonElement>('.needs-group-heading button')!;
  expect(retry.disabled).toBe(false);
  await act(async () => retry.click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'dismiss_need',
    id: legacy[1].threadId,
    need: legacy[1].id,
    version: legacy[1].version,
  });
});

it('renders one chip per need, opens PRs externally and jumps to pending items', async () => {
  await render(all);
  expect(container.querySelector('[aria-label="Needs you"]')).not.toBeNull();
  expect(container.querySelectorAll('li')).toHaveLength(all.length);
  expect(container.querySelectorAll('.need-done')).toHaveLength(0);
  for (const item of all) {
    await act(async () =>
      container.querySelector<HTMLAnchorElement>(`[data-need-id="${item.id}"] a`)!.click(),
    );
    if (item.kind.startsWith('pr_')) expect(openUrl).toHaveBeenLastCalledWith(item.url);
    else
      expect(openThread).toHaveBeenLastCalledWith(
        item.threadId,
        item.kind === 'decision' ? undefined : item.itemId,
      );
  }
  expect(action).not.toHaveBeenCalled();
  expect(fail).not.toHaveBeenCalled();
  await render([{ ...all[0], action: 'merge' }]);
  expect(container.querySelector('.need-kind')?.textContent).toContain('PR');
  expect(container.querySelector('.need-checks')?.getAttribute('aria-label')).toBe('Checks passed');
  expect(container.querySelector('.need-checks')?.textContent).toBe('✓');
  await render([]);
  expect(container.children).toHaveLength(0);
});

it("reads a PR card's headline with a space between its kind and its title", async () => {
  // As the app loads them: the decision dock's rules come after style.css.
  const style = document.createElement('style');
  style.textContent = ['style.css', 'decisionDock.css']
    .map((file) => readFileSync(`${import.meta.dirname}/../src/${file}`, 'utf8'))
    .join('\n');
  document.head.append(style);
  try {
    await render([{ ...all[0], title: 'Ready for your merge' }]);
    const headline = container.querySelector<HTMLElement>(
      '[data-kind="pr_approval"] .need-headline',
    )!;
    expect(headline.querySelector('.need-kind')?.textContent).toContain('PR');
    expect(headline.textContent).toMatch(/PR Ready for your merge$/);
    // Its kind and title sit apart in a grid; the dock's clamp is for its question cards only.
    expect(getComputedStyle(headline).display).toBe('grid');
  } finally {
    style.remove();
  }
});

it.each([
  [need('question'), { kind: 'thread', threadId: 'owner', itemId: 'question-item' }],
  [need('approval'), { kind: 'thread', threadId: 'owner', itemId: 'approval-item' }],
  [need('pr_approval'), { kind: 'url', url: all[0].url }],
  [need('pr_failed'), { kind: 'url', url: all[0].url }],
  [
    { ...need('decision'), url: all[0].url },
    { kind: 'url', url: all[0].url },
  ],
  [
    { ...need('decision'), url: 'thread:target' },
    { kind: 'thread', threadId: 'target' },
  ],
] as const)('chooses the destination for %o', (item, target) => {
  expect(needTarget(item)).toEqual(target);
});

it('opens a clicked notification at its item, or unfolded at the question its decision asks', () => {
  const question = (id: string, state: Item['state'] = 'pending'): Item => ({
    id,
    threadId: 'owner',
    kind: 'question',
    text: 'Ship it?',
    state,
    request: { id, question: true, questions: [{ id: 'q', question: 'Ship it?' }] },
  });
  const declared = { ...need('decision'), id: 'decision:owner:Ship it?', itemId: 'notice' };
  const needs = [
    { ...declared, question: question('asked') },
    { ...need('decision'), id: 'answered', itemId: 'old', question: question('done', 'resolved') },
    {
      ...need('decision'),
      id: 'dismissed',
      itemId: 'gone',
      dismissed: true,
      question: question('x'),
    },
    need('question'),
  ];
  expect(notificationDestination({ threadId: 'owner', itemId: 'notice' }, needs)).toEqual({
    threadId: 'owner',
    itemId: 'asked',
    needId: declared.id,
  });
  for (const itemId of ['question-item', 'old', 'gone', 'reply'])
    expect(notificationDestination({ threadId: 'owner', itemId }, needs)).toEqual({
      threadId: 'owner',
      itemId,
    });
  expect(notificationDestination({ threadId: 'other', itemId: 'notice' }, needs)).toEqual({
    threadId: 'other',
    itemId: 'notice',
  });
  expect(notificationDestination({ threadId: 'owner' }, needs)).toEqual({ threadId: 'owner' });
});

it('takes a click kept while its listener was still registering', async () => {
  let register!: (unlisten: () => void) => void;
  let announced: (() => void) | undefined;
  const kept: (NotificationTarget | null)[] = [];
  const opened: NotificationTarget[] = [];
  const unlisten = vi.fn();
  const stop = followNotificationClicks(
    (listener) =>
      new Promise((resolve) => {
        announced = listener;
        register = resolve;
      }),
    async () => kept.shift() ?? null,
    (target) => opened.push(target),
    fail,
  );
  // The click lands before the listener exists: its announcement is lost,
  // and only the pull after registration can find it.
  kept.push({ threadId: 'owner', itemId: 'question' });
  await Promise.resolve();
  expect(opened).toEqual([]);
  register(unlisten);
  await vi.waitFor(() => expect(opened).toEqual([{ threadId: 'owner', itemId: 'question' }]));
  kept.push({ threadId: 'other' });
  announced!();
  await vi.waitFor(() => expect(opened).toHaveLength(2));
  expect(opened[1]).toEqual({ threadId: 'other' });
  stop();
  await vi.waitFor(() => expect(unlisten).toHaveBeenCalledOnce());
  expect(fail).not.toHaveBeenCalled();
});

it('separates decision destinations from their declaring notification and row', async () => {
  const decisions = [all[0].url, 'thread:target'].map((url, index) => ({
    ...need('decision'),
    url,
    title: `Decision ${index}`,
    itemId: 'notification',
    id: declaredNeedId('owner', { kind: 'decision', url, title: `Decision ${index}` }),
  }));
  await render(decisions);
  const cards = [...container.querySelectorAll('li')];
  await act(async () => cards[0].querySelector<HTMLAnchorElement>('a.need-header')!.click());
  expect(openUrl).toHaveBeenCalledWith(decisions[0].url);
  expect(openThread).not.toHaveBeenCalled();
  await act(async () => cards[1].querySelector<HTMLAnchorElement>('a.need-header')!.click());
  expect(openThread).toHaveBeenLastCalledWith('target', undefined);
  for (const [index, card] of cards.entries()) {
    expect(card.querySelector('.need-declaration')!.textContent).toBe('@Thread owner');
    const chip = card.querySelector<HTMLButtonElement>('.need-declaration .status-link-thread')!;
    await act(async () => chip.click());
    expect(openThread).toHaveBeenLastCalledWith('owner', 'notification', decisions[index].id);
  }
  expect(action).not.toHaveBeenCalled();
});

it('opens the pull request from a PR approval header and its owning thread from the chip', async () => {
  const approval = need('pr_approval');
  await render([approval]);
  const card = container.querySelector('li')!;
  expect(card.querySelector('.need-header .need-thread')).toBeNull();
  await act(async () => card.querySelector<HTMLAnchorElement>('a.need-header')!.click());
  expect(openUrl).toHaveBeenCalledWith(approval.url);
  expect(openThread).not.toHaveBeenCalled();
  expect(card.querySelector('.need-declaration')!.textContent).toBe('@Thread owner');
  await act(async () =>
    card.querySelector<HTMLButtonElement>('.need-declaration .status-link-thread')!.click(),
  );
  expect(openThread).toHaveBeenCalledExactlyOnceWith('owner', approval.itemId, approval.id);
  expect(action).not.toHaveBeenCalled();
});

it('marks a decision whose declaring thread is retired', async () => {
  await render([
    { ...need('decision'), url: 'thread:target', retired: true },
    { ...need('decision'), id: 'live', url: 'thread:target' },
  ]);
  const declarations = [...container.querySelectorAll('.need-declaration')].map(
    (link) => link.textContent,
  );
  expect(declarations).toEqual(['@Thread owner (retired)', '@Thread owner']);
});

it('keeps decisions flat with plain titles, quiet actions and no redundant group heading', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await render([need('decision')], 'owner');
    expect(container.querySelector('.needs-group h3')).toBeNull();
    const row = container.querySelector('li')!;
    const computed = getComputedStyle(row);
    expect(computed.borderTopWidth).toBe('0px');
    expect(computed.borderRightWidth).toBe('0px');
    expect(computed.borderLeftWidth).toBe('0px');
    expect(computed.borderRadius).toBe('0px');
    expect(computed.backgroundColor).toBe('rgba(0, 0, 0, 0)');
    expect(row.querySelector('.need-kind')).toBeNull();
    for (const selector of ['.need-title', '.need-declaration']) {
      const element = row.querySelector(selector)!;
      expect(getComputedStyle(element).textOverflow).toBe('ellipsis');
      expect(getComputedStyle(element).whiteSpace).toBe('nowrap');
    }
    expect(row.querySelector('.need-declaration .status-link-thread')?.textContent).toBe(
      '@Thread owner',
    );
    for (const button of row.querySelectorAll('button:not(.status-link-thread)')) {
      expect(getComputedStyle(button).borderWidth).toBe('0px');
      expect(getComputedStyle(button).backgroundColor).toBe('rgba(0, 0, 0, 0)');
    }
    await render([need('decision'), need('question')]);
    expect(container.querySelectorAll('.needs-group h3')).toHaveLength(0);
    expect(
      [...container.querySelectorAll('.needs-group [data-need-id]')].map((row) =>
        row.getAttribute('data-kind'),
      ),
    ).toEqual(['question', 'decision']);
  } finally {
    style.remove();
  }
});

it('an action card has Done, which resolves it, and other cards do not', async () => {
  const task = {
    ...need('decision'),
    id: 'action:owner::Complete the check',
    title: 'Complete the check',
    declaredKind: 'action' as const,
    url: '',
    version: '',
  };
  const question = need('decision');
  await render([task, question]);
  const done = container.querySelector<HTMLButtonElement>(
    '[aria-label="Done: Complete the check"]',
  );
  expect(done).not.toBeNull();
  expect(
    container.querySelector(`[aria-label="Done: ${question.title}"]`),
    'a decision is answered, not marked done',
  ).toBeNull();
  await act(async () => done!.click());
  expect(action).toHaveBeenCalledWith({
    action: 'complete_need',
    id: 'owner',
    need: task.id,
    version: '',
  });
  // Dismiss stays available beside it.
  expect(container.querySelector('[aria-label="Dismiss: Complete the check"]')).not.toBeNull();
  // A daemon from before Done gets no Done, which it would drop unanswered.
  hub = [];
  await render([task, question]);
  expect(container.querySelector('[aria-label="Done: Complete the check"]')).toBeNull();
  hub = ['complete_need'];
});

it('renders same-URL approvals and decisions as separate rows with independent dismissal', async () => {
  const approval = need('pr_approval');
  const decisions = ['Shape', 'Other'].map((title) => ({
    ...need('decision'),
    title,
    url: approval.url,
    id: declaredNeedId('owner', { kind: 'decision', url: approval.url, title }),
  }));
  await render([approval, ...decisions]);
  expect(container.querySelectorAll('.needs-group li')).toHaveLength(3);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[aria-label="Dismiss: Shape"]')!.click(),
  );
  expect(action).toHaveBeenCalledWith({
    action: 'dismiss_need',
    id: 'owner',
    need: decisions[0].id,
    version: decisions[0].version,
  });
  await render([approval, { ...decisions[0], dismissed: true }, decisions[1]]);
  expect(
    [...container.querySelectorAll('.needs-group li')].map((card) =>
      card.getAttribute('data-need-id'),
    ),
  ).toEqual([approval.id, decisions[1].id]);
  await render(decisions);
  expect(
    [...container.querySelectorAll('.needs-group li')].map((card) =>
      card.getAttribute('data-need-id'),
    ),
  ).toEqual(decisions.map((need) => need.id));
});

it('prefers a pending question, then the latest human-facing reply, not tool progress', () => {
  const item = (id: string, extra: Partial<Item>): Item => ({
    id,
    threadId: 'target',
    kind: 'assistant',
    text: id,
    state: 'complete',
    ...extra,
  });
  const question = item('question', { kind: 'question', state: 'pending' });
  const reply = item('reply', { reply: true });
  const notification = item('notification', { notification: true });
  const progress = item('progress', {});
  const tool = item('tool', { kind: 'tool' });
  expect(latestHumanItem([question, reply, notification, progress, tool])).toBe(question);
  expect(
    latestHumanItem([{ ...question, state: 'resolved' }, reply, notification, progress, tool]),
  ).toBe(notification);
  expect(latestHumanItem([notification, reply, progress, tool])).toBe(reply);
  expect(latestHumanItem([progress, tool])).toBeUndefined();
});

it('shows a need without the citation markers it was declared with, and acts on it as declared', async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  const declared = steps({
    id: `action:owner::Mint a key ${marker}`,
    title: `Mint a key ${marker}`,
    body: `1. Open the console ${marker}\n2. Create a key`,
  });
  const asked = {
    ...decisionQuestion(),
    id: 'asked',
    title: `Which target ${marker}?`,
    blockedOn: `The target decides the job. ${marker}`,
  };
  await render([declared, asked]);
  const card = [...container.querySelectorAll<HTMLElement>('[data-need-id]')].find(
    (each) => each.dataset.needId === declared.id,
  )!;
  expect(card.querySelector('.need-title')!.textContent).toBe('Mint a key');
  await act(async () => card.querySelector<HTMLElement>('[aria-expanded]')!.click());
  expect([...card.querySelectorAll('.need-body li')].map((step) => step.textContent)).toEqual([
    'Open the console',
    'Create a key',
  ]);
  expect(container.querySelector('.need-why')!.textContent).toBe(
    'Why: The target decides the job.',
  );
  expect(container.textContent).not.toContain('\uE200');
  expect(card.querySelector('.need-done')!.getAttribute('aria-label')).toBe('Done: Mint a key');
  await act(async () => card.querySelector<HTMLElement>('.need-done')!.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'complete_need',
    id: 'owner',
    need: declared.id,
    version: declared.version,
  });
});

it('shows a question recorded with citation markers without them, and answers with the choice as recorded', async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  const asked = decisionQuestion();
  const question = asked.question!.request!.questions![0]!;
  question.question = `Which release target ${marker} should I validate?`;
  question.options = [`Staging ${marker}`, 'Production'];
  asked.question!.text = question.question;
  await render([asked]);
  const card = container.querySelector('.need-question')!;
  expect(card.querySelector('.question-preview')!.textContent).toBe(
    'Which release target should I validate?',
  );
  await act(async () => card.querySelector('summary')!.click());
  expect(card.querySelector('.question-prompt')!.textContent).toBe(
    'Which release target should I validate?',
  );
  const options = [...card.querySelectorAll<HTMLButtonElement>('.question-option')];
  expect(options.map((option) => option.querySelector('.markdown')?.textContent)).toEqual([
    'Staging',
    'Production',
  ]);
  await act(async () => options[0].click());
  await act(async () => card.querySelector<HTMLButtonElement>('button[type="submit"]')!.click());
  // The host matches a choice by its exact words.
  expect(answer).toHaveBeenCalledExactlyOnceWith('owner', 'decision-question', {
    target: { selected: [`Staging ${marker}`], text: '' },
  });
  expect(card.querySelector('.question-answered-value')?.textContent).toBe('Staging');
  expect(card.textContent).not.toContain('\uE200');
});

it("shows a notification's needs without citation markers under the IDs their words give them", async () => {
  const marker = '\uE200cite\uE202turn310217search6\uE201';
  const need = {
    kind: 'decision' as const,
    url: 'thread:owner',
    title: `Pick a reading ${marker}`,
  };
  await act(async () =>
    root.render(
      <Transcript
        items={[
          {
            id: 'notification',
            threadId: 'owner',
            kind: 'assistant',
            text: 'A decision',
            state: 'complete',
            notification: true,
            needs: [need],
          },
        ]}
        threadId="owner"
        cwd="/repo"
        status="idle"
        openDocument={vi.fn()}
        fail={fail}
        fork={undefined}
      />,
    ),
  );
  const row = container.querySelector<HTMLElement>('.notification-needs [data-need-id]')!;
  expect(row.textContent).toBe('Pick a reading');
  expect(row.dataset.needId).toBe(declaredNeedId('owner', need));
  expect(row.dataset.needId).toContain(marker);
});

it('renders and reveals each declared need inside one notification without highlighting its siblings', async () => {
  const needs: NonNullable<Item['needs']> = [
    { kind: 'pr_approval', url: all[0].url, title: 'Review change' },
    { kind: 'decision', url: all[0].url, title: 'Review change' },
    { kind: 'decision', url: all[0].url, title: 'Other decision' },
    { kind: 'decision', url: 'thread:target', title: 'Choose direction' },
  ];
  vi.stubGlobal('CSS', { escape: (value: string) => value.replaceAll('"', '\\"') });
  await act(async () =>
    root.render(
      <Transcript
        items={[
          {
            id: 'notification',
            threadId: 'owner',
            kind: 'assistant',
            text: 'Two decisions',
            state: 'complete',
            notification: true,
            needs,
          },
        ]}
        threadId="owner"
        cwd="/repo"
        status="idle"
        openDocument={vi.fn()}
        fail={fail}
        fork={undefined}
      />,
    ),
  );
  const rows = [...container.querySelectorAll<HTMLElement>('.notification-needs [data-need-id]')];
  expect(rows.map((row) => row.textContent)).toEqual(needs.map((need) => need.title));
  for (const [index, row] of rows.entries()) {
    const id = declaredNeedId('owner', needs[index]);
    expect(row.dataset.needId).toBe(id);
    row.scrollIntoView = vi.fn();
    const clean = revealTranscriptItem(container, 'notification', id);
    expect(row.classList.contains('search-revealed')).toBe(true);
    expect(row.scrollIntoView).toHaveBeenCalledWith({ block: 'center' });
    expect(container.querySelector('.message.search-revealed')).toBeNull();
    clean();
    row.classList.remove('search-revealed');
  }
});

it('keeps the global list across selection changes and collapses without losing the count', async () => {
  const needs = [need('question'), need('decision', 'other')];
  await render(needs, 'owner');
  expect(container.querySelectorAll('li')).toHaveLength(2);
  expect(container.querySelector('li.selected')?.getAttribute('data-need-id')).toBe('question');
  await render(needs, 'other');
  expect(container.querySelectorAll('li')).toHaveLength(2);
  expect(container.querySelector('li.selected')?.getAttribute('data-need-id')).toBe('decision');
  const toggle = container.querySelector<HTMLButtonElement>('.section-toggle')!;
  await act(async () => toggle.click());
  expect(toggle.getAttribute('aria-expanded')).toBe('false');
  expect(toggle.querySelector('.count')?.textContent).toBe('2');
  expect(container.querySelector('ul')).toBeNull();
  await render([needs[0]], 'owner');
  expect(toggle.querySelector('.count')?.textContent).toBe('1');
  expect(container.querySelector('ul')).toBeNull();
  await act(async () => toggle.click());
  expect(toggle.getAttribute('aria-expanded')).toBe('true');
  expect(container.querySelectorAll('li')).toHaveLength(1);
  expect(container.querySelector('li.selected')?.getAttribute('data-need-id')).toBe('question');
});

it.each(all)(
  'dismisses $kind with its control and Escape without taking its action',
  async (item) => {
    await render([item]);
    const button = container.querySelector<HTMLButtonElement>('.need-dismiss')!;
    expect(button.textContent).toBe('×');
    expect(button.getAttribute('aria-label')).toBe(`Dismiss: ${item.title}`);
    await act(async () => button.click());
    expect(action).toHaveBeenLastCalledWith({
      action: 'dismiss_need',
      id: item.threadId,
      need: item.id,
      version: item.version,
    });
    const link = container.querySelector<HTMLAnchorElement>('.need-header')!;
    link.focus();
    const escape = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    await act(async () => link.dispatchEvent(escape));
    expect(escape.defaultPrevented).toBe(true);
    expect(action).toHaveBeenCalledTimes(2);
    expect(openUrl).not.toHaveBeenCalled();
    expect(openThread).not.toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
  },
);

it('hides dismissed needs in a collapsed disclosure, counts active needs and restores every kind', async () => {
  const dismissed = all.map((item) => ({ ...item, dismissed: true }));
  const active = { ...need('question', 'other'), id: 'active' };
  await render([active, ...dismissed]);
  expect(container.querySelector('.count')?.textContent).toBe('1');
  expect(container.querySelectorAll('li')).toHaveLength(1);
  const toggle = container.querySelector<HTMLButtonElement>(
    '.needs-dismissed > h2.section-heading > .section-toggle',
  )!;
  expect(toggle.textContent).toContain('Dismissed');
  expect(toggle.querySelector('.count')?.textContent).toBe(String(all.length));
  expect(toggle.getAttribute('aria-expanded')).toBe('false');
  await act(async () => toggle.click());
  expect(container.querySelectorAll('.needs-dismissed li')).toHaveLength(all.length);
  expect(container.querySelectorAll('.needs-dismissed .need-dismiss')).toHaveLength(0);
  for (const item of dismissed) {
    const button = container.querySelector<HTMLButtonElement>(
      `[data-need-id="${item.id}"] .need-restore`,
    )!;
    expect(button.getAttribute('aria-label')).toBe(`Restore: ${item.title}`);
    await act(async () => button.click());
    expect(action).toHaveBeenLastCalledWith({
      action: 'restore_need',
      id: item.threadId,
      need: item.id,
      version: item.version,
    });
  }
  await render(dismissed);
  expect(container.querySelector('.count')?.textContent).toBe('0');
  expect(container.querySelector('.needs-dismissed')).not.toBeNull();
  await render(all);
  expect(container.querySelector('.needs-dismissed')).toBeNull();
  expect(container.querySelectorAll('li')).toHaveLength(all.length);
  expect(container.querySelector('.count')?.textContent).toBe(String(all.length));
});

it('keeps failed dismissals and restores visible, and blocks duplicate actions while saving', async () => {
  for (const dismissed of [false, true]) {
    let reject: (error: Error) => void = () => {};
    action.mockImplementationOnce(
      () =>
        new Promise((_resolve, failed) => {
          reject = failed;
        }),
    );
    await render([{ ...need('pr_approval'), dismissed }]);
    if (dismissed) {
      await act(async () =>
        container.querySelector<HTMLButtonElement>('.needs-dismissed .section-toggle')!.click(),
      );
    }
    const button = container.querySelector<HTMLButtonElement>(
      dismissed ? '.need-restore' : '.need-dismiss',
    )!;
    const calls = action.mock.calls.length;
    await act(async () => {
      button.click();
      button.click();
    });
    expect(button.disabled).toBe(true);
    expect(container.querySelector('li')?.getAttribute('aria-busy')).toBe('true');
    expect(action).toHaveBeenCalledTimes(calls + 1);
    await act(async () => reject(new Error('Write failed')));
    expect(button.disabled).toBe(false);
    expect(container.querySelectorAll('li')).toHaveLength(1);
    expect(fail).toHaveBeenLastCalledWith(new Error('Write failed'));
  }
});

it('rejects non-HTTPS PR links without invoking an opener', async () => {
  await render([{ ...need('pr_approval'), url: 'file:///etc/passwd' }]);
  await act(async () => container.querySelector<HTMLAnchorElement>('a')!.click());
  expect(openUrl).not.toHaveBeenCalled();
  expect(fail).toHaveBeenCalledWith(
    expect.objectContaining({ message: expect.stringContaining('Unsupported pull request link') }),
  );
});

it('shows the same live needs in Daily today and updates without editing the outline', async () => {
  vi.mocked(backend).mockResolvedValue({
    date: '2026-10-20',
    today: '2026-10-20',
    blocks: [],
    pages: [],
    unread: 0,
    unreadDates: [],
  });
  const renderDaily = (needsHuman: NeedsHuman[]) =>
    act(async () =>
      root.render(
        <Daily
          threads={[thread('owner')]}
          warps={[]}
          needsHuman={needsHuman}
          openNeed={openThread}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          select={vi.fn()}
          fail={fail}
        />,
      ),
    );
  const reviews = [need('pr_blocked'), { ...need('pr_pending'), dismissed: true }];
  await renderDaily([...all, ...reviews]);
  expect(container.querySelectorAll('.needs-human li')).toHaveLength(all.length);
  expect(container.querySelector('.needs-human .count')?.textContent).toBe(String(all.length));
  expect(container.querySelector('.needs-dismissed')).toBeNull();
  expect(container.querySelectorAll('.daily-outline [data-need-id]')).toHaveLength(0);
  await act(async () =>
    container.querySelector<HTMLAnchorElement>('[data-need-id="question"] a')!.click(),
  );
  expect(openThread).toHaveBeenCalledWith('owner', 'question-item');
  await renderDaily(reviews);
  expect(container.querySelector('.needs-human')).toBeNull();
});

it('removes PR-backed decisions on publication without Done or dismiss', async () => {
  const keep = need('decision');
  const prNeeds: NeedsHuman[] = ['decision', 'pr_approval'].map((declaredKind) => ({
    ...need('decision'),
    id: `${declaredKind}:owner:pr`,
    declaredKind: declaredKind as NeedsHuman['declaredKind'],
    title: `Review ${declaredKind}`,
    url: 'https://github.com/acme/app/pull/1234',
  }));
  await render([...prNeeds, keep]);
  expect(container.querySelectorAll('[data-need-id]')).toHaveLength(3);
  expect(container.querySelector('.needs-human .count')?.textContent).toBe('3');
  await render([keep]);
  expect(container.querySelectorAll('[data-need-id]')).toHaveLength(1);
  expect(container.querySelector('[data-need-id]')?.getAttribute('data-need-id')).toBe(keep.id);
  expect(container.querySelector('.needs-human .count')?.textContent).toBe('1');
  expect(container.querySelector('.needs-dismissed')).toBeNull();
  expect(action).not.toHaveBeenCalled();
  expect(fail).not.toHaveBeenCalled();
});

it('keeps needs and cached repo URLs through runtime metadata updates and removes deleted owners', () => {
  const snapshot: Snapshot = {
    threads: [thread('owner'), thread('other')],
    items: [],
    queued: [],
    activity: {},
    alerts: {},
    needsHuman: [need('decision'), need('question', 'other')],
    repoUrls: { owner: 'https://github.com/org/repo', other: 'https://github.com/org/other' },
  };
  const changed = applyMetadataEvent(snapshot, {
    kind: 'status',
    threadId: 'owner',
    status: 'running',
  });
  expect(changed.needsHuman).toBe(snapshot.needsHuman);
  expect(changed.repoUrls).toBe(snapshot.repoUrls);
  const deleted = applyMetadataEvent(changed, { kind: 'threadDeleted', threadId: 'owner' });
  expect(deleted.needsHuman).toEqual([need('question', 'other')]);
  expect(deleted.repoUrls).toEqual({ other: 'https://github.com/org/other' });
});

it('lists every declared PR whatever its state, with the state as a chip, and actions with their steps', async () => {
  const states = [
    'merge',
    'approve',
    'checks failed',
    'changes requested',
    'conflict',
    'pending',
    'queued',
    'armed',
    'draft',
  ] as const;
  const prs = states.map((state, index) => ({
    ...need('pr_approval'),
    id: `pr-${index}`,
    declaredKind: 'pr_approval' as const,
    action: state,
    pr: { ...mergeReadyPr, readyToMerge: state === 'merge' },
  }));
  const chore: NeedsHuman = {
    ...need('decision'),
    id: 'action',
    declaredKind: 'action',
    title: 'Mint a Tailscale auth key',
    url: '',
    body: '1. Open the admin console\n2. Create a reusable key',
    due: '2026-11-07T17:00:00Z',
  };
  await render([...prs, chore]);
  expect([...container.querySelectorAll('.need-action')].map((chip) => chip.textContent)).toEqual(
    states,
  );
  const row = container.querySelector('[data-need-id="action"]')!;
  expect(row.closest('[aria-label="Actions"]')).not.toBeNull();
  expect(row.querySelector('.need-kind')?.textContent).toBe('Action');
  expect(row.querySelector('.need-due')?.getAttribute('dateTime')).toBe(chore.due);
  await act(async () => row.querySelector<HTMLButtonElement>('button.need-header')!.click());
  expect(row.querySelector('.need-body')?.textContent).toContain('reusable key');
  expect(openThread).not.toHaveBeenCalled();
});

it('shows a card with a body as its headline, the body behind a disclosure that remembers each card', async () => {
  const steps: NeedsHuman = {
    ...need('decision'),
    id: 'mint-key',
    declaredKind: 'action',
    title: 'Mint a Tailscale auth key',
    url: '',
    body: '1. Open the admin console\n2. Create a reusable key\n\n```sh\ntailscale up\n```',
    due: '2026-11-07T17:00:00Z',
  };
  const other: NeedsHuman = { ...steps, id: 'rotate-token', title: 'Rotate the deploy token' };
  await render([steps, other]);
  const row = (id: string) => container.querySelector(`[data-need-id="${id}"]`)!;
  const toggle = (id: string) => row(id).querySelector<HTMLButtonElement>('button.need-header')!;
  expect(row('mint-key').querySelector('.need-title')?.textContent).toBe(steps.title);
  expect(row('mint-key').querySelector('.need-kind')?.textContent).toBe('Action');
  expect(row('mint-key').querySelector('.need-due')).not.toBeNull();
  expect(row('mint-key').querySelector('.need-done')).not.toBeNull();
  expect(row('mint-key').querySelector('.need-dismiss')).not.toBeNull();
  expect(container.textContent).not.toContain('reusable key');
  expect(toggle('mint-key').getAttribute('aria-expanded')).toBe('false');
  await act(async () => toggle('mint-key').click());
  expect(toggle('mint-key').getAttribute('aria-expanded')).toBe('true');
  expect(row('mint-key').querySelector('.need-body')?.textContent).toContain('reusable key');
  expect(row('mint-key').querySelector('.need-body')?.textContent).toContain('tailscale up');
  expect(row('rotate-token').querySelector('.need-body')).toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  await render([other, steps]);
  expect(toggle('mint-key').getAttribute('aria-expanded')).toBe('true');
  expect(row('mint-key').querySelector('.need-body')?.textContent).toContain('reusable key');
  expect(toggle('rotate-token').getAttribute('aria-expanded')).toBe('false');
  expect(row('rotate-token').querySelector('.need-body')).toBeNull();
  await act(async () => toggle('mint-key').click());
  expect(row('mint-key').querySelector('.need-body')).toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  await render([steps]);
  expect(toggle('mint-key').getAttribute('aria-expanded')).toBe('false');
  expect(container.textContent).not.toContain('reusable key');
  const full = new Error('QuotaExceededError');
  vi.stubGlobal('localStorage', {
    getItem: () => null,
    setItem: () => {
      throw full;
    },
    removeItem: () => {},
  });
  await act(async () => toggle('mint-key').click());
  expect(row('mint-key').querySelector('.need-body')?.textContent).toContain('reusable key');
  expect(fail).toHaveBeenCalledWith(full);
});

const steps = (patch: Partial<NeedsHuman> = {}): NeedsHuman => ({
  ...need('decision'),
  id: 'mint-key',
  declaredKind: 'action',
  title: 'Mint a Tailscale auth key',
  url: '',
  body: '1. Open the admin console\n2. Create a reusable key',
  due: '2026-11-07T17:00:00Z',
  ...patch,
});

const inWarp = (id: string, warp: string): Thread => ({ ...thread(id), warp });
const staff: Warp = { id: 'staff', name: 'Staff', color: 0 };
const jev: Warp = { id: 'jev', name: 'JEV', color: 1 };

it('heads every card with the warp and thread it comes from', async () => {
  const kinds = [need('pr_approval'), decisionQuestion(), need('decision'), steps()];
  await render(
    kinds.map((each, index) => ({ ...each, id: `need-${index}` })),
    undefined,
    [inWarp('owner', 'staff')],
    [staff, jev],
  );
  const cards = [...container.querySelectorAll<HTMLElement>('li[data-need-id]')];
  expect(cards).toHaveLength(kinds.length);
  for (const card of cards) {
    const line = card.querySelector('.need-context')!;
    expect(line).toBe((card.querySelector('.need-content') ?? card).firstElementChild);
    expect(line.querySelector('.title-warp')!.textContent).toBe('Staff');
    expect(line.querySelector('.status-link-thread')!.textContent).toBe('@Thread owner');
    // Its own thread declared it, so the card names that thread once.
    expect(card.querySelectorAll('.status-link-thread')).toHaveLength(1);
    expect(card.textContent).not.toContain('Declared by');
  }
});

it('heads a card with the thread it is about when another thread declared it', async () => {
  const relayed = [
    { ...decisionQuestion(), id: 'asked', url: 'thread:captain' },
    { ...need('decision'), id: 'plain', url: 'thread:captain' },
    steps({ id: 'steps', url: 'thread:captain' }),
    { ...need('pr_approval'), id: 'merge', pr: { ...mergeReadyPr, threadId: 'captain' } },
  ];
  await render(
    relayed,
    undefined,
    [inWarp('owner', 'staff'), { ...inWarp('captain', 'jev'), title: 'Captain' }],
    [staff, jev],
  );
  for (const each of relayed) {
    openThread.mockClear();
    const card = container.querySelector<HTMLElement>(`[data-need-id="${each.id}"]`)!;
    const line = card.querySelector('.need-context')!;
    expect(line).toBe((card.querySelector('.need-content') ?? card).firstElementChild);
    expect(line.querySelector('.title-warp')!.textContent).toBe('JEV');
    const about = line.querySelector<HTMLButtonElement>('.status-link-thread')!;
    expect(about.textContent).toBe('@Captain');
    await act(async () => about.click());
    expect(openThread).toHaveBeenLastCalledWith('captain');
    // The thread that asked is still named, and still opens at what it asked.
    const declaration = card.querySelector('.need-declaration')!;
    expect(declaration).not.toBe(line);
    expect(declaration.textContent).toBe('Declared by @Thread owner');
    expect(declaration.querySelector('.title-warp')).toBeNull();
    await act(async () =>
      declaration.querySelector<HTMLButtonElement>('.status-link-thread')!.click(),
    );
    expect(openThread.mock.lastCall![0]).toBe('owner');
    expect(openThread.mock.lastCall![2]).toBe(each.id);
  }
});

it('falls back to the declaring thread when this window does not hold the thread a card names', async () => {
  const relayed = { ...need('decision'), url: 'thread:captain' };
  for (const threads of [
    [inWarp('owner', 'staff')],
    [inWarp('owner', 'staff'), { ...inWarp('captain', 'jev'), deleted: true }],
  ]) {
    await render([relayed], undefined, threads, [staff, jev]);
    const line = container.querySelector('.need-context')!;
    expect(line.textContent).toBe('Staff:@Thread owner');
    expect(container.querySelectorAll('.need-declaration')).toHaveLength(1);
    expect(line.classList.contains('need-declaration')).toBe(true);
  }
  // A thread outside every warp shows its name alone.
  await render([relayed]);
  expect(container.querySelector('.need-context')!.textContent).toBe('@Thread owner');
});

it('toggles a card with a body from anywhere on its header, without opening its thread', async () => {
  await render([steps()]);
  const row = () => container.querySelector('[data-need-id="mint-key"]')!;
  const disclosure = () => row().querySelector('[aria-expanded]')!;
  const click = (selector: string) =>
    act(async () => row().querySelector<HTMLElement>(selector)!.click());
  expect(disclosure().getAttribute('aria-expanded')).toBe('false');
  await click('.need-title');
  expect(disclosure().getAttribute('aria-expanded')).toBe('true');
  expect(row().querySelector('.need-body')?.textContent).toContain('reusable key');
  await click('.need-kind');
  expect(disclosure().getAttribute('aria-expanded')).toBe('false');
  expect(row().querySelector('.need-body')).toBeNull();
  await click('.need-due');
  expect(disclosure().getAttribute('aria-expanded')).toBe('true');
  await act(async () => root.unmount());
  root = createRoot(container);
  await render([steps()]);
  expect(disclosure().getAttribute('aria-expanded')).toBe('true');
  expect(row().querySelector('.need-body')?.textContent).toContain('reusable key');
  await click('.need-title');
  expect(disclosure().getAttribute('aria-expanded')).toBe('false');
  expect(openThread).not.toHaveBeenCalled();
  expect(openUrl).not.toHaveBeenCalled();
  expect(fail).not.toHaveBeenCalled();
});

it('makes the header of a card with a body one native button, so Enter and Space toggle it', async () => {
  await render([steps()]);
  const row = container.querySelector('[data-need-id="mint-key"]')!;
  const header = row.querySelector<HTMLButtonElement>('[aria-expanded]')!;
  expect(header.tagName).toBe('BUTTON');
  expect(header.type).toBe('button');
  for (const part of ['.need-kind', '.need-title', '.need-due', '.caret'])
    expect(header.contains(row.querySelector(part))).toBe(true);
  expect(header.querySelector('a, button, input, select, textarea, [tabindex]')).toBeNull();
  for (const control of ['.need-done', '.need-dismiss', '.need-declaration'])
    expect(header.contains(row.querySelector(control))).toBe(false);
  header.focus();
  expect(document.activeElement).toBe(header);
  await act(async () => header.click());
  expect(header.getAttribute('aria-expanded')).toBe('true');
  await act(async () => header.click());
  expect(header.getAttribute('aria-expanded')).toBe('false');
});

it('leaves a card folded when one of its controls is used', async () => {
  const review = steps({
    id: 'review',
    kind: 'pr_approval',
    declaredKind: 'pr_approval',
    title: 'Review the change',
    url: mergeReadyPr.url,
    pr: mergeReadyPr,
  });
  await render([steps(), review]);
  const row = (id: string) => container.querySelector(`[data-need-id="${id}"]`)!;
  const folded = (id: string) =>
    expect(row(id).querySelector('[aria-expanded]')!.getAttribute('aria-expanded')).toBe('false');
  const click = (id: string, selector: string) =>
    act(async () => row(id).querySelector<HTMLElement>(selector)!.click());
  await click('mint-key', '.need-declaration .status-link-thread');
  expect(openThread).toHaveBeenLastCalledWith('owner', 'decision-item', 'mint-key');
  folded('mint-key');
  await click('mint-key', '.need-done');
  expect(action).toHaveBeenLastCalledWith(expect.objectContaining({ action: 'complete_need' }));
  folded('mint-key');
  await click('mint-key', '.need-dismiss');
  expect(action).toHaveBeenLastCalledWith(expect.objectContaining({ action: 'dismiss_need' }));
  folded('mint-key');
  await click('review', 'a.pr-status-token');
  expect(openUrl).toHaveBeenLastCalledWith(`${mergeReadyPr.url}/checks`);
  folded('review');
  expect(container.querySelector('.need-body')).toBeNull();
  expect(fail).not.toHaveBeenCalled();
});

it('keeps the link of a card with a body as its own Open control beside the header', async () => {
  const adminUrl = 'https://login.tailscale.com/admin/settings/keys';
  await render([
    steps({ url: adminUrl }),
    steps({ id: 'elsewhere', title: 'Read the runbook', url: 'thread:runbook' }),
    steps({ id: 'plain', title: 'Rotate the deploy token' }),
  ]);
  const row = (id: string) => container.querySelector(`[data-need-id="${id}"]`)!;
  const openLink = (id: string) => row(id).querySelector<HTMLAnchorElement>('a.need-open');
  expect(openLink('plain')).toBeNull();
  expect(row('mint-key').querySelector('button.need-header')!.contains(openLink('mint-key'))).toBe(
    false,
  );
  expect(openLink('mint-key')!.getAttribute('aria-label')).toBe('Open: Mint a Tailscale auth key');
  await act(async () => openLink('mint-key')!.click());
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(adminUrl);
  await act(async () => openLink('elsewhere')!.click());
  expect(openThread).toHaveBeenCalledExactlyOnceWith('runbook', undefined);
  for (const id of ['mint-key', 'elsewhere'])
    expect(row(id).querySelector('button.need-header')!.getAttribute('aria-expanded')).toBe(
      'false',
    );
  expect(fail).not.toHaveBeenCalled();
});

it('shows the declaring thread as a thread chip, or its title alone when this window lacks it', async () => {
  await render([steps(), { ...need('decision'), id: 'retired', retired: true }]);
  const declaration = (id: string) =>
    container.querySelector(`[data-need-id="${id}"] .need-declaration`)!;
  const chip = declaration('mint-key').querySelector<HTMLButtonElement>('.status-link-thread')!;
  expect(chip.dataset.linkKind).toBe('thread');
  expect(chip.dataset.linkId).toBe('owner');
  expect(chip.textContent).toBe('@Thread owner');
  expect(document.getElementById(chip.getAttribute('aria-describedby')!)?.textContent).toContain(
    'Thread owner',
  );
  await act(async () => chip.click());
  expect(openThread).toHaveBeenCalledExactlyOnceWith('owner', 'decision-item', 'mint-key');
  expect(declaration('retired').textContent).toBe('@Thread owner (retired)');
  for (const threads of [[], [{ ...thread('owner'), deleted: true }]] as Thread[][]) {
    await render([steps()], undefined, threads);
    const plain = declaration('mint-key');
    expect(plain.textContent).toBe('Thread owner');
    expect(plain.closest('a, button')).toBeNull();
    expect(plain.querySelector('a, button')).toBeNull();
    expect(plain.querySelector('[title="Thread owner"]')).not.toBeNull();
  }
  expect(openThread).toHaveBeenCalledOnce();
});

it('decides a proposed memory on its card: its words from the store, Confirm and Retire, once', async () => {
  const note = {
    id: 'mem-1',
    kind: 'rule',
    class: 'note',
    scope: 'global',
    status: 'candidate',
    author: { who: 'agent', thread: 'owner', item: 'm1' },
    importance: 5,
    recordedAt: '2026-11-13T13:17:32Z',
    evidence: [],
    proposes: 'directive',
    revision: 2,
    text: 'Non-GPU tasks land on the CPU cluster.',
  };
  const card = (memory = 'mem-1'): NeedsHuman => ({
    ...need('decision'),
    declaredKind: 'action',
    id: declaredNeedId('owner', {
      kind: 'action',
      url: 'thread:owner',
      title: `Confirm proposed memory ${memory}`,
    }),
    title: `Confirm proposed memory ${memory}`,
    url: 'thread:owner',
    body: "This thread's agent proposes a memory (rule, global).",
    memory,
    // As the merged list gives every card: this daemon's own host id.
    ownerHost: 'mac',
  });
  setHostsForTest({ self: { id: 'mac', name: 'this-mac' }, hosts: [] });
  let finish!: () => void;
  const memoryActs = () =>
    action.mock.calls.map(([sent]) => sent).filter((sent) => sent.action === 'memory');
  const lists = () => memoryActs().filter((sent) => sent.op.op === 'list').length;
  action.mockImplementation(async (sent: { action: string; op?: { op: string } }) => {
    if (sent.action !== 'memory') return {};
    if (sent.op?.op === 'list') return { notes: [{ ...note }, { ...note, id: 'mem-2' }] };
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    return {};
  });
  const changed = async () => {
    await act(async () => heard.get('river-pilot-memory')?.forEach((handler) => handler()));
    await act(async () => {});
  };
  hub = ['complete_need', 'memory_confirm'];
  // Two cards, one read of memory.
  await render([card(), card('mem-2')]);
  await act(async () => {});
  expect(lists()).toBe(1);
  expect(container.querySelectorAll('.need-memory')).toHaveLength(2);
  const shown = () => container.querySelector('.need-memory')!;
  // The words come from the store, not from the card, which carries none;
  // what the card said when it was declared gives way to them.
  expect(shown().querySelector('pre')!.textContent).toBe('Non-GPU tasks land on the CPU cluster.');
  expect(container.querySelector('.need-body')).toBeNull();
  expect(container.querySelector('button.need-header')).toBeNull();
  const reach = () => shown().querySelector('.need-memory-reach')!.textContent;
  expect(reach()).toContain('A proposed rule, for everywhere.');
  const button = (label: string) =>
    [...shown().querySelectorAll('button')].find((candidate) => candidate.textContent === label)!;
  await act(async () => button('Confirm').click());
  expect(button('Confirming…').disabled).toBe(true);
  expect(button('Retire').disabled).toBe(true);
  await act(async () => button('Confirming…').click());
  const decisions = () => memoryActs().filter((sent) => sent.op.op !== 'list');
  expect(decisions()).toHaveLength(1);
  expect(decisions()[0].op).toMatchObject({ op: 'promote', id: 'mem-1', revision: 2 });
  expect(typeof decisions()[0].op.request).toBe('string');
  await act(async () => finish());
  // The memory agent files it meanwhile, with another scope: the card
  // says the reach Confirm would give it now, and decides the memory as
  // it stands, not the revision it first read.
  note.revision = 3;
  note.scope = 'repo:/work/one/.git';
  await changed();
  expect(reach()).toContain('for repo:/work/one/.git.');
  await act(async () => button('Retire').click());
  expect(decisions().at(-1)!.op).toEqual({ op: 'invalidate', id: 'mem-1', revision: 3 });
  await act(async () => finish());
  // A daemon from before confirmations is offered Retire alone.
  hub = ['complete_need'];
  await render([card()]);
  await act(async () => {});
  expect(
    [...container.querySelectorAll('.need-memory button')].map((each) => each.textContent),
  ).toEqual(['Retire']);
  // A memory already decided, a dismissed card, and a card of a memory
  // another host holds offer nothing.
  note.status = 'verified';
  await changed();
  expect(container.querySelector('.need-memory')).toBeNull();
  expect(container.querySelector('button.need-header')?.getAttribute('aria-expanded')).toBe(
    'false',
  );
  note.status = 'candidate';
  const before = lists();
  await render([{ ...card(), ownerHost: 'elsewhere' }]);
  await act(async () => {});
  expect(container.querySelector('.need-memory')).toBeNull();
  expect(lists()).toBe(before);
  // Nor does another host's card borrow a local one's memory of the same id.
  await render([card(), { ...card(), threadId: 'remote', ownerHost: 'elsewhere' }]);
  await act(async () => {});
  expect(container.querySelectorAll('.needs-group li')).toHaveLength(2);
  expect(container.querySelectorAll('.need-memory')).toHaveLength(1);
  // A read that answers after a newer one is dropped: the card keeps the
  // revision memory has now.
  const answers: Array<(revision: number) => void> = [];
  action.mockImplementation(async (sent: { action: string; op?: { op: string } }) => {
    if (sent.action !== 'memory' || sent.op?.op !== 'list') return {};
    const revision = await new Promise<number>((resolve) => answers.push(resolve));
    return { notes: [{ ...note, revision }] };
  });
  await act(async () => heard.get('river-pilot-memory')?.forEach((handler) => handler()));
  await act(async () => heard.get('river-pilot-memory')?.forEach((handler) => handler()));
  const [older, newer] = answers.slice(-2);
  await act(async () => newer(8));
  await act(async () => older(7));
  await act(async () => button('Retire').click());
  expect(decisions().at(-1)!.op).toEqual({ op: 'invalidate', id: 'mem-1', revision: 8 });
  hub = ['complete_need'];
  setHostsForTest({ self: { id: '', name: '' }, hosts: [] });
  action.mockReset();
  action.mockResolvedValue({});
});

it('keeps action cards without URLs keyboard-focusable and opens their declaring thread', async () => {
  await render([
    {
      ...need('decision'),
      id: 'action-no-url',
      declaredKind: 'action',
      title: 'Rotate token locally',
      url: '',
      body: undefined,
    },
  ]);
  const header = container.querySelector<HTMLAnchorElement>('a.need-header')!;
  expect(header.getAttribute('href')).toBe('thread:owner');
  expect(header.getAttribute('rel')).toBeNull();
  expect(header.tabIndex).toBe(0);
  header.focus();
  expect(document.activeElement).toBe(header);
  await act(async () => header.click());
  expect(openThread).toHaveBeenCalledExactlyOnceWith('owner', 'decision-item');
  expect(openUrl).not.toHaveBeenCalled();
});

it('redacts embedded credentials in needTarget errors and tooltips', async () => {
  await render([
    {
      ...need('decision'),
      id: 'cred-need',
      declaredKind: 'action',
      title: 'Suspicious link',
      url: 'https://user:secretpass@example.com/path',
      body: 'Details',
    },
  ]);
  const openAnchor = container.querySelector<HTMLAnchorElement>('a.need-open')!;
  expect(openAnchor.getAttribute('href')).toBe('#');
  expect(openAnchor.getAttribute('title')).toBeNull();
  await act(async () => openAnchor.click());
  expect(openUrl).not.toHaveBeenCalled();
  expect(fail).toHaveBeenCalledWith(
    expect.objectContaining({
      message: expect.stringContaining('Unsupported pull request link'),
    }),
  );
  const error = fail.mock.calls.at(-1)?.[0] as Error;
  expect(error.message).not.toContain('secretpass');
});
