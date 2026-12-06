// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { buildCommands, suggestedCommands, type CommandContext } from '../src/commands';
import { KEY_ACTIONS, chordLabel, pressed, resolve } from '../src/keys';
import { defaultConfig, type KeyAction, type Thread } from '../src/types';

const thread = (overrides: Partial<Thread> = {}) =>
  ({
    id: 't1',
    title: 'Fix rounding',
    status: 'idle',
    placement: 'active',
    ...overrides,
  }) as Thread;

function context(overrides: Partial<CommandContext> = {}): CommandContext {
  return {
    config: defaultConfig,
    thread: thread(),
    split: false,
    refreshThread: vi.fn(),
    refreshAll: vi.fn(),
    ...overrides,
  };
}

const command = (id: string, from = context()) =>
  buildCommands(from).find((each) => each.id === id)!;

beforeEach(() => vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel'));
afterEach(() => vi.restoreAllMocks());

it('names each command and its shortcut as the keyboard settings do', () => {
  const commands = buildCommands(context());
  const actions = new Map(KEY_ACTIONS);
  const fromActions = commands.filter((each) => actions.has(each.id as KeyAction));
  expect(fromActions.length).toBeGreaterThan(40);
  for (const each of fromActions) {
    const meta = actions.get(each.id as KeyAction)!;
    expect(each.title).toBe(meta.label);
    expect(each.shortcut).toBe(chordLabel(meta.keys[0] ?? ''));
  }
  expect(new Set(commands.map((each) => each.id)).size).toBe(commands.length);
});

it('shows a shortcut the user rebound, and none for one they cleared', () => {
  const config = {
    ...defaultConfig,
    keybindings: { bindings: { new_thread: ['mod+alt+t'], toggle_sidebar: [] }, errors: [] },
  };
  expect(command('new_thread', context({ config })).shortcut).toBe('⌘⌥T');
  expect(command('toggle_sidebar', context({ config })).shortcut).toBe('');
});

it('leaves out the keys of text boxes and the palette itself', () => {
  const commands = buildCommands(context());
  const ids = commands.map((each) => each.id);
  for (const id of [
    'send',
    'newline',
    'daily_indent',
    'select_thread',
    'go_to_tab',
    'command_palette',
  ])
    expect(ids).not.toContain(id);
  const openBriefs = commands.find((each) => each.id === 'open_briefs');
  expect(openBriefs).toMatchObject({ title: 'Open Briefs', group: 'Go', enabled: true });
});

it('enables a command only when the window can run it', () => {
  const none = context({ thread: undefined });
  expect(command('new_thread', none).enabled).toBe(true);
  expect(command('model_palette', none).enabled).toBe(false);
  expect(command('quick_open', none).enabled).toBe(false);
  expect(command('model_palette').enabled).toBe(true);
  expect(command('swap_panes').enabled).toBe(false);
  expect(command('swap_panes', context({ split: true })).enabled).toBe(true);
  const running = context({ thread: thread({ status: 'running' }) });
  expect(command('cycle_effort', running).enabled).toBe(false);
  expect(
    command('toggle_split', context({ thread: thread({ placement: 'retired' }) })).enabled,
  ).toBe(false);
});

it('runs an action through the shortcut listeners, bound or not', () => {
  const seen: unknown[] = [];
  const listener = (event: KeyboardEvent) => {
    seen.push(resolve(defaultConfig, event), pressed(defaultConfig, 'save', event));
    event.preventDefault();
  };
  window.addEventListener('keydown', listener);
  try {
    // Open Plans has no default chord.
    command('open_plans').run();
    command('save').run();
    // Settings runs as its key too, where the window opens it and counts it
    // only where it is not open already (`openPlace`).
    command('settings').run();
  } finally {
    window.removeEventListener('keydown', listener);
  }
  expect(seen).toEqual([
    { action: 'open_plans', n: 0 },
    false,
    { action: 'save', n: 0 },
    true,
    { action: 'settings', n: 0 },
    false,
  ]);
});

it('calls the window for what only it can do', () => {
  const from = context();
  command('refresh_all', from).run();
  expect(from.refreshAll).toHaveBeenCalledOnce();
});

it('switches theme and mode, and tells the controls that show them', () => {
  const heard = vi.fn();
  window.addEventListener('storage', heard);
  try {
    command('theme:sakura').run();
    expect(localStorage.getItem('river-pilot-palette')).toBe('sakura');
    expect(document.documentElement.dataset.palette).toBe('sakura');
    command('mode:light').run();
    expect(localStorage.getItem('river-pilot-theme')).toBe('light');
    command('mode:system').run();
    expect(localStorage.getItem('river-pilot-theme')).toBeNull();
    expect(heard).toHaveBeenCalledTimes(3);
  } finally {
    window.removeEventListener('storage', heard);
    localStorage.clear();
    delete document.documentElement.dataset.palette;
  }
});

it('suggests what fits the state: stop a running thread, see what waits, else start', () => {
  const ids = (state: { thread: Thread | undefined; needs: number }) =>
    suggestedCommands(buildCommands(context({ thread: state.thread })), state).map(
      (each) => each.id,
    );
  expect(ids({ thread: undefined, needs: 0 })).toEqual(['new_thread']);
  expect(ids({ thread: thread({ status: 'running' }), needs: 2 })).toEqual([
    'stop',
    'open_needs',
    'model_palette',
    'find_in_chat',
  ]);
  expect(ids({ thread: thread(), needs: 0 })).toEqual([
    'model_palette',
    'find_in_chat',
    'quick_open',
    'new_thread',
  ]);
});
