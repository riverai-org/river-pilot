import { invoke } from '@tauri-apps/api/core';
import { Fragment, useEffect, useEffectEvent, type MouseEvent, type ReactNode } from 'react';
import { workflow } from './api';
import { confirmedLatest } from './provisional';
import { workspaceChangeBlocked } from './ChangeWorkspace';
import { copyText } from './clipboard';
import { offersClose } from './closeThread';
import { ContextMenu } from './ContextMenu';
import { ContextWindowMenu } from './ContextWindowMenu';
import { deletable } from './DeleteDialog';
import {
  getExtensionThreadFlags,
  hasExtensionCapability,
  type ExtensionMetadata,
} from './extensions';
import { useOwnerSupports } from './HostChip';
import { hasCustomHeader, isExternalBrowserClick, label as shortcutLabel } from './keys';
import { attachMenuBar } from './menuBar';
import { MoveUnderMenu, parentChoices } from './MoveUnderMenu';
import { shownUnread } from './state';
import { mentionToken } from './threadMentions';
import { showToast } from './Toast';
import type { Action, Config, KeyAction, Thread } from './types';
import { listenHere } from './windowEvents';

/** A row's own controls, which keep their clicks. */
const CONTROLS =
  'a, input, .thread-actions, .thread-prs, .thread-sims, .thread-needs-human, .thread-subthreads-toggle, .split-pill-close';

/**
 * Whether a click on a thread asks for it in a window of its own, as one on a
 * link does in a browser: with the middle button, or with Ctrl (⌘ on a Mac).
 */
export function asksForWindow(event: MouseEvent): boolean {
  if ((event.target as Element).closest(CONTROLS)) return false;
  return event.type === 'auxclick'
    ? event.button === 1
    : event.button === 0 && isExternalBrowserClick(event);
}

/** What a thread's row adds to open it in a window of its own when a click asks (`asksForWindow`). */
export function newWindowClicks(open: () => void) {
  const take = (event: MouseEvent) => {
    if (!asksForWindow(event)) return;
    event.preventDefault();
    event.stopPropagation();
    open();
  };
  return { onClickCapture: take, onAuxClick: take };
}

/** The groups of the thread menu, in the order it draws them. */
export const THREAD_MENU_GROUPS = ['thread', 'run', 'organise', 'copy', 'danger'] as const;

export type ThreadMenuGroup = (typeof THREAD_MENU_GROUPS)[number];

const GROUP_HEADINGS: Partial<Record<ThreadMenuGroup, string>> = {
  run: 'Run',
  organise: 'Organise',
};

/** What the window knows, besides the thread, that decides which items show. */
export interface ThreadMenuState {
  config: Config;
  /** The thread on screen. */
  selected?: Thread;
  /** All Work is open in place of a thread. */
  activity: boolean;
  split?: { left: string; right: string };
  threads: Thread[];
  viewedId?: string;
  markedUnread?: string;
  /** Threads whose host never confirmed their creation. */
  lostCreates: ReadonlySet<string>;
  closable: ReadonlySet<string>;
  forking: boolean;
  /** The thread whose context export is being copied. */
  copyingReference?: Thread;
  /** The copy of `copyingReference` still waits for its host to confirm it, so another copy may replace it. */
  referenceWaiting?: boolean;
  /** Active daemon extension metadata used to gate extension-owned thread toggles. */
  extensionMetadata?: ExtensionMetadata | null;
  /** Optional parent-ID allowlist for "Move under…" when opened from a scoped sidebar view. */
  allowedParents?: ReadonlySet<string>;
}

