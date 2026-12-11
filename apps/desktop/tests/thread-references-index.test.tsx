// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { UNKNOWN_PRS, knownPrs, type ReferenceRepositories } from '../src/githubRepositories';
import type { PrIndex } from '../src/prIndex';
import { attachedPrs } from '../src/threadReferences';
import type { MentionCandidate } from '../src/threadMentions';
import type { Item, NeedsHuman, PullRequest, Thread } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('../src/api', async () => ({
  workflow: vi.fn(),
  backend: vi.fn(),
  act: vi.fn().mockResolvedValue({}),
  isLinkError: (await import('../src/linkError')).isLinkError,
}));

const app = 'https://github.com/acme/app';
const otherApp = 'https://github.com/other/app';
const hardware = 'https://github.com/acme/hardware';
const openPr = `${hardware}/pull/1137`;
const merged = `${hardware}/pull/1138`;
const dupOpen = `${app}/pull/686`;
const dupMerged = `${otherApp}/pull/686`;
const pr = (url: string, threadId: string, state: string, via?: string) =>
  ({ id: url, url, threadId, via, state }) as PullRequest;
const index = (prs: PullRequest[], threads: string[]): PrIndex => ({
  prs,
  threads: threads.map((id) => ({ id, title: id })),
});
/** The threads the window knows: two on the linked host `vm`, one on this machine. */
const directory: MentionCandidate[] = [
  { id: 'vm-chief', title: 'Chief', placement: 'active', host: 'vm' },
  { id: 'vm-worker', title: 'Worker', placement: 'active', host: 'vm' },
  { id: 'mac-thread', title: 'Here', placement: 'active' },
];

// Each test reads the index afresh: it keeps a host's last list across views, by design.
let modules: {
  workflow: typeof import('../src/api').workflow;
  DaemonCapabilities: typeof import('../src/hooks').DaemonCapabilities;
  ThreadDirectory: typeof import('../src/hooks').ThreadDirectory;
  RepoUrls: typeof import('../src/githubRepositories').RepoUrls;
  ThreadRepositories: typeof import('../src/githubRepositories').ThreadRepositories;
  setHostsForTest: typeof import('../src/hosts').setHostsForTest;
  useThreadReferences: typeof import('../src/threadReferences').useThreadReferences;
  followPrIndex: typeof import('../src/prIndex').followPrIndex;
  NeedsYou: typeof import('../src/NeedsYou').NeedsYou;
  PeerMessage: typeof import('../src/PeerMessage').PeerMessage;
  groupPeers: typeof import('../src/peerRows').groupPeers;
};
let root: Root;
let container: HTMLDivElement;
let shown: Record<string, ReferenceRepositories> = {};
/** How the linked host answers a request for its index. */
let vm: () => Promise<PrIndex>;

function Probe({ thread }: { thread: string }) {
  shown[thread] = modules.useThreadReferences(thread);
  return null;
}

async function render(threads: string[]) {
  await act(async () =>
    root.render(
      <modules.ThreadDirectory value={directory}>
        {threads.map((thread) => (
          <Probe key={thread} thread={thread} />
        ))}
      </modules.ThreadDirectory>,
    ),
  );
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
}

beforeEach(async () => {
  vi.resetModules();
  modules = {
    workflow: (await import('../src/api')).workflow,
    DaemonCapabilities: (await import('../src/hooks')).DaemonCapabilities,
    ThreadDirectory: (await import('../src/hooks')).ThreadDirectory,
    RepoUrls: (await import('../src/githubRepositories')).RepoUrls,
    ThreadRepositories: (await import('../src/githubRepositories')).ThreadRepositories,
    setHostsForTest: (await import('../src/hosts')).setHostsForTest,
    useThreadReferences: (await import('../src/threadReferences')).useThreadReferences,
    followPrIndex: (await import('../src/prIndex')).followPrIndex,
    NeedsYou: (await import('../src/NeedsYou')).NeedsYou,
    PeerMessage: (await import('../src/PeerMessage')).PeerMessage,
    groupPeers: (await import('../src/peerRows')).groupPeers,
  };
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement('div');
  root = createRoot(container);
  shown = {};
  modules.setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts: [{ id: 'vm', name: 'vm', state: 'connected', synced: true }],
  });
  // The linked host holds open and merged cross-repo PRs, plus a same-named repository under a
  // different owner (`other/app#686`) colliding with the workspace's short name (`acme/app`).
  vm = async () =>
    index(
      [
        pr(openPr, 'vm-chief', 'OPEN', 'vm-worker'),
        pr(merged, 'vm-chief', 'MERGED', 'vm-worker'),
        pr(dupOpen, 'vm-chief', 'OPEN', 'vm-worker'),
        pr(dupMerged, 'vm-chief', 'MERGED', 'vm-worker'),
      ],
      ['vm-chief'],
    );
  vi.mocked(modules.workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation === 'plans') return { plans: [] };
    if (operation === 'github_repositories') return { repositories: ['acme/app', 'acme/hardware'] };
    if (operation === 'github_commits') return { commits: {} };
    expect(operation).toBe('pr_index');
    const { host, openOnly } = (input ?? {}) as { host?: string; openOnly?: boolean };
    if (!host) return index([], ['mac-thread']);
    const answer = await vm();
    return openOnly
      ? index(
          answer.prs.filter((row) => row.state === 'OPEN'),
          answer.threads.map(({ id }) => id),
        )
      : answer;
  });
});

