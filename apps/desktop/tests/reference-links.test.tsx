// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { RepoUrls, ThreadRepositories, knownPrs } from '../src/githubRepositories';
import { KEPT, useCommit } from '../src/githubCommits';
import { DaemonCapabilities, ThreadDirectory } from '../src/hooks';
import { Markdown } from '../src/Markdown';
import { PeerMessage } from '../src/PeerMessage';
import { groupPeers } from '../src/peerRows';
import { NeedsYou } from '../src/NeedsYou';
import { QuestionCard } from '../src/QuestionCard';
import { RIVER_PILOT_SENDER, report } from '../src/report';
import type { Item, NeedsHuman, Thread } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
// The PR index lists one PR of `thread`, in gitops, so its chat knows that repository, and one
// in hardware that `worker`, a delegated child of `chief`, attached for it.
vi.mock('../src/prIndex', () => ({
  completeHosts: () => [],
  followPrIndex: (show: (index: object) => void) => {
    show({
      prs: [
        { threadId: 'thread', url: 'https://github.com/acme/gitops/pull/1' },
        { threadId: 'chief', via: 'worker', url: 'https://github.com/acme/hardware/pull/1137' },
      ],
      threads: [],
    });
    return () => {};
  },
}));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('../src/api', async () => ({
  workflow: vi.fn(),
  act: vi.fn().mockResolvedValue({}),
  isLinkError: (await import('../src/linkError')).isLinkError,
}));
vi.mock('../src/report', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/report')>()),
  report: vi.fn(),
}));

const appRepo = 'https://github.com/acme/app';
const gitops = 'https://github.com/acme/gitops';
const oid = (sha: string) => sha.padEnd(40, '0');
let container: HTMLDivElement;
let root: Root;
const fail = (error: unknown) => {
  throw error;
};

/** GitHub has a commit for each SHA in `known`, and none for any other. */
function github(known: string[]) {
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input = {}) => {
    // A word that could be a plan ID prefix also reads the plan index, once.
    if (operation === 'plans') return { plans: [] };
    // GitHub lists no other repository for the owner.
    if (operation === 'github_repositories') return { repositories: [] };
    expect(operation).toBe('github_commits');
    const { shas } = input as { shas: string[] };
    return {
      commits: Object.fromEntries(
        shas.map((sha) => [
          sha,
          known.includes(sha) ? { oid: oid(sha), headline: `Headline ${sha}` } : null,
        ]),
      ),
    };
  });
}

/** The threads the window knows, every one this machine's: the hosts whose PRs it holds. */
const directory = ['thread', 'receiver', 'gitops-thread', 'chief', 'worker'].map((id) => ({
  id,
  title: id,
  placement: 'active' as const,
}));

async function render(node: ReactNode, capabilities = ['github_commits']) {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <ThreadDirectory value={directory}>{node}</ThreadDirectory>
      </DaemonCapabilities>,
    ),
  );
  // Lookups leave together after the render; their answers arrive on later turns.
  // A SHA one repository lacks is asked of the next on a later turn.
  for (let turn = 0; turn < 12; turn++)
    await act(async () => new Promise((resolve) => setTimeout(resolve)));
}

const links = (scope: Element = container) =>
  [...scope.querySelectorAll('a')].map((link) => [link.textContent, link.getAttribute('href')]);