/** What the items do, as the window does it. */
export interface ThreadMenuActions {
  /** The owner of a wait an item starts for a thread being created: the window. */
  waits(): AbortSignal;
  closeMenu(): void;
  commit(action: Action): void;
  fail(error: unknown): void;
  discardCreated(id: string): void;
  toggleUnread(thread: Thread): void;
  closeSplitPane(side: 'left' | 'right'): void;
  openSideBySide(target: string, id: string): void;
  openInWindow(id: string): void;
  /** `inRow`: asked from the thread's row, whose field it opens; else from the menu bar. */
  rename(thread: Thread, inRow: boolean): void;
  /** Opens the choice of host to fork onto, below `from` when the click came from the window. */
  pickForkHost(id: string, item?: string, from?: Element): Promise<unknown>;
  openLinkedThread(id: string): void;
  openDocument(thread: Thread, kind: 'instructions' | 'scratchpad'): void;
  sleep(thread: Thread): void;
  subthreadHistory(thread: Thread): void;
  /**
   * Puts `thread` under `parent` and closes its menu; rejects with the host's
   * reason when it refuses.
   */
  moveUnder(thread: Thread, parent: string): Promise<unknown>;
  createWarp(thread: Thread): void;
  copyReference(thread: Thread): Promise<unknown>;
  changeWorkspace(id: string): void;
  kill(id: string): void;
  closeThread(id: string): void;
  /**
   * Moves a thread between Active, Backlog and Retired; a subthread becomes independent first.
   * `from` is the menu item clicked; absent when the menu bar asked.
   */
  place(thread: Thread, placement: Thread['placement'], from?: Element): Promise<unknown>;
  /** Marks a delegated thread's work finished, which retires it. */
  finish(thread: Thread, from?: Element): Promise<unknown>;
  retire(id: string, from?: Element): Promise<unknown>;
  remove(id: string): void;
}

export type ThreadMenuHost = ThreadMenuState & ThreadMenuActions;

/** A thread, the host, and whether the thread's owner can delete it. */
export type ThreadMenuTarget = ThreadMenuHost & {
  thread: Thread;
  canDelete: boolean;
  canCodeMode?: boolean;
};

interface ThreadMenuEntry {
  id: string;
  group: ThreadMenuGroup;
  /** Absent: the item always shows. */
  shown?(target: ThreadMenuTarget): boolean;
}

/** One action on a thread. */
export interface ThreadMenuAction extends ThreadMenuEntry {
  label: string | ((target: ThreadMenuTarget) => string);
  /** The shortcut that does the same to the thread on screen. */
  shortcut?: KeyAction;
  /** Absent: the item is always enabled. */
  enabled?(target: ThreadMenuTarget): boolean;
  title?: string | ((target: ThreadMenuTarget) => string | undefined);
  danger?: boolean;
  /** The menu stays open after a click, to show the item's progress. */
  keepsMenuOpen?: boolean;
  /** `from` is the menu item clicked; absent when the menu bar runs the action. */
  run(target: ThreadMenuTarget, from?: Element): void;
}

/** An item that opens its own choices inside the menu. */
export interface ThreadMenuSubmenu extends ThreadMenuEntry {
  render(target: ThreadMenuTarget): ReactNode;
}

export type ThreadMenuItem = ThreadMenuAction | ThreadMenuSubmenu;

/** Confirms a copy in the status bar, where the context reference already confirms its own. */
const copied = (what: string) => () =>
  showToast(`Copied ${what}`, document.querySelector<HTMLElement>('.status-bar'));

/**
 * Whether the user moves `t` between Active, Backlog, and Retired: a
 * top-level thread, or a retired subthread whose delegation finished,
 * which no longer follows its parent and leaves it as it moves. A thread
 * that acts for the user is pinned and never moves.
 */
export function movable(t: Thread) {
  return (
    !t.delegate &&
    (!t.parent || (t.placement === 'retired' && t.delegation === 'finished' && !t.published))
  );
}

const PINNED = 'Pinned while it acts for you. Choose “Stops acting for me” first.';
const pinnedTitle = ({ thread }: ThreadMenuTarget) => (thread.delegate ? PINNED : undefined);

export function busyStatus(status: Thread['status']) {
  return status === 'running' || status === 'waiting' || status === 'delegating';
}

const retired = (thread: Thread) => thread.placement === 'retired';
/** A thread the user owns and still works in: not a teammate's conversation, not retired. */
const own = (thread: Thread) => !thread.published && !retired(thread);
const splitSide = ({ thread, split }: ThreadMenuTarget) =>
  split?.left === thread.id ? 'left' : split?.right === thread.id ? 'right' : undefined;

