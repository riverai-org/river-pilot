import { choosePalette, palettes } from './colorTheme';
import { isLocal } from './hosts';
import { KEY_ACTIONS, label, runAction } from './keys';
import { trackCommand } from './usage';
import type { Config, KeyAction, Thread } from './types';

export type CommandGroup =
  'Thread' | 'Model' | 'Go' | 'View' | 'File' | 'Appearance' | 'App' | 'Debug';

/** One thing the window can do, as the command palette lists and runs it. */
export interface Command {
  id: string;
  title: string;
  group: CommandGroup;
  /** Its shortcut as the keyboard settings show it; empty when it has none. */
  shortcut: string;
  enabled: boolean;
  /** Runs it, and reports it where it runs (`usage.ts`). */
  run(): void;
}

/** What decides which commands can run, and the handlers only the window holds. */
export interface CommandContext {
  config: Config;
  /** The open thread. */
  thread: Thread | undefined;
  /** Two threads are side by side. */
  split: boolean;
  refreshThread(): void;
  refreshAll(): void;
  /** Opens SharePopover for the active brief, plan, or file when sharing is available. */
  shareArtifact?(): void;
  /** True only in dev builds; exposes Debug commands in the palette. */
  devDebug?: boolean;
  openNextMessageDebug?(): void;
  toggleInlineTabStatus?(): void;
}

interface Entry {
  group: CommandGroup;
  /** When it can run; always, if absent. */
  enabled?(context: CommandContext): boolean;
  /** How it runs; as its shortcut does, if absent. */
  run?(context: CommandContext): void;
}

const open = ({ thread }: CommandContext) => !!thread;
const live = ({ thread }: CommandContext) => !!thread && thread.placement !== 'retired';
const settled = ({ thread }: CommandContext) =>
  !!thread && thread.status !== 'running' && thread.status !== 'waiting';
const split = (context: CommandContext) => context.split;

/**
 * Every shortcut action: a command, or why it is not one. An action added to
 * `keybindings.json` does not compile until it is placed here.
 */
const ACTIONS: Record<KeyAction, Entry | { omit: string }> = {
  new_thread: { group: 'Thread' },
  new_thread_dialog: { group: 'Thread' },
  new_debug_thread: { group: 'Thread' },
  command_palette: { omit: 'It is the palette.' },
  open_search: { group: 'Go' },
  import_sessions: { group: 'Thread' },
  open_chief: { group: 'Go' },
  find_in_chat: { group: 'Thread', enabled: open },
  select_thread: { omit: 'It takes a number; the palette lists the threads.' },
  go_to_tab: { omit: 'It takes a number; the tab strip lists the tabs.' },
  previous_tab: { group: 'Go', enabled: open },
  next_tab: { group: 'Go', enabled: open },
  search_tabs: { group: 'Go' },
  move_thread_up: { group: 'Thread', enabled: live },
  move_thread_down: { group: 'Thread', enabled: live },
  toggle_unread: { group: 'Thread', enabled: open },
  navigate_back: { group: 'Go' },
  navigate_forward: { group: 'Go' },
  model_palette: { group: 'Model', enabled: open },
  cycle_effort: { group: 'Model', enabled: settled },
  cycle_context: { group: 'Model', enabled: settled },
  cycle_favorite_model: { group: 'Model', enabled: settled },
  cycle_host: { group: 'Thread', enabled: open },
  focus_composer: { group: 'Thread', enabled: open },
  quote_selection: { omit: 'It quotes the selected text, and opening the palette drops it.' },
  stop: { group: 'Thread', enabled: open },
  // As its key: App asks to stop all, and counts it, where it is not asking already.
  stop_all: { group: 'Thread' },
  toggle_sidebar: { group: 'View' },
  toggle_record: { group: 'View' },
  toggle_mirror: { group: 'View' },
  toggle_split: { group: 'View', enabled: live },
  focus_left_pane: { group: 'View', enabled: split },
  focus_right_pane: { group: 'View', enabled: split },
  close_pane: { group: 'View', enabled: split },
  swap_panes: { group: 'View', enabled: split },
  zoom_in: { group: 'View' },
  zoom_out: { group: 'View' },
  zoom_reset: { group: 'View' },
  open_work_log: { group: 'Go' },
  open_instructions: { group: 'Go' },
  open_plans: { group: 'Go' },
  open_briefs: { group: 'Go' },
  open_needs: { group: 'Go' },
  open_prs: { group: 'Go' },
  open_daily: { group: 'Go', enabled: ({ config }) => !!config.daily },
  open_analytics: { group: 'Go' },
  open_simulator: { group: 'Go' },
  open_memory: { group: 'Go', enabled: ({ config }) => config.memory !== undefined },
  open_scratchpad: { group: 'Go' },
  // The native picker browses this Mac only.
  open_file: { group: 'File', enabled: ({ thread }) => !!thread && isLocal(thread) },
  quick_open: { group: 'File', enabled: open },
  save: { group: 'File', enabled: open },
  close_tab: { group: 'File', enabled: open },
  close_other_tabs: { group: 'File', enabled: open },
  // As its key: App opens Settings, and counts it, where it is not open already.
  settings: { group: 'App' },
  refresh_thread: { group: 'App', run: (context) => context.refreshThread() },
  refresh_all: { group: 'App', run: (context) => context.refreshAll() },
  send: { omit: 'A key of the message box.' },
  newline: { omit: 'A key of the message box.' },
  send_after_turn: { omit: 'A key of the message box.' },
  build_plan: { omit: 'A key of the plan editor.' },
  daily_toggle: { omit: 'A key of the Daily outline.' },
  daily_indent: { omit: 'A key of the Daily outline.' },
  daily_outdent: { omit: 'A key of the Daily outline.' },
};

