import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { PrivacySettings } from '../src/PrivacySettings';
import { UpdateDialog, type Updates } from '../src/UpdateControls';
import { installReviewedUpdate, stagedKey, type UpdateStatus } from '../src/updateInstall';

function makeUpdates(status: UpdateStatus): Updates {
  return {
    status,
    phase: status.phase,
    progress: null,
    busy: false,
    changingChannel: false,
    checking: false,
    checked: false,
    setChannel: vi.fn(),
    error: '',
    open: true,
    setOpen: vi.fn(),
    dismiss: vi.fn(),
    saving: false,
    check: vi.fn(),
    install: vi.fn(),
    checksEnded: 0,
    failure: { shown: null, dismiss: vi.fn() },
    goingBack: null,
    goBack: vi.fn(),
    cancelGoBack: vi.fn(),
    restart: {
      sequence: null,
      failure: null,
      start: vi.fn(),
      cancel: vi.fn(),
      clearFailure: vi.fn(),
    },
  };
}

describe('renamed side-by-side instance UI', () => {
  const renamedStatus: UpdateStatus = {
    currentBuildId: '261202-deadbeef',
    development: false,
    instanceName: 'River Pilot Test',
    renamedInstance: true,
    installedChannel: 'release',
    channel: 'release',
    available: { buildId: '261202-abcdef01', notes: null, channel: 'release' },
    phase: 'ready',
    received: 0,
    total: null,
    error: null,
  };

  it('disables updates and names the renamed instance in UpdateDialog', () => {
    const html = renderToStaticMarkup(<UpdateDialog updates={makeUpdates(renamedStatus)} />);
    expect(html).toContain('River Pilot Test updates');
    expect(html).toContain('Updates are disabled on this renamed side-by-side instance');
    expect(html).toContain('won’t overwrite the main River Pilot installation');
    expect(html).toMatch(/<select[^>]*disabled=""/);
    expect(html).not.toContain('Check for updates');
    expect(html).not.toContain('>Restart<');
    expect(html).not.toContain('Ready to restart.');
  });

  it('refuses installing updates and suppresses stagedKey on renamed instances', async () => {
    expect(stagedKey(renamedStatus)).toBeNull();
    const flush = vi.fn();
    const install = vi.fn();
    await expect(installReviewedUpdate(renamedStatus, { flush, install })).rejects.toThrow(
      'renamed side-by-side instances',
    );
    expect(flush).not.toHaveBeenCalled();
    expect(install).not.toHaveBeenCalled();
  });

  it('explains disabled updates in PrivacySettings', () => {
    const html = renderToStaticMarkup(
      <PrivacySettings
        updates={{ automatic: true }}
        selfUpdating={false}
        renamedInstance="River Pilot Test"
        configPath="/home/ada/.local/share/river-pilot-instances/river-pilot-test-12345678/config/config.toml"
        archiveDirectory=""
        check={() => null}
        go={vi.fn()}
      />,
    );
    expect(html).toContain('Updates are disabled on the renamed side-by-side instance');
    expect(html).toContain('River Pilot Test');
    expect(html).not.toContain('Check for updates automatically');
  });

  it('offers a renamed copy that updates itself its update, under its name', () => {
    const updating: UpdateStatus = { ...renamedStatus, renamedInstance: undefined };
    const html = renderToStaticMarkup(<UpdateDialog updates={makeUpdates(updating)} />);
    expect(html).toContain('River Pilot Test 261202-abcdef01');
    expect(html).toContain('>Restart<');
    expect(html).not.toContain('Updates are disabled');
    expect(stagedKey(updating)).toBe('release 261202-abcdef01');
  });

  it('leaves the default UpdateDialog unchanged when not renamed', () => {
    const defaultStatus: UpdateStatus = {
      currentBuildId: '261202-deadbeef',
      development: false,
      installedChannel: 'release',
      channel: 'release',
      available: null,
      phase: 'idle',
      received: 0,
      total: null,
      error: null,
    };
    const html = renderToStaticMarkup(<UpdateDialog updates={makeUpdates(defaultStatus)} />);
    expect(html).toContain('River Pilot updates');
    expect(html).toContain('Check for updates');
    expect(html).not.toContain('renamed side-by-side');
  });
});