/**
 * Every item of the thread menu. The right-click menu and the Thread menu of
 * the menu bar both draw from this list, in group order and then list order.
 */
export const THREAD_MENU: ThreadMenuItem[] = [
  {
    id: 'discard',
    group: 'thread',
    label: 'Discard',
    title: 'Its host never confirmed this thread. Remove the row here; nothing is sent.',
    shown: ({ thread, lostCreates }) => lostCreates.has(thread.id),
    run: ({ thread, closeMenu, discardCreated }) => {
      closeMenu();
      discardCreated(thread.id);
    },
  },
  {
    id: 'unread',
    group: 'thread',
    label: ({ thread, viewedId, markedUnread }) =>
      shownUnread(thread, viewedId, markedUnread) ? 'Mark as read' : 'Mark as unread',
    shortcut: 'toggle_unread',
    run: ({ thread, toggleUnread }) => toggleUnread(thread),
  },
  {
    id: 'close_in_split',
    group: 'thread',
    label: 'Close in split view',
    shown: (target) => splitSide(target) !== undefined,
    run: (target) => {
      const side = splitSide(target);
      if (side) target.closeSplitPane(side);
    },
  },
  {
    id: 'side_by_side',
    group: 'thread',
    label: 'Open side by side',
    shown: (target) =>
      splitSide(target) === undefined &&
      !!target.selected &&
      !target.activity &&
      target.thread.id !== target.selected.id &&
      !retired(target.thread) &&
      !retired(target.selected),
    run: ({ thread, selected, openSideBySide }) => {
      if (selected) openSideBySide(selected.id, thread.id);
    },
  },
  {
    id: 'new_window',
    group: 'thread',
    label: 'Open in new window',
    // Another window knows only the threads a host has.
    enabled: ({ thread }) => !thread.provisional,
    run: ({ thread, closeMenu, openInWindow }) => {
      closeMenu();
      openInWindow(thread.id);
    },
  },
  {
    id: 'rename',
    group: 'thread',
    label: 'Rename…',
    run: ({ thread, rename }, from) => rename(thread, !!from),
  },
  {
    id: 'fork',
    group: 'thread',
    label: 'Fork thread…',
    title: (target) =>
      pinnedTitle(target) ??
      'Copy completed conversation history into an independent thread in the same workspace.',
    // A thread its host has not confirmed has nothing to fork.
    enabled: ({ thread, forking }) =>
      !forking && !thread.setup && !thread.provisional && !thread.delegate,
    run: ({ thread, pickForkHost }, from) => void pickForkHost(thread.id, undefined, from),
  },
  {
    id: 'fork_source',
    group: 'thread',
    label: 'Open fork source',
    shown: ({ thread }) => !!thread.forkedFrom,
    run: ({ thread, openLinkedThread }) => {
      if (thread.forkedFrom) openLinkedThread(thread.forkedFrom.threadId);
    },
  },
  {
    id: 'instructions',
    group: 'thread',
    label: 'Thread instructions…',
    shortcut: 'open_instructions',
    run: ({ thread, openDocument }) => openDocument(thread, 'instructions'),
  },
  {
    id: 'scratchpad',
    group: 'thread',
    label: 'Scratchpad…',
    shortcut: 'open_scratchpad',
    run: ({ thread, openDocument }) => openDocument(thread, 'scratchpad'),
  },
  {
    id: 'context_window',
    group: 'run',
    render: ({ thread, config, closeMenu, commit }) => (
      <ContextWindowMenu
        key={thread.id}
        config={config}
        thread={thread}
        choose={(contextWindow) => {
          closeMenu();
          commit({
            action: 'set_model',
            id: thread.id,
            model: thread.model || config.defaultModel,
            effort: thread.effort || config.defaultEffort,
            contextWindow,
          });
        }}
      />
    ),
  },
  {
    id: 'code-mode',
    group: 'run',
    label: ({ thread }) => (thread.codeMode ? 'Disable Code Mode' : 'Enable Code Mode'),
    shown: ({ thread, canCodeMode }) =>
      Boolean(canCodeMode) && own(thread) && !thread.published && !retired(thread),
    run: ({ thread, commit }) =>
      commit({ action: 'set_code_mode', id: thread.id, codeMode: !thread.codeMode }),
  },
  {
    id: 'roll',
    group: 'run',
    label: () => 'Roll',
    title:
      'Clear the history and scratchpad. Instructions, standing orders, watches, the board and PRs stay.',
    shown: ({ thread }) => own(thread) && !thread.published && !retired(thread),
    run: ({ thread, commit }) => commit({ action: 'roll', id: thread.id }),
  },
  {
    id: 'delegate',
    group: 'run',
    label: ({ thread }) => (thread.delegate ? 'Stops acting for me' : 'Acts for me'),
    shown: ({ thread }) => own(thread) || (!!thread.delegate && !thread.published),
    enabled: ({ thread }) => !!thread.delegate || (thread.placement === 'active' && !thread.parent),
    title: ({ thread }) =>
      thread.delegate || (thread.placement === 'active' && !thread.parent)
        ? undefined
        : 'Only an independent thread in Active can act for you.',
    run: ({ thread, commit }) =>
      commit({ action: 'set_delegate', id: thread.id, delegate: !thread.delegate }),
  },
  {
    id: 'wake',
    group: 'run',
    label: ({ thread }) =>
      thread.sleep ? (thread.sleep.pending ? 'Cancel sleep' : 'Wake now') : 'Cancel reminder',
    shown: ({ thread }) => !!(thread.sleep || thread.reminder),
    run: ({ thread, fail, waits }) =>
      void confirmedLatest(`wake:${thread.id}`, [thread.id], waits())
        .then(() => workflow(thread.id, 'wake_thread'))
        .catch(fail),
  },
  {
    id: 'sleep',
    group: 'run',
    label: 'Sleep…',
    shown: ({ thread }) => !(thread.sleep || thread.reminder) && !retired(thread),
    enabled: ({ thread }) => !busyStatus(thread.status),
    run: ({ thread, sleep }) => sleep(thread),
  },
  {
    id: 'persist',
    group: 'run',
    label: ({ thread }) => (thread.persistent ? 'Stop persisting' : 'Persist'),
    shown: ({ thread }) => !retired(thread),
    run: ({ thread, commit }) =>
      commit({
        action: 'set_persistent',
        id: thread.id,
        persistent: thread.persistent ? null : { tickSecs: 3600 },
      }),
  },
  {
    id: 'mark_finished',
    group: 'run',
    label: 'Mark finished',
    title:
      'Mark this subthread’s work finished. Keeps conversation and files; does not approve or merge code.',
    shown: ({ thread }) => !!thread.parent && !thread.published && thread.delegation !== 'finished',
    enabled: ({ thread }) => thread.delegation === 'result_ready' && !busyStatus(thread.status),
    run: ({ thread, finish, fail }, from) => void finish(thread, from).catch(fail),
  },
  {
    id: 'move_active',
    group: 'organise',
    label: 'Move to Active',
    shown: ({ thread }) =>
      (movable(thread) || (!!thread.delegate && !thread.parent)) && thread.placement !== 'active',
    run: ({ thread, place, fail }, from) => void place(thread, 'active', from).catch(fail),
  },
  {
    id: 'move_backlog',
    group: 'organise',
    label: 'Move to Backlog',
    shown: ({ thread }) => movable(thread) && thread.placement !== 'backlog',
    run: ({ thread, place, fail }, from) => void place(thread, 'backlog', from).catch(fail),
  },
  {
    id: 'close_unused',
    group: 'organise',
    label: 'Close unused thread',
    title: 'Close this thread; it has no saved content',
    shown: ({ thread, closable }) => offersClose(thread, closable),
    run: ({ thread, closeThread }) => closeThread(thread.id),
  },
  {
    id: 'retire',
    group: 'organise',
    label: 'Retire',
    shown: ({ thread }) => !thread.parent && !retired(thread),
    enabled: ({ thread }) =>
      !thread.delegate && thread.status !== 'running' && thread.status !== 'delegating',
    title: pinnedTitle,
    run: ({ thread, retire, fail }, from) => void retire(thread.id, from).catch(fail),
  },
  {
    id: 'create_warp',
    group: 'organise',
    label: 'Create warp…',
    shown: ({ thread }) => !thread.parent && !thread.warp,
    run: ({ thread, createWarp }) => createWarp(thread),
  },
  {
    id: 'make_independent',
    group: 'organise',
    label: 'Make independent',
    shown: ({ thread }) => !!thread.parent && !thread.published,
    run: ({ thread, commit }) => commit({ action: 'make_independent', id: thread.id }),
  },
  {
    id: 'move_under',
    group: 'organise',
    shown: ({ thread, threads, allowedParents }) =>
      parentChoices(thread, threads).some(
        (candidate) => !allowedParents || allowedParents.has(candidate.id),
      ),
    render: ({ thread, threads, allowedParents, moveUnder }) => (
      <MoveUnderMenu
        key={thread.id}
        thread={thread}
        threads={threads}
        allowedParents={allowedParents}
        move={(parent) => moveUnder(thread, parent)}
      />
    ),
  },
  {
    id: 'subthread_history',
    group: 'organise',
    label: 'Subthread history…',
    shown: ({ thread, threads }) =>
      threads.some((child) => child.parent === thread.id && child.delegation === 'finished'),
    run: ({ thread, subthreadHistory }) => subthreadHistory(thread),
  },
  {
    id: 'change_workspace',
    group: 'organise',
    label: 'Change workspace…',
    enabled: ({ thread }) => !workspaceChangeBlocked(thread),
    run: ({ thread, changeWorkspace }) => changeWorkspace(thread.id),
  },
  {
    id: 'clear_hold',
    group: 'organise',
    label: 'Clear hold',
    shown: ({ thread }) => !!thread.hold,
    run: ({ thread, commit }) => commit({ action: 'set_hold', id: thread.id, hold: '' }),
  },
  {
    id: 'copy_reference',
    group: 'copy',
    label: 'Copy thread reference',
    run: ({ thread, fail }) =>
      void copyText(mentionToken(thread)).then(copied('thread reference'), fail),
  },
  {
    id: 'copy_context',
    group: 'copy',
    label: ({ thread, copyingReference }) =>
      copyingReference?.id === thread.id ? 'Copying context reference…' : 'Copy context reference',
    title: ({ copyingReference }) =>
      copyingReference ? `Waiting for the context export for ${copyingReference.title}` : undefined,
    enabled: ({ copyingReference, referenceWaiting }) => !copyingReference || !!referenceWaiting,
    keepsMenuOpen: true,
    run: ({ thread, copyReference, fail }) => void copyReference(thread).catch(fail),
  },
  {
    id: 'copy_worktree',
    group: 'copy',
    label: 'Copy worktree path',
    run: ({ thread, fail }) => void copyText(thread.cwd).then(copied('worktree path'), fail),
  },
  {
    id: 'copy_transcript',
    group: 'copy',
    label: 'Copy transcript path',
    // A thread its host has not confirmed is exported once it is, unless a
    // newer copy replaces this one.
    run: ({ thread, fail, waits }) =>
      void confirmedLatest('copy', [thread.id], waits())
        .then(() => workflow<{ transcript: string }>(thread.id, 'export'))
        .then((paths) => copyText(paths.transcript))
        .then(copied('transcript path'), fail),
  },
  {
    id: 'kill',
    group: 'danger',
    label: 'Kill…',
    shortcut: 'stop',
    danger: true,
    enabled: ({ thread }) => busyStatus(thread.status),
    run: ({ thread, kill }) => kill(thread.id),
  },
  {
    id: 'delete',
    group: 'danger',
    label: 'Delete…',
    danger: true,
    shown: ({ thread, canDelete }) => deletable(thread, canDelete),
    run: ({ thread, remove }) => remove(thread.id),
  },
];

