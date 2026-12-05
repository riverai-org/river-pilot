import { afterEach, describe, expect, it, vi } from 'vitest';
import { installReviewedUpdate, type UpdateStatus } from '../src/updateInstall';

afterEach(() => vi.useRealTimers());

const ready: UpdateStatus = {
  currentBuildId: '260929-deadbeef',
  development: false,
  available: { buildId: '260929-abcdef01', notes: null },
  phase: 'ready',
  received: 100,
  total: 100,
  error: null,
};

describe('prepared updates', () => {
  it('only saves drafts and installs the reviewed build when Restart is clicked', async () => {
    const calls: string[] = [];
    await installReviewedUpdate(ready, {
      flush: async () => {
        calls.push('flush');
      },
      install: async (build) => {
        calls.push(`install ${build}`);
      },
    });
    expect(calls).toEqual(['flush', 'install 260929-abcdef01']);
  });

  it.each(['release', 'main'] as const)('installs the reviewed %s channel', async (channel) => {
    const install = vi.fn();
    await installReviewedUpdate(
      { ...ready, channel, available: { ...ready.available!, channel } },
      { flush: vi.fn(), install },
    );
    expect(install).toHaveBeenCalledWith(ready.available!.buildId, channel);
  });

  it('defaults older release candidates to the release channel', async () => {
    const install = vi.fn();
    await installReviewedUpdate(ready, { flush: vi.fn(), install });
    expect(install).toHaveBeenCalledWith(ready.available!.buildId, 'release');
  });

  it.each([
    { ...ready, clientOnly: true },
    { ...ready, development: true },
    { ...ready, installedChannel: 'dev' as const },
    { ...ready, channel: 'main' as const },
  ])('rejects unmanaged windows and stale channel candidates before saving', async (status) => {
    const flush = vi.fn();
    const install = vi.fn();
    await expect(installReviewedUpdate(status, { flush, install })).rejects.toThrow();
    expect(flush).not.toHaveBeenCalled();
    expect(install).not.toHaveBeenCalled();
  });

  it('keeps the reviewed identity while pending drafts flush', async () => {
    const status: UpdateStatus = { ...ready, available: { ...ready.available! } };
    const install = vi.fn();
    await installReviewedUpdate(status, {
      flush: async () => {
        status.available = { buildId: 'another-build', channel: 'main', notes: null };
        status.channel = 'main';
      },
      install,
    });
    expect(install).toHaveBeenCalledWith(ready.available!.buildId, 'release');
  });

  it('does not install when saving drafts fails', async () => {
    const install = vi.fn();
    await expect(
      installReviewedUpdate(ready, {
        flush: async () => {
          throw new Error('Draft storage failed');
        },
        install,
      }),
    ).rejects.toThrow('Draft storage failed');
    expect(install).not.toHaveBeenCalled();
  });

  it('does not time out an installation after drafts have been saved', async () => {
    vi.useFakeTimers();
    let finishInstalling!: () => void;
    const install = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finishInstalling = resolve;
        }),
    );
    const completed = vi.fn();
    const installing = installReviewedUpdate(ready, { flush: vi.fn(), install }).then(completed);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(install).toHaveBeenCalledOnce();
    expect(completed).not.toHaveBeenCalled();
    finishInstalling();
    await installing;
    expect(completed).toHaveBeenCalledOnce();
  });

  it.each(['idle', 'checking', 'downloading', 'staging', 'installing'] as const)(
    'does not start exit work while %s',
    async (phase) => {
      const flush = vi.fn();
      const install = vi.fn();
      await expect(
        installReviewedUpdate({ ...ready, phase }, { flush, install }),
      ).rejects.toThrow();
      expect(flush).not.toHaveBeenCalled();
      expect(install).not.toHaveBeenCalled();
    },
  );

  it('propagates activation failure without treating it as a successful restart', async () => {
    await expect(
      installReviewedUpdate(ready, {
        flush: async () => {},
        install: async () => {
          throw new Error('Swap failed');
        },
      }),
    ).rejects.toThrow('Swap failed');
  });
});