afterEach(() => {
  act(() => root.unmount());
  vi.mocked(modules.workflow).mockReset();
  modules.setHostsForTest({});
});

it('polls linked hosts open-only and keeps their PRs unknown until a full index arrives', async () => {
  await render(['vm-worker', 'vm-chief', 'mac-thread']);
  expect(shown['mac-thread'].prs).toEqual(knownPrs([]));
  // Open-only omits merged/closed PRs (such as #1138 and the merged #686 copy), so linked-host
  // PRs stay unknown rather than mis-linking omitted or duplicate-number references.
  for (const thread of ['vm-worker', 'vm-chief']) {
    expect(shown[thread].prs, thread).toEqual(UNKNOWN_PRS);
    expect(shown[thread].repositories, thread).toBeUndefined();
  }
  const asks = vi
    .mocked(modules.workflow)
    .mock.calls.filter(([, op]) => op === 'pr_index')
    .map(([, , input]) => input as { host?: string; openOnly?: boolean } | undefined)
    .filter((input) => input?.host === 'vm');
  expect(asks.length).toBeGreaterThan(0);
  expect(asks.every((input) => input?.openOnly === true)).toBe(true);

  // When a view that lists closed PRs loads the host's complete index, references resolve against
  // every PR (open, merged, and duplicate numbers alike).
  const fullView = modules.followPrIndex(() => {}, vi.fn(), true);
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  const all = [dupOpen, dupMerged, openPr, merged].sort();
  for (const thread of ['vm-worker', 'vm-chief']) {
    expect(shown[thread].prs, thread).toEqual(knownPrs(all));
    expect(shown[thread].repositories, thread).toEqual([app, hardware, otherApp]);
  }
  fullView();
});

it('mounting NeedsYou alone never requests a full (non-openOnly) pr_index and never mis-links bare or short-name PRs', async () => {
  const question: Item = {
    id: 'question-1',
    threadId: 'vm-chief',
    kind: 'question',
    state: 'pending',
    text: '',
    request: {
      id: 'req-1',
      question: true,
      questions: [
        {
          id: 'q1',
          question: 'Check #1138, #686, app#686, app #686, hardware#1137, and acme/hardware#1137?',
          options: [],
        },
      ],
    },
  };
  const need: NeedsHuman = {
    id: 'need-1',
    kind: 'decision',
    dismissed: false,
    version: 'v1',
    title: 'Check PRs',
    url: 'thread:vm-chief',
    threadId: 'vm-chief',
    threadTitle: 'Chief',
    since: '2026-12-10T00:00:00Z',
    question,
  };
  await act(async () =>
    root.render(
      <modules.DaemonCapabilities value={['github_repositories']}>
        <modules.ThreadDirectory value={directory}>
          <modules.RepoUrls value={{ 'vm-chief': app }}>
            <modules.NeedsYou
              needs={[need]}
              threads={[{ id: 'vm-chief', title: 'Chief', status: 'idle', host: 'vm' } as Thread]}
              warps={[]}
              openThread={vi.fn()}
              filesOf={() => ({ host: 'vm', openDocument: vi.fn() })}
              fail={vi.fn()}
            />
          </modules.RepoUrls>
        </modules.ThreadDirectory>
      </modules.DaemonCapabilities>,
    ),
  );
  await act(async () => {
    const card = container.querySelector<HTMLDetailsElement>('.need-question .question-card')!;
    card.open = true;
    card.dispatchEvent(new Event('toggle'));
  });
  for (let turn = 0; turn < 5; turn++) await act(async () => {});

  const vmPrIndexAsks = vi
    .mocked(modules.workflow)
    .mock.calls.filter(([, op]) => op === 'pr_index')
    .map(([, , input]) => input as { host?: string; openOnly?: boolean } | undefined)
    .filter((input) => input?.host === 'vm');
  expect(vmPrIndexAsks.length).toBeGreaterThan(0);
  expect(
    vmPrIndexAsks.every((input) => input?.openOnly === true),
    `expected only openOnly pr_index asks for vm from NeedsYou, got ${JSON.stringify(vmPrIndexAsks)}`,
  ).toBe(true);
  // Bare #1138/#686 and short names (app#686, app #686 colliding with other/app#686, and listed
  // hardware#1137) stay plain while PR context is incomplete; explicit owner/repo#N still links.
  const hrefs = [...container.querySelectorAll('.need-question a')].map((a) =>
    a.getAttribute('href'),
  );
  expect(hrefs).toEqual([openPr]);
});