function extensionFlagMenuItems(): ThreadMenuAction[] {
  return getExtensionThreadFlags().map((flag) => ({
    id: `flag:${flag.id}`,
    group: 'run',
    label: ({ thread }) =>
      thread.flags?.includes(flag.id) ? flag.toggleOffLabel : flag.toggleOnLabel,
    shown: ({ thread, extensionMetadata }) =>
      !thread.published &&
      (Boolean(thread.flags?.includes(flag.id)) ||
        hasExtensionCapability(extensionMetadata, flag.requiredCapability)),
    enabled: ({ thread }) =>
      Boolean(thread.flags?.includes(flag.id)) ||
      (!thread.publication && !thread.published && !busyStatus(thread.status)),
    title: ({ thread }) => {
      if (thread.flags?.includes(flag.id)) return undefined;
      if (thread.publication)
        return `Unpublish this thread before setting ${flag.label.toLowerCase()}.`;
      if (busyStatus(thread.status))
        return `Stop or wait for the current turn to finish before setting ${flag.label.toLowerCase()}.`;
      return undefined;
    },
    run: ({ thread, commit }) =>
      commit({
        action: 'set_flag',
        id: thread.id,
        flag: flag.id,
        enabled: !thread.flags?.includes(flag.id),
      }),
  }));
}

