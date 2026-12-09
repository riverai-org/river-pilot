// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { UNKNOWN_PRS, knownPrs, type ReferenceRepositories } from '../src/githubRepositories';
import type { PrIndex } from '../src/prIndex';
import { attachedPrs } from '../src/threadReferences';
import type { MentionCandidate } from '../src/threadMentions';
import type { PullRequest } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ workflow: vi.fn(), backend: vi.fn() }));

const hardware = 'https://github.com/acme/hardware';
const merged = `${hardware}/pull/1137`;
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
  ThreadDirectory: typeof import('../src/hooks').ThreadDirectory;
  setHostsForTest: typeof import('../src/hosts').setHostsForTest;
  useThreadReferences: typeof import('../src/threadReferences').useThreadReferences;
  followPrIndex: typeof import('../src/prIndex').followPrIndex;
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
    ThreadDirectory: (await import('../src/hooks')).ThreadDirectory,
    setHostsForTest: (await import('../src/hosts')).setHostsForTest,
    useThreadReferences: (await import('../src/threadReferences')).useThreadReferences,
    followPrIndex: (await import('../src/prIndex')).followPrIndex,
  };
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement('div');
  root = createRoot(container);
  shown = {};
  modules.setHostsForTest({
    self: { id: 'mac', name: 'mac' },
    hosts: [{ id: 'vm', name: 'vm', state: 'connected', synced: true }],
  });
  // The linked host holds a merged hardware PR its delegated worker attached; asked for open
  // PRs only, it would leave it out.
  vm = async () => index([pr(merged, 'vm-chief', 'MERGED', 'vm-worker')], ['vm-chief']);
  vi.mocked(modules.workflow).mockImplementation(async (_thread, operation, input) => {
    expect(operation).toBe('pr_index');
    const { host, openOnly } = (input ?? {}) as { host?: string; openOnly?: boolean };
    if (!host) return index([], ['mac-thread']);
    const answer = await vm();
    return openOnly
      ? index(
          [],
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

it("keeps a linked host's merged PR among the PRs a thread's references resolve against", async () => {
  await render(['vm-worker', 'vm-chief']);
  for (const thread of ['vm-worker', 'vm-chief']) {
    expect(shown[thread].prs, thread).toEqual(knownPrs([merged]));
    expect(shown[thread].repositories, thread).toEqual([hardware]);
  }
  const asks = vi
    .mocked(modules.workflow)
    .mock.calls.map(([, , input]) => input as { host?: string; openOnly?: boolean } | undefined)
    .filter((input) => input?.host === 'vm');
  expect(asks.length).toBeGreaterThan(0);
  expect(asks.every((input) => !input?.openOnly)).toBe(true);
});

it("leaves a linked host's threads' PRs unknown until it answers, and while it cannot", async () => {
  let answer!: (value: PrIndex) => void;
  vm = () => new Promise((done) => (answer = done));
  await render(['vm-worker', 'mac-thread']);
  // This machine's index has arrived: its thread has no PRs. The linked host's has not: its
  // thread's PRs are unknown, not none, so a bare number there links nowhere.
  expect(shown['mac-thread'].prs).toEqual(knownPrs([]));
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  await act(async () => answer(index([pr(merged, 'vm-chief', 'MERGED', 'vm-worker')], [])));
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-worker'].prs).toEqual(knownPrs([merged]));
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
  // The full list a reference asks for is late: the open-only one held is no answer.
  let fail!: (error: Error) => void;
  vm = () => new Promise((_, failed) => (fail = failed));
  vi.spyOn(console, 'warn').mockImplementation(() => {});
  await render(['vm-worker']);
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
  // It fails: still no answer.
  await act(async () => fail(new Error('vm: connection reset')));
  for (let turn = 0; turn < 5; turn++) await act(async () => {});
  expect(shown['vm-worker'].prs).toEqual(UNKNOWN_PRS);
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