it('mounting PeerMessage alone never requests a full (non-openOnly) pr_index and never mis-links bare or short-name PRs', async () => {
  const [peerRow] = modules.groupPeers([
    {
      id: 'peer-1',
      threadId: 'mac-thread',
      kind: 'peer',
      state: 'complete',
      from: 'vm-worker',
      text: 'Merged #1138, dup #686, app#686, app #686, hardware#1137, and acme/hardware#1137.',
      peer: { kind: 'message' },
    },
  ]);
  await act(async () =>
    root.render(
      <modules.DaemonCapabilities value={['github_repositories']}>
        <modules.ThreadDirectory value={directory}>
          <modules.RepoUrls value={{ 'vm-worker': app }}>
            <modules.ThreadRepositories value={{ repoUrl: app }}>
              <modules.PeerMessage
                row={peerRow as Extract<typeof peerRow, { kind: 'peers' }>}
                fail={vi.fn()}
              />
            </modules.ThreadRepositories>
          </modules.RepoUrls>
        </modules.ThreadDirectory>
      </modules.DaemonCapabilities>,
    ),
  );
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  for (let turn = 0; turn < 5; turn++) await act(async () => {});

  const vmPrIndexAsks = vi
    .mocked(modules.workflow)
    .mock.calls.filter(([, op]) => op === 'pr_index')
    .map(([, , input]) => input as { host?: string; openOnly?: boolean } | undefined)
    .filter((input) => input?.host === 'vm');
  expect(vmPrIndexAsks.length).toBeGreaterThan(0);
  expect(
    vmPrIndexAsks.every((input) => input?.openOnly === true),
    `expected only openOnly pr_index asks for vm from PeerMessage, got ${JSON.stringify(vmPrIndexAsks)}`,
  ).toBe(true);
  // Bare #1138/#686 and short names (app#686, app #686 colliding with other/app#686, and listed
  // hardware#1137) stay plain while PR context is incomplete; explicit owner/repo#N still links.
  const hrefs = [...container.querySelectorAll('.user-text a')].map((a) => a.getAttribute('href'));
  expect(hrefs).toEqual([openPr]);
});

it("leaves a linked host's threads' PRs unknown until a full index answers, and while it cannot", async () => {
  let answer!: (value: PrIndex) => void;
  vm = () => new Promise((done) => (answer = done));
  const fullView = modules.followPrIndex(() => {}, vi.fn(), true);
  await render(['vm-worker', 'mac-thread']);
  // This machine's index has arrived: its thread has no PRs. The linked host's has not: its
  // thread's PRs are unknown, not none, so a bare number there links nowhere.
  expect(shown['mac-thread'].prs).toEqual(knownPrs([]));
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  await act(async () => answer(index([pr(merged, 'vm-chief', 'MERGED', 'vm-worker')], [])));
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-worker'].prs).toEqual(knownPrs([merged]));
  fullView();
});

it('keeps a thread on a host that fails to answer unknown', async () => {
  vm = () => Promise.reject(new Error('vm: connection refused'));
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  await render(['vm-worker', 'mac-thread']);
  expect(shown['mac-thread'].prs).toEqual(knownPrs([]));
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
});

it("counts a host's open-only list as no answer, through a late and a failed full one", async () => {
  // The sidebar's view of open PRs primes the host's index with its open PRs only.
  const sidebar = modules.followPrIndex(() => {}, vi.fn());
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(
    vi
      .mocked(modules.workflow)
      .mock.calls.some(([, , input]) => (input as { openOnly?: boolean })?.openOnly),
  ).toBe(true);
  await render(['vm-worker']);
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  // A full list asked by a closed-PR view is late: the open-only one held is still no answer.
  let fail!: (error: Error) => void;
  vm = () => new Promise((_, failed) => (fail = failed));
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  const fullView = modules.followPrIndex(() => {}, vi.fn(), true);
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  // It fails: still no answer.
  await act(async () => fail(new Error('vm: connection reset')));
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  fullView();
  sidebar();
});