function allThreadMenuItems(): ThreadMenuItem[] {
  const extra = extensionFlagMenuItems();
  if (!extra.length) return THREAD_MENU;
  const delegateIndex = THREAD_MENU.findIndex((item) => item.id === 'delegate');
  if (delegateIndex === -1) return [...THREAD_MENU, ...extra];
  return [
    ...THREAD_MENU.slice(0, delegateIndex + 1),
    ...extra,
    ...THREAD_MENU.slice(delegateIndex + 1),
  ];
}

/** The items that show for `target`, grouped, without the groups that are empty. */
export function threadMenuGroups(
  target: ThreadMenuTarget,
): { group: ThreadMenuGroup; items: ThreadMenuItem[] }[] {
  const menu = allThreadMenuItems();
  return THREAD_MENU_GROUPS.map((group) => ({
    group,
    items: menu.filter((item) => item.group === group && (item.shown?.(target) ?? true)),
  })).filter(({ items }) => items.length > 0);
}

const text = <T,>(value: T | ((target: ThreadMenuTarget) => T), target: ThreadMenuTarget) =>
  value instanceof Function ? value(target) : value;

/** One item of the Thread menu in the menu bar, as the shell draws it. */
export interface NativeThreadItem {
  id: string;
  label: string;
  enabled: boolean;
  group: ThreadMenuGroup;
}

