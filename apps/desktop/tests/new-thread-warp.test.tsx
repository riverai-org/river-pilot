// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { NewThread } from '../src/NewThread';
import { defaultConfig, type Thread, type Warp } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), workflow: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
const project = { root: '/repo', name: 'repo' };
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

// A thread here and one on the shared daemon `team-box`, both in `/repo`,
// each in a warp of its own host's; the shared one listed first.
const threads = [
  { id: 'mine', host: 'self-id', cwd: '/repo', warp: 'w-mine' },
  { id: 'theirs', host: 'team-id', cwd: '/repo', warp: 'w-team' },
] as Thread[];
const warps: Warp[] = [
  { id: 'w-team', name: 'Team warp', color: 0, sharedHost: 'team-id' },
  { id: 'w-mine', name: 'My warp', color: 1 },
];

function hosts(shared: boolean, pinned = false) {
  setHostsForTest({
    self: { id: 'self-id', name: 'here', shared: false },
    config: { defaultHost: '', hosts: [{ name: 'team-box', workspace: '', command: [] }] },
    hosts: [
      {
        name: 'team-box',
        id: 'team-id',
        state: 'connected',
        daemon: { shared },
        ...(pinned ? { shared: true } : {}),
      },
    ],
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', {
    getItem: vi.fn(() => null),
    setItem: vi.fn(),
    removeItem: vi.fn(),
  });
  vi.mocked(workflow).mockImplementation(async (_id, operation) => {
    if (operation === 'projects') return [project];
    if (operation === 'worktrees')
      return [{ path: '/repo', branch: 'main', head: null, primary: true, owner: null }];
    if (operation === 'import_candidates') return [];
    if (operation === 'worktree_defaults') return { branch: 'new', destination: '/new' };
    throw new Error(`Unexpected operation: ${operation}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  setHostsForTest({});
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function offered(initialHost: string): Promise<string | null> {
  await act(async () =>
    root.render(
      <NewThread
        config={defaultConfig}
        model="gpt-5.5"
        effort="high"
        threads={threads}
        warps={warps}
        project={initialHost === '' ? project : undefined}
        initialHost={initialHost}
        defaultWorkspace="/repo"
        created={vi.fn()}
        close={vi.fn()}
      />,
    ),
  );
  // An existing worktree: a fresh one is in no warp's folder.
  await act(async () => {
    const select = container.querySelector<HTMLSelectElement>('select[aria-label="Workspace"]')!;
    select.value = '/repo';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  return container.querySelector('.join-warp')?.textContent ?? null;
}

it('offers a thread here only a warp of this machine’s, never a shared daemon’s', async () => {
  hosts(true);
  expect(await offered('')).toContain('My warp');
});

it('offers a thread on a shared daemon only a warp of that daemon’s', async () => {
  hosts(true);
  expect(await offered('team-box')).toContain('Team warp');
});

// A daemon that turned shared mode off is still held as shared (pinned),
// and so is its warp.
it('offers a thread on a host held as shared that daemon’s warp, whatever it says now', async () => {
  hosts(false, true);
  expect(await offered('team-box')).toContain('Team warp');
});

it('offers a thread on a personal host no shared daemon’s warp', async () => {
  hosts(false);
  expect(await offered('team-box')).toContain('My warp');
});
