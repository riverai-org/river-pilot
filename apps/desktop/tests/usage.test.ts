// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { beforeEach, expect, it, vi } from 'vitest';
import { buildCommands } from '../src/commands';
import { DESTINATIONS } from '../src/destinations';
import type { Location } from '../src/navigation';
import { SETTINGS_PAGES } from '../src/Settings';
import { defaultConfig } from '../src/types';
import {
  PALETTE_KINDS,
  REPORTED_COMMANDS,
  VIAS,
  SETUP_STEPS,
  SETUP_ENDS,
  CONNECT_CHOICES,
  PROVIDER_KINDS,
  OPENED_FROM,
  openCounted,
  ranVia,
  track,
  trackCommand,
  trackForeground,
  trackViews,
} from '../src/usage';
import allowlist from '../src/usageAllowlist.json';
import { WORKSPACE_TAB_KINDS } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

const sent = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'usage_track')
    .map(([, args]) => (args as { event: unknown }).event);

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke).mockResolvedValue(undefined);
});

const sorted = (values: readonly string[]) => [...values].sort();

// The host reads each event into a type that holds only these words
// (`usage.rs`, which writes the file); the window's own lists must be the same.
it('names exactly the pages, commands and kinds the allowlist holds', () => {
  const [main, workspace, settings] = allowlist.view_opened;
  expect(main.pane).toEqual(['main']);
  expect(sorted(main.view)).toEqual(sorted(DESTINATIONS.map(({ id }) => id)));
  expect(workspace.pane).toEqual(['workspace']);
  expect(sorted(workspace.view)).toEqual(sorted(WORKSPACE_TAB_KINDS));
  expect(settings.pane).toEqual(['settings']);
  expect(sorted(settings.view)).toEqual(sorted(SETTINGS_PAGES));
  expect(sorted(allowlist.command_run[0].command)).toEqual(sorted(REPORTED_COMMANDS));
  expect(sorted(allowlist.command_run[0].via)).toEqual(sorted(VIAS));
  expect(sorted(allowlist.palette_picked[0].kind)).toEqual(sorted(PALETTE_KINDS));
  expect(sorted(allowlist.setup_step_shown[0].step)).toEqual(sorted(SETUP_STEPS));
  expect(sorted(allowlist.setup_finished[0].how)).toEqual(sorted(SETUP_ENDS));
  expect(sorted(allowlist.setup_connect_chosen[0].choice)).toEqual(sorted(CONNECT_CHOICES));
  expect(sorted(allowlist.provider_added[0].kind)).toEqual(sorted(PROVIDER_KINDS));
  expect(sorted(allowlist.thread_opened_from[0].from)).toEqual(sorted(OPENED_FROM));
});

it('reports a command that opens a place only where it opened it, and how it was asked', () => {
  const key = new KeyboardEvent('keydown', { key: 'p', cancelable: true });
  const open = vi.fn();
  // Showing already: the key is still taken, nothing opens, nothing is reported.
  expect(openCounted('open_prs', key, true, open)).toBe(false);
  expect(key.defaultPrevented).toBe(true);
  expect(openCounted('open_prs', 'menu', true, open)).toBe(false);
  // An opener that turns it down opened nothing.
  expect(openCounted('open_prs', 'menu', false, () => false)).toBe(false);
  expect(open).not.toHaveBeenCalled();
  expect(sent()).toEqual([]);

  expect(openCounted('open_prs', key, false, open)).toBe(true);
  expect(openCounted('settings', 'menu', false, open)).toBe(true);
  expect(open).toHaveBeenCalledTimes(2);
  expect(sent()).toEqual([
    { event: 'command_run', command: 'open_prs', via: 'key' },
    { event: 'command_run', command: 'settings', via: 'menu' },
  ]);
  expect(ranVia(key)).toBe('key');
  expect(ranVia('menu')).toBe('menu');
});

// Refresh runs from the palette by its own callback, past the key handler.
it('reports a command the palette runs itself', () => {
  const context = {
    config: defaultConfig,
    refreshThread: vi.fn(),
    refreshAll: vi.fn(),
  } as unknown as Parameters<typeof buildCommands>[0];
  const commands = buildCommands(context);
  commands.find(({ id }) => id === 'refresh_thread')!.run();
  commands.find(({ id }) => id === 'refresh_all')!.run();
  expect(context.refreshThread).toHaveBeenCalledOnce();
  expect(context.refreshAll).toHaveBeenCalledOnce();
  expect(sent()).toEqual([
    { event: 'command_run', command: 'refresh_thread', via: 'menu' },
    { event: 'command_run', command: 'refresh_all', via: 'menu' },
  ]);
});

it('reports a command of the app or a menu, and never a typing one', () => {
  trackCommand('new_thread', 'key');
  trackCommand('settings', 'menu');
  trackCommand('send', 'key');
  trackCommand('newline', 'key');
  trackCommand('daily_indent', 'key');
  expect(sent()).toEqual([
    { event: 'command_run', command: 'new_thread', via: 'key' },
    { event: 'command_run', command: 'settings', via: 'menu' },
  ]);
});

it('reports the page and the kind of tab moved to, never the thread or the file', () => {
  let location: Location = { thread: 'thread-1' };
  const listeners = new Set<() => void>();
  const navigation = {
    getState: () => ({ current: { location } }),
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
  const go = (next: Location) => {
    location = next;
    listeners.forEach((listener) => listener());
  };
  const stop = trackViews(navigation);
  go({ destination: 'overview' });
  go({ destination: 'overview' });
  go({ thread: 'thread-2', document: { kind: 'file', path: '/Users/me/secret.txt' } as never });
  go({ thread: 'thread-2', document: { kind: 'file', path: '/Users/me/other.txt' } as never });
  go({ thread: 'thread-3', document: { kind: 'plans' } as never });
  stop();
  go({ destination: 'history' });
  expect(sent()).toEqual([
    { event: 'view_opened', pane: 'main', view: 'overview' },
    { event: 'view_opened', pane: 'workspace', view: 'file' },
    { event: 'view_opened', pane: 'workspace', view: 'plans' },
  ]);
  expect(JSON.stringify(sent())).not.toMatch(/thread-|secret|Users/);
});

it('reports the window coming back only after a minute behind another app', () => {
  vi.useFakeTimers();
  try {
    const stop = trackForeground(window);
    window.dispatchEvent(new Event('focus'));
    window.dispatchEvent(new Event('blur'));
    vi.advanceTimersByTime(5_000);
    window.dispatchEvent(new Event('focus'));
    expect(sent()).toEqual([]);
    window.dispatchEvent(new Event('blur'));
    vi.advanceTimersByTime(61_000);
    window.dispatchEvent(new Event('focus'));
    expect(sent()).toEqual([{ event: 'app_foregrounded' }]);
    stop();
    window.dispatchEvent(new Event('blur'));
    vi.advanceTimersByTime(61_000);
    window.dispatchEvent(new Event('focus'));
    expect(sent()).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

it('never throws or waits when the host refuses an event', async () => {
  const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
  vi.mocked(invoke).mockRejectedValue(new Error('refused'));
  expect(() => track({ event: 'app_foregrounded' })).not.toThrow();
  await Promise.resolve();
  await Promise.resolve();
  expect(debug).toHaveBeenCalled();
  debug.mockRestore();
});