/** The thread's actions for the menu bar. A submenu stays in the window. */
export function nativeThreadMenu(target: ThreadMenuTarget): NativeThreadItem[] {
  return threadMenuGroups(target).flatMap(({ group, items }) =>
    items.flatMap((item) =>
      'render' in item
        ? []
        : [
            {
              id: item.id,
              label: text(item.label, target),
              enabled: item.enabled?.(target) ?? true,
              group,
            },
          ],
    ),
  );
}

/** Runs `id` on `target` if it shows and is enabled there, as a click on it would. */
export function runThreadAction(id: string, target: ThreadMenuTarget) {
  const item = allThreadMenuItems().find((item) => item.id === id);
  if (
    !item ||
    'render' in item ||
    !(item.shown?.(target) ?? true) ||
    !(item.enabled?.(target) ?? true)
  )
    return;
  item.run(target);
}

/** An extra menu item appended when a thread's context menu is opened from an alternate sidebar view. */
export interface ThreadMenuExtraAction {
  label: string;
  run: () => void;
}

/** The right-click menu of a thread. */
function ThreadContextMenu({
  x,
  y,
  thread,
  host,
  extraAction,
  guard,
}: {
  x: number;
  y: number;
  thread: Thread;
  host: ThreadMenuHost;
  extraAction?: ThreadMenuExtraAction;
  guard?: (parentId?: string) => boolean;
}) {
  const canDelete = useOwnerSupports(thread.host, 'delete_thread');
  const canCodeMode = useOwnerSupports(thread.host, 'code_mode');
  const guardedHost: ThreadMenuHost = guard
    ? {
        ...host,
        commit: (action) => {
          if (!guard()) {
            host.closeMenu();
            return;
          }
          host.commit(action);
        },
        moveUnder: (targetThread, parent) => {
          if (!guard(parent)) {
            host.closeMenu();
            return Promise.resolve();
          }
          return host.moveUnder(targetThread, parent);
        },
      }
    : host;
  const target = { ...guardedHost, thread, canDelete, canCodeMode };
  return (
    <ContextMenu x={x} y={y} className="thread-menu">
      {threadMenuGroups(target).map(({ group, items }, index) => (
        <Fragment key={group}>
          {index > 0 && <hr />}
          {GROUP_HEADINGS[group] && (
            <div className="thread-menu-heading" aria-hidden="true">
              {GROUP_HEADINGS[group]}
            </div>
          )}
          {items.map((item) =>
            'render' in item ? (
              <Fragment key={item.id}>{item.render(target)}</Fragment>
            ) : (
              <button
                key={item.id}
                role="menuitem"
                className={item.danger ? 'danger' : undefined}
                disabled={!(item.enabled?.(target) ?? true)}
                title={text(item.title, target)}
                data-shortcut={
                  (item.shortcut && shortcutLabel(host.config, item.shortcut)) || undefined
                }
                onClick={(event) => {
                  if (guard && !guard()) {
                    host.closeMenu();
                    return;
                  }
                  if (item.keepsMenuOpen) event.stopPropagation();
                  item.run(target, event.currentTarget);
                }}
              >
                {text(item.label, target)}
              </button>
            ),
          )}
        </Fragment>
      ))}
      {extraAction && (
        <>
          <hr />
          <button
            role="menuitem"
            onClick={() => {
              host.closeMenu();
              if (guard && !guard()) return;
              extraAction.run();
            }}
          >
            {extraAction.label}
          </button>
        </>
      )}
    </ContextMenu>
  );
}

