// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { NewThread } from '../src/NewThread';
import { defaultConfig } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), workflow: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
const launched = { root: '/Users/ada/code/app', name: 'app' };
const remote = { root: '/home/ada/code/webapp', name: 'webapp' };
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', {
    getItem: vi.fn(() => null),
    setItem: vi.fn(),
    removeItem: vi.fn(),
  });
  setHostsForTest({
    self: { id: 'mac', name: 'ada-mbp' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 1 }],
    config: {
      defaultHost: 'vm-ada',
      hosts: [{ name: 'vm-ada', workspace: remote.root, command: [] }],
    },
  });
  vi.mocked(workflow).mockImplementation(async (_id, operation, input) => {
    const host = (input as { host?: string } | undefined)?.host ?? '';
    if (operation === 'projects') return host ? [remote] : [launched];
    if (operation === 'worktrees') return [];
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
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function projectInput() {
  return container.querySelector<HTMLInputElement>('input[aria-label="Project"]')!.value;
}

function checkedHost() {
  return container.querySelector<HTMLButtonElement>('[role="radio"][aria-checked="true"]')!
    .textContent;
}

it('a launch project opens the form on this machine whatever the default host, and never reaches a peer', async () => {
  await act(async () =>
    root.render(
      <NewThread
        config={defaultConfig}
        model="gpt-5.5"
        effort="high"
        threads={[]}
        warps={[]}
        project={launched}
        defaultWorkspace="/Users/ada/code/default"
        created={vi.fn()}
        close={vi.fn()}
      />,
    ),
  );
  expect(checkedHost()).toBe('ada-mbp');
  expect(projectInput()).toBe(launched.root);

  await act(async () => {
    container
      .querySelectorAll<HTMLButtonElement>('[role="radio"]')
      .forEach((button) => button.textContent === 'vm-ada' && button.click());
  });
  expect(checkedHost()).toBe('vm-ada');
  expect(projectInput()).toBe(remote.root);
  const remoteCalls = vi
    .mocked(workflow)
    .mock.calls.filter(
      ([, , input]) => (input as { host?: string } | undefined)?.host === 'vm-ada',
    );
  expect(remoteCalls.length).toBeGreaterThan(0);
  for (const [, , input] of remoteCalls) {
    expect(JSON.stringify(input)).not.toContain(launched.root);
  }
});

it.each([
  ['refused', [{ id: 'vm', name: 'vm-ada', state: 'incompatible' as const }]],
  ['reconnecting', [{ id: 'vm', name: 'vm-ada', state: 'reconnecting' as const }]],
  ['not yet listed', []],
])('a default host that is %s opens the form on this machine', async (_, hosts) => {
  setHostsForTest({
    self: { id: 'mac', name: 'ada-mbp' },
    hosts,
    config: {
      defaultHost: 'vm-ada',
      hosts: [{ name: 'vm-ada', workspace: remote.root, command: [] }],
    },
  });
  await act(async () =>
    root.render(
      <NewThread
        config={defaultConfig}
        model="gpt-5.5"
        effort="high"
        threads={[]}
        warps={[]}
        defaultWorkspace="/Users/ada/code/default"
        created={vi.fn()}
        close={vi.fn()}
      />,
    ),
  );
  expect(checkedHost()).toBe('ada-mbp');
  expect(
    vi
      .mocked(workflow)
      .mock.calls.some(([, , input]) => (input as { host?: string } | undefined)?.host),
  ).toBe(false);
});
