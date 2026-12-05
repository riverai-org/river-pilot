// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushDrafts } from '../src/composerDrafts';
import { UpdateDialog, useUpdates } from '../src/UpdateControls';
import type { UpdateStatus } from '../src/updateInstall';

vi.mock('../src/composerDrafts', () => ({ flushDrafts: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

const INSTALLED = '261125-eb355e68';
const OLDER = '261120-5afec96b';

/** A user on a main build, with the release channel selected. */
const onMain: UpdateStatus = {
  currentBuildId: INSTALLED,
  installedChannel: 'main',
  channel: 'main',
  development: false,
  available: null,
  behind: null,
  phase: 'idle',
  received: 0,
  total: null,
  error: null,
};
const switched: UpdateStatus = { ...onMain, channel: 'release' };
/** A check found the release channel's build older than this one. */
const behind: UpdateStatus = { ...switched, behind: { buildId: OLDER } };
/** The go-back the user confirmed, staged. */
const goingBack: UpdateStatus = {
  ...switched,
  available: { buildId: OLDER, channel: 'release', notes: null, back: true },
  phase: 'ready',
};

let root: Root;
let container: HTMLDivElement;
let updates: ReturnType<typeof useUpdates>;

function Harness() {
  updates = useUpdates();
  return <UpdateDialog updates={updates} />;
}

const commands = () =>
  vi.mocked(invoke).mock.calls.filter(([command]) => command !== 'release_restart');

const button = (name: string) =>
  [...container.querySelectorAll('button')].find((button) => button.textContent === name);

async function click(name: string) {
  const target = button(name);
  expect(target, `${name} in ${container.textContent}`).toBeDefined();
  await act(async () => target!.click());
}

/** The host answers each command with the status it settles on. */
function host(answers: Record<string, UpdateStatus>) {
  vi.mocked(invoke).mockImplementation(async (command) => answers[command] ?? null);
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  root = createRoot(container);
  vi.mocked(flushDrafts).mockReset().mockResolvedValue(undefined);
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockClear();
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

it('says the channel is behind after a switch and a check, and offers to go back', async () => {
  host({ update_status: onMain, set_update_channel: switched, check_update: behind });
  await act(async () => root.render(<Harness />));
  await act(async () => updates.setChannel('release'));
  expect(container.textContent).toContain('Check for updates on the selected channel.');
  expect(button(`Go back to ${OLDER}…`)).toBeUndefined();
  await click('Check for updates');
  expect(container.textContent).toContain(
    `The Release channel's newest build, ${OLDER}, is older than this one. River Pilot stays on ${INSTALLED} and updates once the channel has a newer build.`,
  );
  expect(container.textContent).not.toContain('Already at the latest version');
  expect(button(`Go back to ${OLDER}…`)).toBeDefined();
  expect(commands().map(([command]) => command)).toEqual([
    'update_status',
    'set_update_channel',
    'check_update',
  ]);
});

it('goes back only once the user confirms, and then only on Restart', async () => {
  host({ update_status: behind, go_back_update: goingBack });
  await act(async () => root.render(<Harness />));
  await click(`Go back to ${OLDER}…`);
  expect(container.querySelector('.update-back-confirm')?.textContent).toBe(
    `This goes back to ${OLDER}, an older build than the ${INSTALLED} you run. River Pilot downloads it now and switches to it only when you choose Restart.`,
  );
  expect(commands().map(([command]) => command)).toEqual(['update_status']);

  // Cancel goes back to the offer, and asks the host nothing.
  await click('Cancel');
  expect(container.textContent).toContain(`is older than this one`);
  expect(commands().map(([command]) => command)).toEqual(['update_status']);

  await click(`Go back to ${OLDER}…`);
  await click(`Go back to ${OLDER}`);
  expect(commands()).toEqual([['update_status'], ['go_back_update', { buildId: OLDER }]]);
  expect(container.querySelector('h2')?.textContent).toBe(`River Pilot ${OLDER}`);
  expect(container.textContent).toContain(
    'River Pilot goes back to this older build when you choose Restart',
  );
  expect(container.textContent).toContain('Ready to restart.');
  // Staged, not installed: nothing restarts without the click.
  expect(commands().some(([command]) => command === 'install_update')).toBe(false);
  expect(button('Restart')).toBeDefined();
  expect(button('Stay on this build')).toBeDefined();
  expect(button('Check for updates')).toBeUndefined();
});

it('stays on this build when the user cancels the go-back', async () => {
  host({ update_status: goingBack, cancel_go_back: behind });
  await act(async () => root.render(<Harness />));
  await click('Stay on this build');
  expect(commands()).toEqual([['update_status'], ['cancel_go_back']]);
  expect(button('Restart')).toBeUndefined();
  expect(container.textContent).toContain(`is older than this one`);
});

it('says why the host refused to go back, and keeps the offer', async () => {
  host({ update_status: behind });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'go_back_update')
      throw 'The release channel now publishes River Pilot 261121-1234abcd, not 261120-5afec96b; check for updates again';
    return behind;
  });
  await act(async () => root.render(<Harness />));
  await click(`Go back to ${OLDER}…`);
  await click(`Go back to ${OLDER}`);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'now publishes River Pilot 261121-1234abcd',
  );
  expect(button('Retry')).toBeDefined();
});

it('offers no go-back while the dialog is busy or once a build is staged', async () => {
  host({
    update_status: { ...behind, available: { buildId: '261126-963df909', notes: null } },
  });
  await act(async () => root.render(<Harness />));
  expect(button(`Go back to ${OLDER}…`)).toBeUndefined();
});