beforeEach(() => {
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

it('asks GitHub about each SHA-like word in prose or alone in inline code, and only those', async () => {
  const shas = ['2ecdb3a', '5a7eadc316', 'c0ffee1', oid('2ecdb3a77a'), 'abc1234'];
  github(shas);
  const text = [
    'Merged as 2ecdb3a, then `5a7eadc316` and **c0ffee1**.',
    `Full ${oid('2ecdb3a77a')} (abc1234).`,
    [
      '1234567 deadbeef ABC1234 abc123 615d93e3-aad0-41a6-8e1a-0fc3c787b9c5',
      'sha256:aaa1111 0xbbb2222 #ccc3333 path/ddd4444 eee5555.txt fff6666-branch @aab7777',
      '`git show abb8888` ' + 'a1'.repeat(21),
    ].join(' '),
    '# Heading 9abc123',
    '[link 8abc123](https://example.com)',
    '```\n7abc123\n```',
  ].join('\n\n');
  await render(<Markdown text={text} repoUrl={appRepo} />);
  const lookups = vi.mocked(workflow).mock.calls.filter(([, operation]) => operation !== 'plans');
  expect(lookups).toHaveLength(1);
  expect(workflow).toHaveBeenCalledWith('', 'github_commits', {
    repository: 'acme/app',
    shas,
  });
  expect(links()).toEqual([
    ...shas.map((sha) => [sha, `${appRepo}/commit/${oid(sha)}`]),
    ['link 8abc123', 'https://example.com'],
  ]);
  expect(container.querySelector('a code')?.textContent).toBe('5a7eadc316');
  expect(container.querySelector('a[href*="commit"]')?.getAttribute('title')).toBe(
    'Headline 2ecdb3a',
  );
});

it('leaves a SHA GitHub has no commit for as plain text, and opens a confirmed one on click', async () => {
  github(['d00d123']);
  await render(<Markdown text="Fixed in d00d123, not in e11e123." repoUrl={appRepo} />);
  expect(links()).toEqual([['d00d123', `${appRepo}/commit/${oid('d00d123')}`]]);
  expect(container.textContent).toBe('Fixed in d00d123, not in e11e123.');
  await act(async () => container.querySelector('a')!.click());
  expect(openUrl).toHaveBeenCalledWith(`${appRepo}/commit/${oid('d00d123')}`);
});

it('never asks a daemon that cannot look commits up, and keeps SHAs plain when a lookup fails', async () => {
  await render(<Markdown text="Fixed in f00d123." repoUrl={appRepo} />, []);
  expect(workflow).not.toHaveBeenCalled();
  expect(links()).toEqual([]);
  vi.mocked(workflow).mockRejectedValue(new Error('gh: not logged in'));
  await render(<Markdown text="Fixed in f00d124." repoUrl={appRepo} />);
  expect(links()).toEqual([]);
  expect(report).toHaveBeenCalledWith(new Error('gh: not logged in'));
});

/** GitHub has a commit for each SHA its repository lists in `known`, and none for any other. */
function githubByRepository(known: Record<string, string[]>) {
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input = {}) => {
    expect(operation).toBe('github_commits');
    const { repository, shas } = input as { repository: string; shas: string[] };
    return {
      commits: Object.fromEntries(
        shas.map((sha) => [
          sha,
          known[repository]?.includes(sha) ? { oid: oid(sha), headline: repository } : null,
        ]),
      ),
    };
  });
}

const asked = () =>
  vi.mocked(workflow).mock.calls.map(([, , input]) => {
    const { repository, shas } = input as { repository: string; shas: string[] };
    return [repository, shas];
  });