const MODE_KEY = 'river-pilot-theme';
const MODES = [
  ['light', 'Use light mode'],
  ['dark', 'Use dark mode'],
  [null, 'Match the system’s light or dark mode'],
] as const;

/**
 * The theme controls keep their own state and re-read storage when another
 * window changes it. A choice made here reaches them the same way.
 */
function announceAppearance() {
  window.dispatchEvent(new StorageEvent('storage'));
}

/** Every command, in menu order. A command that cannot run now is listed, not enabled. */
export function buildCommands(context: CommandContext): Command[] {
  const actions = KEY_ACTIONS.flatMap(([id, meta]): Command[] => {
    const entry = ACTIONS[id];
    if ('omit' in entry) return [];
    const { run } = entry;
    return [
      {
        id,
        title: meta.label,
        group: entry.group,
        shortcut: label(context.config, id),
        enabled: entry.enabled?.(context) ?? true,
        // One the window runs as its shortcut is reported by the handler
        // that runs it, as started from the palette; one run here is
        // reported here.
        run: run
          ? () => {
              trackCommand(id, 'menu');
              run(context);
            }
          : () => void runAction(id),
      },
    ];
  });
  const themes = palettes.map(({ id, name }): Command => ({
    id: `theme:${id}`,
    title: `Theme: ${name}`,
    group: 'Appearance',
    shortcut: '',
    enabled: true,
    run: () => {
      // Which theme is never sent: only that one was chosen.
      choosePalette(id);
      announceAppearance();
    },
  }));
  const modes = MODES.map(([mode, title]): Command => ({
    id: `mode:${mode ?? 'system'}`,
    title,
    group: 'Appearance',
    shortcut: '',
    enabled: true,
    run: () => {
      // No saved mode means the system's, as the mode switch has it.
      if (mode === null) localStorage.removeItem(MODE_KEY);
      else localStorage.setItem(MODE_KEY, mode);
      announceAppearance();
    },
  }));
  const debugCommands: Command[] = context.devDebug
    ? [
        {
          id: 'debug:next-message',
          title: 'Debug: Next-Message Suggestions…',
          group: 'Debug',
          shortcut: '',
          enabled: true,
          run: () => context.openNextMessageDebug?.(),
        },
        {
          id: 'debug:inline-tab-status',
          title: 'Debug: Toggle Inline Tab Status',
          group: 'Debug',
          shortcut: '',
          enabled: true,
          run: () => context.toggleInlineTabStatus?.(),
        },
      ]
    : [];
  if (context.shareArtifact) {
    actions.push({
      id: 'share_artifact',
      title: 'Share',
      group: 'File',
      shortcut: '',
      enabled: true,
      run: context.shareArtifact,
    });
  }
  return [...actions, ...themes, ...modes, ...debugCommands];
}

/**
 * The commands that fit the window as it is, most pressing first: stop what
 * runs, see what waits on you, then the next likely step.
 */
export function suggestedCommands(
  commands: Command[],
  state: { thread: Thread | undefined; needs: number },
): Command[] {
  const { thread, needs } = state;
  const ids = [
    ...(thread?.status === 'running' ? ['stop'] : []),
    ...(needs > 0 ? ['open_needs'] : []),
    ...(thread ? ['model_palette', 'find_in_chat', 'quick_open'] : []),
    'new_thread',
  ];
  return ids
    .flatMap((id) => commands.filter((command) => command.id === id && command.enabled))
    .slice(0, 4);
}
