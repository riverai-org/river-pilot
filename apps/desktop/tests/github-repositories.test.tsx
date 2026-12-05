// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { useListedRepositories } from '../src/githubRepositories';

vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn() }));

afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

/** Answers each owner's read through the returned functions, so a test orders the replies. */
function pendingReads() {
  const replies = new Map<
    string,
    { resolve(value: { repositories: string[] }): void; reject(error: Error): void }
  >();
  vi.mocked(workflow).mockImplementation(
    (_thread: string, _operation: string, input: object = {}) =>
      new Promise((resolve, reject) => {
        replies.set((input as { owner: string }).owner, {
          resolve: resolve as (value: { repositories: string[] }) => void,
          reject,
        });
      }),
  );
  return replies;
}

async function mount(known: string[]) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const seen: (readonly string[] | undefined)[] = [];
  function Probe() {
    seen.push(useListedRepositories(known, true));
    return null;
  }
  const root = createRoot(document.createElement('div'));
  await act(async () => root.render(<Probe />));
  return { seen, unmount: () => act(async () => root.unmount()) };
}

it('lists nothing until every owner has answered, so a shared name never looks unique', async () => {
  const replies = pendingReads();
  const { seen, unmount } = await mount([
    'https://github.com/slow-a/webapp',
    'https://github.com/slow-b/fleet',
  ]);
  expect([...replies.keys()].sort()).toEqual(['slow-a', 'slow-b']);
  await act(async () => replies.get('slow-a')!.resolve({ repositories: ['slow-a/tools'] }));
  expect(seen.at(-1)).toBeUndefined();
  await act(async () => replies.get('slow-b')!.resolve({ repositories: ['slow-b/tools'] }));
  expect(seen.at(-1)).toEqual([
    'https://github.com/slow-a/tools',
    'https://github.com/slow-b/tools',
  ]);
  await unmount();
});

it('lists nothing while one owner failed, rather than the others alone', async () => {
  const replies = pendingReads();
  const { seen, unmount } = await mount([
    'https://github.com/fails-a/webapp',
    'https://github.com/fails-b/fleet',
  ]);
  await act(async () => replies.get('fails-a')!.resolve({ repositories: ['fails-a/tools'] }));
  await act(async () => replies.get('fails-b')!.reject(new Error('gh: not logged in')));
  expect(seen.at(-1)).toBeUndefined();
  await unmount();
});
