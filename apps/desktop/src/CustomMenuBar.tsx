import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ActionMenu, below, type MenuAction, type MenuPlace } from './ActionMenu';
import { isWindows, label, send } from './keys';
import type { SettingTarget } from './settingsIndex';
import type { Config, KeyAction } from './types';

/** Below this window width the inline menu labels collapse into a single compact menu button. */
export const COMPACT_MENU_BELOW = 960;

export type EditCommand = 'undo' | 'redo' | 'cut' | 'copy' | 'paste' | 'select_all';

export type TopMenuId = 'file' | 'edit' | 'view' | 'go' | 'help' | 'debug';

export interface CustomMenuBarProps {
  config: Config;
  hasThread: boolean;
  canOpenFile: boolean;
  canSplit: boolean;
  inSplit: boolean;
  canNavigateBack: boolean;
  canNavigateForward: boolean;
  devDebug: boolean;
  newThread(): void;
  newThreadDialog(): void;
  importSessions(): void;
  stopAll(): void;
  resumeAll(): void;
  openSettings(target: SettingTarget): void;
  quit(): void;
  refreshThread(): void;
  refreshAll(): void;
  openAllWork(): void;
  checkUpdates(): void;
  openNextMessageDebug(): void;
  toggleInlineTabStatus(): void;
  fail(error: unknown): void;
}

interface MenuDefinition {
  id: TopMenuId;
  label: string;
  actions: MenuAction[];
}

interface OpenMenu {
  id: TopMenuId | 'root';
  place: MenuPlace;
  compact: boolean;
}

function subscribeWindowResize(changed: () => void) {
  window.addEventListener('resize', changed);
  return () => window.removeEventListener('resize', changed);
}

function useCompactMenu(): boolean {
  return useSyncExternalStore(
    subscribeWindowResize,
    () => window.innerWidth < COMPACT_MENU_BELOW,
    () => false,
  );
}

/**
 * In-header application menu bar for Linux and Windows (aligned with Linux/Windows
 * menu conventions). Renders inline beside the navigation buttons on wide windows
 * and collapses into a single compact menu button on narrower windows so the
 * centered thread title stays readable.
 */