it('leaves a thread whose host the window does not know unknown', async () => {
  await render(['elsewhere']);
  expect(shown.elsewhere.prs).toEqual(UNKNOWN_PRS);
});

it("resolves a chat against the PRs its owner's details carry, and none from a replica", () => {
  const w12 = 'https://github.com/acme/widgets/pull/12';
  // Every PR the thread attached, `via` its former ancestor too: what the owner's `details` say
  // before and after Make independent (`a_chats_details_carry_its_prs_from_its_owner_and_none_from_a_replica`
  // in `crates/core/src/workflow_tests.rs`).
  expect(attachedPrs({ referencePrs: [w12, merged] })).toBe(`${merged} ${w12}`);
  expect(attachedPrs({ referencePrs: [] })).toBe('');
  // Unknown: no details yet, this daemon's replica while the owner is offline, and a host from
  // before `referencePrs`.
  expect(attachedPrs(undefined)).toBeUndefined();
  expect(attachedPrs({ referencePrs: [merged], ownerOffline: true })).toBeUndefined();
  expect(attachedPrs({ referencePrs: null, ownerOffline: true })).toBeUndefined();
  expect(attachedPrs({})).toBeUndefined();
});

it('Gap 2: a filtered peer pr_index is never treated as complete, keeping bare #N plain even with closed view open', async () => {
  vm = async () => ({
    ...index([pr(openPr, 'vm-chief', 'OPEN', 'vm-worker')], ['vm-chief']),
    filtered: true,
  });
  const fullView = modules.followPrIndex(() => {}, vi.fn(), true);
  await render(['vm-chief', 'mac-thread']);
  expect(shown['mac-thread'].prs).toEqual(knownPrs([]));
  expect(shown['vm-chief'].prs).toEqual(UNKNOWN_PRS);

  const [peerRow] = modules.groupPeers([
    {
      id: 'peer-filtered',
      threadId: 'mac-thread',
      kind: 'peer',
      state: 'complete',
      from: 'vm-chief',
      text: 'Bare #1137 stays plain, explicit acme/hardware#1137 links.',
      peer: { kind: 'message' },
    },
  ]);
  await act(async () =>
    root.render(
      <modules.DaemonCapabilities value={['github_repositories']}>
        <modules.ThreadDirectory value={directory}>
          <modules.RepoUrls value={{ 'vm-chief': app }}>
            <modules.ThreadRepositories value={{ repoUrl: app }}>
              <modules.PeerMessage
                row={peerRow as Extract<typeof peerRow, { kind: 'peers' }>}
                fail={vi.fn()}
              />
            </modules.ThreadRepositories>
          </modules.RepoUrls>
        </modules.ThreadDirectory>
      </modules.DaemonCapabilities>,
    ),
  );
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  const hrefs = [...container.querySelectorAll('.user-text a')].map((a) => a.getAttribute('href'));
  // Only the explicit `acme/hardware#1137` links; bare `#1137` remains plain text.
  expect(hrefs).toEqual([openPr]);
  fullView();
});

it('Gap 2 mixed-version: an older host advertising thread_flag:private without filtered=true still keeps bare #N plain for an OSS daemon', async () => {
  modules.setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts: [
      {
        id: 'vm',
        name: 'vm',
        state: 'connected',
        synced: true,
        daemon: { capabilities: ['thread_flags', 'thread_flag:private'] },
      },
    ],
  });
  // Older remote daemon omits `filtered` even though it withholds private threads.
  vm = async () => index([pr(openPr, 'vm-chief', 'OPEN', 'vm-worker')], ['vm-chief']);
  const fullView = modules.followPrIndex(() => {}, vi.fn(), true);
  // OSS local daemon lacks `thread_flag:private`.
  await act(async () =>
    root.render(
      <modules.DaemonCapabilities value={['github_repositories', 'thread_flags']}>
        <modules.ThreadDirectory value={directory}>
          <Probe thread="vm-chief" />
        </modules.ThreadDirectory>
      </modules.DaemonCapabilities>,
    ),
  );
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-chief'].prs).toEqual(UNKNOWN_PRS);
  fullView();
});