/** Keeps the menu bar's Thread menu on the thread on screen, and runs what it sends back. */
function ThreadMenuBar({ thread, host }: { thread?: Thread; host: ThreadMenuHost }) {
  const canDelete = useOwnerSupports(thread?.host, 'delete_thread');
  const canCodeMode = useOwnerSupports(thread?.host, 'code_mode');
  const target = thread && { ...host, thread, canDelete, canCodeMode };
  const { fail } = host;
  const items = JSON.stringify(target ? nativeThreadMenu(target) : []);
  useEffect(() => {
    if (hasCustomHeader()) return;
    invoke('set_thread_menu', { items: JSON.parse(items) as NativeThreadItem[] }).catch(fail);
  }, [items, fail]);
  const run = useEffectEvent((id: string) => {
    // A dialog owns the window while it is open, as it does for the right-click menu.
    if (target && !document.querySelector('dialog[open]')) runThreadAction(id, target);
  });
  useEffect(() => {
    const listener = listenHere<string>('river-pilot-thread-action', ({ payload }) => run(payload));
    return () => {
      void listener.then((stop) => stop());
    };
  }, []);
  useEffect(() => attachMenuBar(), []);
  return null;
}

/**
 * The thread menus: the right-click menu of the thread at `open`, and the
 * menu bar's Thread menu for the thread on screen.
 */
export function ThreadMenus({
  open,
  host,
}: {
  open?: {
    x: number;
    y: number;
    thread: Thread;
    extraAction?: ThreadMenuExtraAction;
    guard?: (parentId?: string) => boolean;
  };
  host: ThreadMenuHost;
}) {
  return (
    <>
      {open && (
        <ThreadContextMenu
          x={open.x}
          y={open.y}
          thread={open.thread}
          host={host}
          extraAction={open.extraAction}
          guard={open.guard}
        />
      )}
      <ThreadMenuBar thread={host.selected} host={host} />
    </>
  );
}