export const CustomMenuBar = memo(function CustomMenuBar({
  config,
  hasThread,
  canOpenFile,
  canSplit,
  inSplit,
  canNavigateBack,
  canNavigateForward,
  devDebug,
  newThread,
  newThreadDialog,
  importSessions,
  stopAll,
  resumeAll,
  openSettings,
  quit,
  refreshThread,
  refreshAll,
  openAllWork,
  checkUpdates,
  openNextMessageDebug,
  toggleInlineTabStatus,
  fail,
}: CustomMenuBarProps) {
  const compact = useCompactMenu();
  const barRef = useRef<HTMLDivElement>(null);
  const triggerRefs = useRef<Partial<Record<TopMenuId, HTMLButtonElement | null>>>({});
  const [openState, setOpenState] = useState<OpenMenu | null>(null);

  // Clear any open menu when crossing between inline and compact modes so resizing
  // wide -> narrow -> wide never reopens a menu at stale coordinates.
  useEffect(() => {
    if (!openState) return;
    const onResize = () => {
      if (window.innerWidth < COMPACT_MENU_BELOW !== openState.compact) {
        setOpenState(null);
      }
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [openState]);

  const open = openState && openState.compact === compact ? openState : null;

  const runEdit = useCallback(
    (command: EditCommand) => {
      void invoke('execute_edit_command', { command }).catch(fail);
    },
    [fail],
  );

  const reloadWindow = useCallback(() => {
    void invoke('reload_window').catch(fail);
  }, [fail]);

  const redoShortcut = isWindows() ? 'Ctrl+Y' : 'Ctrl+Shift+Z';

  const menus = useMemo<MenuDefinition[]>(() => {
    const key = (action: KeyAction) => label(config, action) || undefined;
    const list: MenuDefinition[] = [
      {
        id: 'file',
        label: 'File',
        actions: [
          { label: 'New Thread', shortcut: key('new_thread'), run: newThread },
          {
            label: 'New Thread with Options…',
            shortcut: key('new_thread_dialog'),
            run: newThreadDialog,
          },
          {
            label: 'Import Sessions…',
            shortcut: key('import_sessions'),
            run: importSessions,
          },
          {
            label: 'Open File…',
            shortcut: key('open_file'),
            separator: true,
            unavailable: canOpenFile ? undefined : 'Select a thread on this machine to open a file',
            run: () => send('open_file'),
          },
          {
            label: 'Quick Open…',
            shortcut: key('quick_open'),
            unavailable: hasThread ? undefined : 'Select a thread first',
            run: () => send('quick_open'),
          },
          {
            label: 'Save',
            shortcut: key('save'),
            separator: true,
            unavailable: hasThread ? undefined : 'Select a thread first',
            run: () => send('save'),
          },
          {
            label: 'Close Tab',
            shortcut: key('close_tab'),
            unavailable: hasThread ? undefined : 'Select a thread first',
            run: () => send('close_tab'),
          },
          {
            label: 'Close Other Tabs',
            shortcut: key('close_other_tabs'),
            unavailable: hasThread ? undefined : 'Select a thread first',
            run: () => send('close_other_tabs'),
          },
          {
            label: 'Stop All Threads…',
            shortcut: key('stop_all'),
            separator: true,
            run: stopAll,
          },
          {
            label: 'Resume Stopped Threads',
            run: resumeAll,
          },
          {
            label: 'Settings…',
            shortcut: key('settings'),
            separator: true,
            run: () => openSettings({ page: 'general' }),
          },
          {
            label: 'Quit',
            shortcut: 'Ctrl+Q',
            separator: true,
            run: quit,
          },
        ],
      },
      {
        id: 'edit',
        label: 'Edit',
        actions: [
          { label: 'Undo', shortcut: 'Ctrl+Z', run: () => runEdit('undo') },
          { label: 'Redo', shortcut: redoShortcut, run: () => runEdit('redo') },
          { label: 'Cut', shortcut: 'Ctrl+X', separator: true, run: () => runEdit('cut') },
          { label: 'Copy', shortcut: 'Ctrl+C', run: () => runEdit('copy') },
          { label: 'Paste', shortcut: 'Ctrl+V', run: () => runEdit('paste') },
          {
            label: 'Select All',
            shortcut: 'Ctrl+A',
            separator: true,
            run: () => runEdit('select_all'),
          },
        ],
      },
      {
        id: 'view',
        label: 'View',
        actions: [
          {
            label: 'Toggle Thread List',
            shortcut: key('toggle_sidebar'),
            run: () => send('toggle_sidebar'),
          },
          {
            label: 'Toggle Record Pane',
            shortcut: key('toggle_record'),
            run: () => send('toggle_record'),
          },
          {
            label: 'Mirror Layout',
            shortcut: key('toggle_mirror'),
            run: () => send('toggle_mirror'),
          },
          {
            label: 'Split View',
            shortcut: key('toggle_split'),
            separator: true,
            unavailable: canSplit ? undefined : 'Select an active thread to split view',
            run: () => send('toggle_split'),
          },
          {
            label: 'Focus Left Pane',
            shortcut: key('focus_left_pane'),
            unavailable: inSplit ? undefined : 'Open split view first',
            run: () => send('focus_left_pane'),
          },
          {
            label: 'Focus Right Pane',
            shortcut: key('focus_right_pane'),
            unavailable: inSplit ? undefined : 'Open split view first',
            run: () => send('focus_right_pane'),
          },
          {
            label: 'Close Focused Pane',
            shortcut: key('close_pane'),
            unavailable: inSplit ? undefined : 'Open split view first',
            run: () => send('close_pane'),
          },
          {
            label: 'Swap Sides',
            shortcut: key('swap_panes'),
            unavailable: inSplit ? undefined : 'Open split view first',
            run: () => send('swap_panes'),
          },
          {
            label: 'Zoom In',
            shortcut: key('zoom_in'),
            separator: true,
            run: () => send('zoom_in'),
          },
          { label: 'Zoom Out', shortcut: key('zoom_out'), run: () => send('zoom_out') },
          { label: 'Reset Zoom', shortcut: key('zoom_reset'), run: () => send('zoom_reset') },
          {
            label: 'Refresh Thread and Connection',
            shortcut: key('refresh_thread'),
            separator: true,
            run: refreshThread,
          },
          {
            label: 'Refresh Everything',
            shortcut: key('refresh_all'),
            run: refreshAll,
          },
          {
            label: 'Reload Window',
            run: reloadWindow,
          },
        ],
      },
      {
        id: 'go',
        label: 'Go',
        actions: [
          {
            label: 'Back',
            shortcut: key('navigate_back'),
            unavailable: canNavigateBack ? undefined : 'No previous destination',
            run: () => send('navigate_back'),
          },
          {
            label: 'Forward',
            shortcut: key('navigate_forward'),
            unavailable: canNavigateForward ? undefined : 'No next destination',
            run: () => send('navigate_forward'),
          },
          {
            label: 'Search Threads',
            shortcut: key('open_search'),
            separator: true,
            run: () => send('open_search'),
          },
          {
            label: 'Focus Composer',
            shortcut: key('focus_composer'),
            unavailable: hasThread ? undefined : 'Select a thread first',
            run: () => send('focus_composer'),
          },
          { label: 'All Work', run: openAllWork },
          {
            label: 'Status Board',
            shortcut: key('open_needs'),
            separator: true,
            run: () => send('open_needs'),
          },
          {
            label: 'Work Log',
            shortcut: key('open_work_log'),
            run: () => send('open_work_log'),
          },
          {
            label: 'Pull Requests',
            shortcut: key('open_prs'),
            run: () => send('open_prs'),
          },
          {
            label: 'Plans',
            shortcut: key('open_plans'),
            run: () => send('open_plans'),
          },
          {
            label: 'Daily',
            shortcut: key('open_daily'),
            unavailable: config.daily ? undefined : 'Daily is not enabled',
            run: () => send('open_daily'),
          },
          {
            label: 'Analytics',
            shortcut: key('open_analytics'),
            run: () => send('open_analytics'),
          },
          {
            label: 'Simulator',
            shortcut: key('open_simulator'),
            run: () => send('open_simulator'),
          },
          {
            label: 'Memory',
            shortcut: key('open_memory'),
            unavailable: config.memory !== undefined ? undefined : 'Memory is not available',
            run: () => send('open_memory'),
          },
          {
            label: 'Instructions',
            shortcut: key('open_instructions'),
            separator: true,
            run: () => send('open_instructions'),
          },
          {
            label: 'Scratchpad',
            shortcut: key('open_scratchpad'),
            run: () => send('open_scratchpad'),
          },
        ],
      },
      {
        id: 'help',
        label: 'Help',
        actions: [
          {
            label: 'Command Palette',
            shortcut: key('command_palette'),
            run: () => send('command_palette'),
          },
          {
            label: 'Check for Updates…',
            separator: true,
            run: checkUpdates,
          },
          {
            label: 'About River Pilot',
            separator: true,
            run: () => openSettings({ page: 'about' }),
          },
        ],
      },
    ];
    if (devDebug) {
      list.push({
        id: 'debug',
        label: 'Debug',
        actions: [
          { label: 'Next-Message Suggestions…', run: openNextMessageDebug },
          { label: 'Toggle Inline Tab Status', run: toggleInlineTabStatus },
        ],
      });
    }
    return list;
  }, [
    config,
    hasThread,
    canOpenFile,
    canSplit,
    inSplit,
    canNavigateBack,
    canNavigateForward,
    devDebug,
    newThread,
    newThreadDialog,
    importSessions,
    stopAll,
    resumeAll,
    openSettings,
    quit,
    runEdit,
    redoShortcut,
    refreshThread,
    refreshAll,
    reloadWindow,
    openAllWork,
    checkUpdates,
    openNextMessageDebug,
    toggleInlineTabStatus,
  ]);

  // Left/Right arrow navigation between top-level inline menus while one is open.
  useEffect(() => {
    if (compact || !open || open.id === 'root') return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const index = menus.findIndex((menu) => menu.id === open.id);
      if (index < 0) return;
      event.preventDefault();
      event.stopPropagation();
      const delta = event.key === 'ArrowRight' ? 1 : -1;
      const next = menus[(index + delta + menus.length) % menus.length];
      const button = triggerRefs.current[next.id];
      if (button) {
        setOpenState({ id: next.id, place: below(button), compact: false });
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [compact, open, menus]);

  const close = useCallback(() => setOpenState(null), []);

  const activeMenu =
    open && open.id !== 'root' ? menus.find((menu) => menu.id === open.id) : undefined;

  const compactPlace = open?.compact ? open.place : null;

  const compactRootActions = useMemo<MenuAction[]>(
    () =>
      compactPlace
        ? menus.map((menu) => ({
            label: `${menu.label} ▸`,
            run: () => setOpenState({ id: menu.id, place: compactPlace, compact: true }),
          }))
        : [],
    [menus, compactPlace],
  );

  const compactSubmenuActions = useMemo<MenuAction[]>(() => {
    if (!activeMenu || !compactPlace) return [];
    const [first, ...rest] = activeMenu.actions;
    return [
      {
        label: '← All Menus',
        run: () => setOpenState({ id: 'root', place: compactPlace, compact: true }),
      },
      ...(first ? [{ ...first, separator: true }, ...rest] : []),
    ];
  }, [activeMenu, compactPlace]);

  return (
    <div
      ref={barRef}
      className="custom-menu-bar"
      role="menubar"
      aria-label="Application menu"
      data-tauri-drag-region="false"
    >
      {compact ? (
        <button
          type="button"
          className={`pane-toggle custom-menu-compact${open ? ' open' : ''}`}
          role="menuitem"
          aria-label="Application menu"
          aria-haspopup="menu"
          aria-expanded={open !== null}
          title="Menu"
          onMouseDown={(event) => event.preventDefault()}
          onClick={(event) => {
            const button = event.currentTarget;
            setOpenState((current) =>
              current && current.compact
                ? null
                : { id: 'root', place: below(button), compact: true },
            );
          }}
        >
          <svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true">
            <path
              d="M2.5 4h11M2.5 8h11M2.5 12h11"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.25"
              strokeLinecap="round"
            />
          </svg>
        </button>
      ) : (
        menus.map((menu) => {
          const isOpen = open?.id === menu.id;
          return (
            <button
              key={menu.id}
              ref={(node) => {
                triggerRefs.current[menu.id] = node;
              }}
              type="button"
              className={`custom-menu-trigger${isOpen ? ' open' : ''}`}
              role="menuitem"
              aria-haspopup="menu"
              aria-expanded={isOpen}
              onMouseDown={(event) => event.preventDefault()}
              onClick={(event) => {
                const button = event.currentTarget;
                setOpenState((current) =>
                  current && !current.compact && current.id === menu.id
                    ? null
                    : { id: menu.id, place: below(button), compact: false },
                );
              }}
              onMouseEnter={(event) => {
                if (open && !open.compact && open.id !== menu.id) {
                  setOpenState({ id: menu.id, place: below(event.currentTarget), compact: false });
                }
              }}
            >
              {menu.label}
            </button>
          );
        })
      )}
      {open && (
        <ActionMenu
          key={open.id}
          at={open.place}
          label={activeMenu ? `${activeMenu.label} menu` : 'Application menu'}
          actions={
            compact
              ? open.id === 'root'
                ? compactRootActions
                : compactSubmenuActions
              : (activeMenu?.actions ?? [])
          }
          close={close}
          toggle={barRef}
          className="custom-header-menu"
          preserveSelection
        />
      )}
    </div>
  );
});
