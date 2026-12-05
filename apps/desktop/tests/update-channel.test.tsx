// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act } from 'react';
import { flushDrafts } from '../src/composerDrafts';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { UpdateDialog, useUpdates } from '../src/UpdateControls';
import type { UpdateStatus } from '../src/updateInstall';

vi.mock('../src/composerDrafts', () => ({ flushDrafts: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const ready: UpdateStatus = {
  currentBuildId: '261002-deadbeef',
  installedChannel: 'release',
  channel: 'release',
  development: false,
  available: { buildId: '261002-abcdef01', channel: 'release', notes: null },
  phase: 'ready',
  received: 100,
  total: 100,
  error: null,
};
let root: Root;
let container: HTMLDivElement;
let updates: ReturnType<typeof useUpdates>;

function Harness() {
  updates = useUpdates();
  return <UpdateDialog updates={updates} />;
}

/** The host commands the window sent, apart from letting go of a restart's drain at load. */
const commands = () =>
  vi.mocked(invoke).mock.calls.filter(([command]) => command !== 'release_restart');

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  root = createRoot(container);
  vi.mocked(flushDrafts).mockReset().mockResolvedValue(undefined);
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockClear();
  vi.mocked(invoke).mockResolvedValue(ready);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('clears the reviewed candidate immediately, saves the channel, and waits for an explicit check', async () => {
  await act(async () => root.render(<Harness />));
  let complete!: (status: UpdateStatus) => void;
  vi.mocked(invoke).mockImplementation(async (command) => {
    expect(command).toBe('set_update_channel');
    return new Promise<UpdateStatus>((resolve) => {
      complete = resolve;
    });
  });
  let changing!: Promise<void>;
  await act(async () => {
    changing = updates.setChannel('main');
  });
  expect(updates.status?.available).toBeNull();
  expect(container.querySelector('select')?.disabled).toBe(true);
  expect(container.textContent).toContain('Saving update channel');
  expect(container.textContent).not.toContain('Restart');
  await act(async () => {
    await updates.install();
    await updates.setChannel('release');
  });
  expect(commands()).toHaveLength(2);
  await act(async () => {
    complete({ ...ready, channel: 'main', available: null, phase: 'idle' });
    await changing;
  });
  expect(invoke).toHaveBeenLastCalledWith('set_update_channel', { channel: 'main' });
  expect(updates.status?.channel).toBe('main');
  expect(updates.status?.installedChannel).toBe('release');
  expect(container.querySelector('select')?.value).toBe('main');
  expect(container.querySelector('select')?.disabled).toBe(false);
  expect(invoke).not.toHaveBeenCalledWith('check_update');
});

it('reports a failed preference save without restoring the stale candidate', async () => {
  await act(async () => root.render(<Harness />));
  vi.mocked(invoke).mockRejectedValue(new Error('Saving update channel: disk full'));
  await act(async () => updates.setChannel('main'));
  expect(updates.status?.available).toBeNull();
  expect(updates.status?.channel).toBe('release');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('disk full');
  expect(container.querySelector('select')?.disabled).toBe(false);
});

it.each(['checking', 'downloading', 'staging', 'installing'] as const)(
  'cannot switch channels while %s',
  async (phase) => {
    vi.mocked(invoke).mockResolvedValue({ ...ready, phase });
    await act(async () => root.render(<Harness />));
    expect(container.querySelector('select')?.disabled).toBe(true);
    await act(async () => updates.setChannel('main'));
    expect(commands()).toHaveLength(1);
  },
);

it('saves a development build channel without enabling self-update', async () => {
  const development: UpdateStatus = {
    ...ready,
    development: true,
    installedChannel: 'dev',
    available: null,
    phase: 'idle',
  };
  vi.mocked(invoke).mockResolvedValue(development);
  await act(async () => root.render(<Harness />));
  expect(container.querySelector('select')?.disabled).toBe(false);
  vi.mocked(invoke).mockResolvedValue({ ...development, channel: 'main' });
  await act(async () => {
    const select = container.querySelector('select')!;
    select.value = 'main';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(invoke).toHaveBeenLastCalledWith('set_update_channel', { channel: 'main' });
  expect(container.querySelector('select')?.value).toBe('main');
  expect(container.querySelector('select')?.disabled).toBe(false);
  expect(container.textContent).toContain('Install a signed River Pilot build');
  expect([...container.querySelectorAll('button')].map((button) => button.textContent)).toEqual([
    'Close',
  ]);
  expect(invoke).not.toHaveBeenCalledWith('check_update');
});

it('keeps a signed client-only window outside the local updater', async () => {
  vi.mocked(invoke).mockResolvedValue({
    ...ready,
    clientOnly: true,
    available: null,
    phase: 'idle',
  });
  await act(async () => root.render(<Harness />));
  expect(updates.status?.development).toBe(false);
  expect(container.querySelector('select')?.disabled).toBe(true);
  expect([...container.querySelectorAll('button')].map((button) => button.textContent)).toEqual([
    'Close',
  ]);
  expect(flushDrafts).not.toHaveBeenCalled();
  expect(commands()).toEqual([['update_status']]);
});

it('checks again after deferring a downloaded build and reviews the newer candidate', async () => {
  await act(async () => root.render(<Harness />));
  await act(async () => updates.setOpen(true));
  await act(async () => container.querySelector<HTMLButtonElement>('button')!.click());
  expect(updates.open).toBe(false);
  expect(updates.status?.available?.buildId).toBe(ready.available!.buildId);
  const newer = { ...ready, available: { ...ready.available!, buildId: '261002-newer123' } };
  vi.mocked(invoke).mockResolvedValue(newer);
  await act(async () => updates.check());
  expect(invoke).toHaveBeenLastCalledWith('check_update');
  expect(updates.open).toBe(true);
  expect(container.querySelector('h2')?.textContent).toContain(newer.available.buildId);
  expect(flushDrafts).not.toHaveBeenCalled();
  expect(invoke).not.toHaveBeenCalledWith('install_update', expect.anything());
});

it('keeps the dialog up while the installer takes over, so nothing is typed that the restart would lose, and prevents duplicate operations', async () => {
  await act(async () => root.render(<Harness />));
  let complete!: () => void;
  const pending = new Promise<void>((resolve) => {
    complete = resolve;
  });
  vi.mocked(invoke).mockReturnValue(pending);
  let installing!: Promise<unknown>;
  await act(async () => {
    updates.setOpen(true);
    installing = updates.install();
  });
  expect(updates.busy).toBe(true);
  expect(container.querySelector<HTMLButtonElement>('button')!.textContent).toBe('Close');
  expect(container.querySelector<HTMLButtonElement>('button')!.disabled).toBe(true);
  expect(container.textContent).toContain('Restarting…');
  for (const dismiss of [
    () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
    () => updates.dismiss(),
    () =>
      container.querySelector('dialog')!.dispatchEvent(new Event('cancel', { cancelable: true })),
  ]) {
    await act(async () => {
      dismiss();
    });
    expect(updates.open).toBe(true);
    await act(async () => {
      await updates.install();
      await updates.check();
      await updates.setChannel('main');
    });
    expect(flushDrafts).toHaveBeenCalledOnce();
    expect(invoke).not.toHaveBeenCalledWith('check_update');
    expect(invoke).not.toHaveBeenCalledWith('set_update_channel', expect.anything());
  }
  await act(async () => {
    complete();
    await installing;
  });
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'install_update'),
  ).toHaveLength(1);
  await act(async () => {
    await updates.check();
    await updates.install();
  });
  expect(invoke).not.toHaveBeenCalledWith('check_update');
  expect(flushDrafts).toHaveBeenCalledOnce();
});

it.each(['Escape', 'cancel', 'button'])(
  'cancels a pending save on %s without a late install and allows explicit retry',
  async (dismissal) => {
    await act(async () => root.render(<Harness />));
    let complete!: () => void;
    vi.mocked(flushDrafts).mockReturnValueOnce(
      new Promise<void>((resolve) => {
        complete = resolve;
      }),
    );
    let installing!: Promise<unknown>;
    await act(async () => {
      updates.setOpen(true);
      installing = updates.install();
      void updates.install();
    });
    expect(flushDrafts).toHaveBeenCalledOnce();
    expect(updates.saving).toBe(true);
    expect(container.querySelector<HTMLButtonElement>('button')!.textContent).toBe(
      'Cancel restart',
    );
    expect(container.textContent).toContain('Closing this window cancels the restart');
    await act(async () => {
      if (dismissal === 'Escape')
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      else if (dismissal === 'cancel')
        container.querySelector('dialog')!.dispatchEvent(new Event('cancel', { cancelable: true }));
      else container.querySelector<HTMLButtonElement>('button')!.click();
      await installing;
    });
    expect(updates.open).toBe(false);
    expect(updates.busy).toBe(false);
    expect(updates.error).toBe('');
    await act(async () => {
      complete();
    });
    expect(invoke).not.toHaveBeenCalledWith('install_update', expect.anything());
    await act(async () => {
      updates.setOpen(true);
    });
    expect(invoke).not.toHaveBeenCalledWith('install_update', expect.anything());
    await act(async () => updates.install());
    expect(flushDrafts).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenLastCalledWith('install_update', {
      buildId: ready.available!.buildId,
      channel: 'release',
    });
  },
);

it.each(['saving', 'installing'] as const)('allows Restart retry after %s fails', async (stage) => {
  await act(async () => root.render(<Harness />));
  const error = new Error('Update preparation failed');
  if (stage === 'saving') vi.mocked(flushDrafts).mockRejectedValueOnce(error);
  else vi.mocked(invoke).mockRejectedValueOnce(error);
  await act(async () => updates.install());
  expect(updates.busy).toBe(false);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(error.message);
  await act(async () => updates.install());
  expect(flushDrafts).toHaveBeenCalledTimes(2);
  expect(invoke).toHaveBeenLastCalledWith('install_update', {
    buildId: ready.available!.buildId,
    channel: 'release',
  });
  expect(updates.error).toBe('');
});

it('acknowledges a check before IPC responds and keeps the successful result until the next check', async () => {
  const latest = { ...ready, channel: 'main' as const, available: null, phase: 'idle' as const };
  vi.mocked(invoke).mockResolvedValue(latest);
  await act(async () => root.render(<Harness />));
  expect(container.textContent).not.toContain('Already at the latest version');
  let complete!: (status: UpdateStatus) => void;
  vi.mocked(invoke).mockImplementation(
    () =>
      new Promise((resolve) => {
        complete = resolve;
      }),
  );
  let checking!: Promise<unknown>;
  await act(async () => {
    checking = updates.check();
  });
  expect(container.textContent).toContain('Checking for updates');
  expect(container.querySelector('select')?.disabled).toBe(true);
  await act(async () => {
    complete(latest);
    await checking;
  });
  expect(container.querySelector('[role="status"]')?.textContent).toContain(
    `Already at the latest version: ${latest.currentBuildId} (Main)`,
  );
  await act(async () => {
    updates.dismiss();
    updates.setOpen(true);
  });
  expect(container.textContent).toContain('Already at the latest version');
  vi.mocked(invoke).mockResolvedValue({ ...latest, error: 'GitHub unavailable' });
  await act(async () => updates.check());
  expect(container.textContent).not.toContain('Already at the latest version');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('GitHub unavailable');
  vi.mocked(invoke).mockResolvedValue(latest);
  await act(async () => updates.check());
  expect(container.textContent).toContain('Already at the latest version');
  vi.mocked(invoke).mockResolvedValue({ ...latest, channel: 'release' });
  await act(async () => updates.setChannel('release'));
  expect(container.textContent).not.toContain('Already at the latest version');
});

it.each(['checking', 'downloading', 'staging', 'ready'] as const)(
  'does not claim the latest version when a check returns %s',
  async (phase) => {
    vi.mocked(invoke).mockResolvedValue({ ...ready, available: null, phase });
    await act(async () => root.render(<Harness />));
    await act(async () => updates.check());
    expect(container.textContent).not.toContain('Already at the latest version');
  },
);

it('confirms an in-flight background check when its completion event arrives', async () => {
  const latest = { ...ready, available: null, phase: 'idle' as const };
  vi.mocked(invoke).mockResolvedValue({ ...latest, phase: 'checking' });
  await act(async () => root.render(<Harness />));
  await act(async () => updates.check());
  expect(container.textContent).toContain('Checking for updates');
  const onUpdate = vi.mocked(listen).mock.calls.find(([name]) => name === 'river-pilot-update')![1];
  await act(async () => onUpdate({ event: 'river-pilot-update', id: 1, payload: latest }));
  expect(container.textContent).toContain(
    `Already at the latest version: ${latest.currentBuildId} (Release)`,
  );
  await act(async () =>
    onUpdate({ event: 'river-pilot-update', id: 1, payload: { ...latest, error: 'Check failed' } }),
  );
  expect(container.textContent).not.toContain('Already at the latest version');
});

it('allows another check after a failed request', async () => {
  await act(async () => root.render(<Harness />));
  vi.mocked(invoke).mockRejectedValueOnce(new Error('Update server unavailable'));
  await act(async () => updates.check());
  expect(updates.busy).toBe(false);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Update server unavailable',
  );
  await act(async () => updates.check());
  expect(updates.error).toBe('');
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'check_update'),
  ).toHaveLength(2);
});

it.each(['idle', 'checking', 'downloading', 'staging', 'ready', 'installing'] as const)(
  'dismisses on Escape while %s',
  async (phase) => {
    vi.mocked(invoke).mockResolvedValue({ ...ready, phase });
    await act(async () => root.render(<Harness />));
    await act(async () => updates.setOpen(true));
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(updates.open).toBe(false);
  },
);