it('links a SHA the workspace lacks to a repository the message names or the thread works with', async () => {
  const hardware = 'https://github.com/acme/hardware';
  githubByRepository({
    'acme/app': ['aaa1111'],
    'acme/hardware': ['aaa1111', 'bbb2222'],
    'acme/gitops': ['ccc3333'],
  });
  const text =
    'Merged [hardware#12](' +
    hardware +
    '/pull/12) as bbb2222, `ccc3333` and aaa1111; not ddd4444.';
  await render(<Markdown text={text} repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([
    ['hardware#12', `${hardware}/pull/12`],
    ['bbb2222', `${hardware}/commit/${oid('bbb2222')}`],
    ['ccc3333', `${gitops}/commit/${oid('ccc3333')}`],
    // The workspace's commit wins over another repository's.
    ['aaa1111', `${appRepo}/commit/${oid('aaa1111')}`],
  ]);
  // Each repository is asked only about the SHAs those before it lack.
  expect(asked()).toEqual([
    ['acme/app', ['bbb2222', 'ccc3333', 'aaa1111', 'ddd4444']],
    ['acme/hardware', ['bbb2222', 'ccc3333', 'ddd4444']],
    ['acme/gitops', ['ccc3333', 'ddd4444']],
  ]);
});

it('passes over a repository whose lookup fails, but never past a failed workspace lookup', async () => {
  githubByRepository({ 'acme/gitops': ['abd1234'] });
  const fallible = vi.mocked(workflow).getMockImplementation()!;
  let workspaceFails = false;
  vi.mocked(workflow).mockImplementation(async (thread, operation, input = {}) => {
    const { repository } = input as { repository: string };
    if (repository === 'gone/repo' || (workspaceFails && repository === 'acme/app'))
      throw new Error('GitHub has no repository');
    return fallible(thread, operation, input);
  });
  const text = 'See https://github.com/gone/repo; merged as abd1234.';
  await render(<Markdown text={text} repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([
    ['https://github.com/gone/repo', 'https://github.com/gone/repo'],
    ['abd1234', `${gitops}/commit/${oid('abd1234')}`],
  ]);
  workspaceFails = true;
  vi.mocked(workflow).mockClear();
  await render(<Markdown text="Merged as abd5678." repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([]);
  expect(asked()).toEqual([['acme/app', ['abd5678']]]);
});

it('links no fallback when the workspace refresh after an expired miss fails', async () => {
  let now = Date.parse('2026-11-24T00:00:00Z');
  vi.spyOn(Date, 'now').mockImplementation(() => now);
  githubByRepository({ 'acme/gitops': ['abe1234'] });
  const fallible = vi.mocked(workflow).getMockImplementation()!;
  const text = 'Merged as abe1234.';
  await render(<Markdown key="first" text={text} repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([['abe1234', `${gitops}/commit/${oid('abe1234')}`]]);
  // The workspace's miss expires, and asking it again fails.
  now += 11 * 60_000;
  vi.mocked(workflow).mockImplementation(async (thread, operation, input = {}) => {
    if ((input as { repository: string }).repository === 'acme/app')
      throw new Error('gh: rate limited');
    return fallible(thread, operation, input);
  });
  await render(<Markdown key="again" text={text} repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([]);
  vi.restoreAllMocks();
});

it('asks a short name GitHub lists for the owner, and at most four repositories besides the workspace', async () => {
  githubByRepository({ 'acme/hardware': ['eee5555'] });
  await render(
    <Markdown
      text="hardware#3 merged as eee5555."
      repoUrl={appRepo}
      prs={knownPrs([])}
      listed={[appRepo, 'https://github.com/acme/hardware']}
    />,
  );
  expect(links()).toEqual([
    ['hardware#3', 'https://github.com/acme/hardware/pull/3'],
    ['eee5555', `https://github.com/acme/hardware/commit/${oid('eee5555')}`],
  ]);
  vi.mocked(workflow).mockClear();
  githubByRepository({});
  const others = ['a', 'b', 'c', 'd', 'e', 'f'].map((name) => `https://github.com/org/${name}`);
  await render(<Markdown text="Not found: fff6666." repoUrl={appRepo} repositories={others} />);
  expect(links()).toEqual([]);
  expect(asked().map(([repository]) => repository)).toEqual([
    'acme/app',
    'org/a',
    'org/b',
    'org/c',
    'org/d',
  ]);
  // The workspace named in the message, or among the thread's repositories, takes no
  // fallback place of its own.
  vi.mocked(workflow).mockClear();
  await render(
    <Markdown
      text={`See ${appRepo} for fff7777.`}
      repoUrl={appRepo}
      repositories={[appRepo, ...others]}
    />,
  );
  expect(asked().map(([repository]) => repository)).toEqual([
    'acme/app',
    'org/a',
    'org/b',
    'org/c',
    'org/d',
  ]);
});

it('links owner/repo@sha to that repository alone, and leaves SHAs in links and code as written', async () => {
  const hardware = 'https://github.com/acme/hardware';
  githubByRepository({ 'acme/hardware': ['abc1234', 'abc5678'] });
  const text = [
    'Fixed in acme/hardware@abc1234, not acme/hardware@ABC1234.',
    `See ${hardware}/commit/abc5678, <${hardware}/commit/abc5678> and [abc5678](https://example.com).`,
    '`git show abc5678`',
  ].join('\n\n');
  await render(<Markdown text={text} repoUrl={appRepo} repositories={[gitops]} />);
  expect(links()).toEqual([
    ['acme/hardware@abc1234', `${hardware}/commit/${oid('abc1234')}`],
    [`${hardware}/commit/abc5678`, `${hardware}/commit/abc5678`],
    [`${hardware}/commit/abc5678`, `${hardware}/commit/abc5678`],
    ['abc5678', 'https://example.com'],
  ]);
  expect(asked()).toEqual([['acme/hardware', ['abc1234']]]);
});

it('links references in a pending and an answered question to the thread repository', async () => {
  github(['ace1234']);
  const item: Item = {
    id: 'question',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    text: '',
    request: {
      id: 'request',
      question: true,
      questions: [{ id: 'q', question: 'Merge #215 (ace1234)?\n\nThen gitops #7.', options: [] }],
    },
  };
  for (const state of ['pending', 'resolved'] as const) {
    await render(
      // The thread's own PR #215 names its repository though the question names gitops too.
      <ThreadRepositories
        value={{
          repoUrl: appRepo,
          repositories: [gitops],
          prs: knownPrs([`${appRepo}/pull/215`]),
          listed: [],
        }}
      >
        <QuestionCard item={{ ...item, state }} fail={fail} />
      </ThreadRepositories>,
    );
    expect(links()).toEqual([
      ['#215', `${appRepo}/pull/215`],
      ['ace1234', `${appRepo}/commit/${oid('ace1234')}`],
      ['gitops #7', `${gitops}/pull/7`],
    ]);
  }
});

it("links a peer message to its sender's repository, and River Pilot's to this thread's", async () => {
  github([]);
  const peer = (from: string): Item => ({
    id: `peer-${from}`,
    threadId: 'receiver',
    kind: 'peer',
    state: 'complete',
    from,
    text: 'Opened #42.',
    peer: { kind: 'message' },
  });
  for (const [from, repository] of [
    ['gitops-thread', gitops],
    [RIVER_PILOT_SENDER, appRepo],
    ['unknown-thread', undefined],
  ] as const) {
    const [row] = groupPeers([peer(from)]);
    await render(
      <RepoUrls value={{ 'gitops-thread': gitops, receiver: appRepo }}>
        <ThreadRepositories value={{ repoUrl: appRepo, prs: knownPrs([]), listed: [] }}>
          <PeerMessage row={row as Extract<typeof row, { kind: 'peers' }>} fail={fail} />
        </ThreadRepositories>
      </RepoUrls>,
      ['github_commits', 'github_repositories'],
    );
    await act(async () => {
      const details = container.querySelector('details')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    expect(links(container.querySelector('.user-text')!)).toEqual(
      repository ? [['#42', `${repository}/pull/42`]] : [],
    );
  }
});

it("links a delegated child's number to the PR it attached, which its ancestor holds", async () => {
  github([]);
  for (const from of ['worker', 'chief']) {
    const [row] = groupPeers([
      {
        id: `peer-${from}`,
        threadId: 'receiver',
        kind: 'peer',
        state: 'complete',
        from,
        text: '#1137 merged.',
        peer: { kind: 'message' },
      },
    ]);
    await render(
      <RepoUrls value={{ worker: appRepo, chief: appRepo, receiver: appRepo }}>
        <ThreadRepositories value={{ repoUrl: appRepo }}>
          <PeerMessage row={row as Extract<typeof row, { kind: 'peers' }>} fail={fail} />
        </ThreadRepositories>
      </RepoUrls>,
    );
    await act(async () => {
      const details = container.querySelector('details')!;
      details.open = true;
      details.dispatchEvent(new Event('toggle'));
    });
    expect(links(container.querySelector('.user-text')!), from).toEqual([
      ['#1137', 'https://github.com/acme/hardware/pull/1137'],
    ]);
  }
});

it("resolves a thread's references in Needs you and its peer messages as its chat does", async () => {
  github([]);
  const question = 'Merge gitops #7 first?';
  const item: Item = {
    id: 'question',
    threadId: 'thread',
    kind: 'question',
    state: 'pending',
    text: '',
    request: { id: 'request', question: true, questions: [{ id: 'q', question, options: [] }] },
  };
  const expected = [['gitops #7', `${gitops}/pull/7`]];
  // The chat knows gitops from the thread's PR.
  await render(
    <ThreadRepositories value={{ repoUrl: appRepo, repositories: [gitops], prs: knownPrs([]) }}>
      <QuestionCard item={item} fail={fail} />
    </ThreadRepositories>,
  );
  expect(links()).toEqual(expected);
  const need = (id: string, extra: Partial<NeedsHuman>): NeedsHuman => ({
    id,
    kind: 'decision',
    dismissed: false,
    version: 'v1',
    title: id,
    url: 'thread:thread',
    threadId: 'thread',
    threadTitle: 'Thread',
    since: '2026-11-18T12:00:00Z',
    ...extra,
  });
  await render(
    <RepoUrls value={{ thread: appRepo }}>
      <NeedsYou
        needs={[
          need('decision', { question: item }),
          need('action', { declaredKind: 'action', body: question }),
        ]}
        threads={[{ id: 'thread', title: 'Thread', status: 'idle' } as Thread]}
        warps={[]}
        openThread={vi.fn()}
        filesOf={() => ({ host: null, openDocument: vi.fn() })}
        fail={fail}
      />
    </RepoUrls>,
  );
  await act(async () => container.querySelector<HTMLButtonElement>('button.need-header')!.click());
  expect(links(container.querySelector('.need-question')!)).toEqual(expected);
  expect(links(container.querySelector('.need-body')!)).toEqual(expected);
  // A peer message the thread sent to another thread, whose chat knows other repositories.
  const [row] = groupPeers([
    {
      id: 'peer',
      threadId: 'receiver',
      kind: 'peer',
      state: 'complete',
      from: 'thread',
      text: question,
      peer: { kind: 'message' },
    },
  ]);
  await render(
    <RepoUrls value={{ thread: appRepo, receiver: appRepo }}>
      <ThreadRepositories value={{ repoUrl: appRepo }}>
        <PeerMessage row={row as Extract<typeof row, { kind: 'peers' }>} fail={fail} />
      </ThreadRepositories>
    </RepoUrls>,
  );
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  expect(links(container.querySelector('.user-text')!)).toEqual(expected);
});

/** A view showing a commit as a link does, rendering nothing of its own: the others below fill
 * the cache as links would, without rendering two thousand of them. */
function Shows({ href }: { href: string }) {
  useCommit(href, true);
  return null;
}

it('keeps the answer for a commit a link shows, however many others the cache drops', async () => {
  const kept = 'beef123';
  const others = Array.from({ length: KEPT + 1 }, (_, n) => `a${n.toString(16).padStart(6, '0')}`);
  github([kept, ...others, 'cafe123']);
  const shown = <Markdown key="kept" text={`Kept: ${kept}.`} repoUrl={appRepo} />;
  await render(
    <>
      {shown}
      {others.map((sha) => (
        <Shows key={sha} href={`${appRepo}/commit/${sha}`} />
      ))}
    </>,
  );
  // The others leave the screen, and one more SHA makes the cache drop the oldest answers.
  await render(
    <>
      {shown}
      <Markdown key="new" text="cafe123" repoUrl={appRepo} />
    </>,
  );
  expect(links()).toEqual([
    [kept, `${appRepo}/commit/${oid(kept)}`],
    ['cafe123', `${appRepo}/commit/${oid('cafe123')}`],
  ]);
});

it('never looks up a UUID prefix or thread reference as a commit SHA', async () => {
  github(['fae56938', 'dead1234', 'fed9876']);
  const text =
    'Staffed [@Persist](thread:fae56938-5791-4637-a358-f119596f9db6) (`fae56938`), also fae56938 and `dead1234` (thread:dead1234), commit fed9876.';
  await render(<Markdown text={text} repoUrl={appRepo} />);
  const lookups = vi.mocked(workflow).mock.calls.filter(([, operation]) => operation !== 'plans');
  expect(lookups).toHaveLength(1);
  expect(workflow).toHaveBeenCalledWith('', 'github_commits', {
    repository: 'acme/app',
    shas: ['fed9876'],
  });
  expect(links()).toEqual([['fed9876', `${appRepo}/commit/${oid('fed9876')}`]]);
});

it('defers commit lookups while streaming so partial GitHub URLs are never queried', async () => {
  githubByRepository({ 'acme/app': ['fed1234'] });
  const partial = 'Waiting on `abc12345` (PR [#312](https://github.com/acme/ap';
  await render(<Markdown text={partial} repoUrl={appRepo} streaming />);
  const streamingLookups = vi
    .mocked(workflow)
    .mock.calls.filter(([, operation]) => operation === 'github_commits');
  expect(streamingLookups).toEqual([]);
  const complete = 'Waiting on `fed1234` (PR [#312](https://github.com/acme/app/pull/312)).';
  await render(<Markdown text={complete} repoUrl={appRepo} streaming={false} />);
  expect(asked()).toEqual([['acme/app', ['fed1234']]]);
  expect(links()).toEqual([
    ['fed1234', `${appRepo}/commit/${oid('fed1234')}`],
    ['#312', `${appRepo}/pull/312`],
  ]);
});
