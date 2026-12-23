import { imeKey } from './keys';
import { readJsonArray, type StorageReader } from './storageJson';
import { shownChildren, type ThreadBranch } from './threadTree';
import type { Thread } from './types';

export const SUBTHREADS_FOLD_KEY = 'river-pilot-subthreads-collapsed';

export function readCollapsedSubthreads(storage: StorageReader = localStorage): Set<string> {
  return new Set(
    readJsonArray(storage, SUBTHREADS_FOLD_KEY).filter(
      (entry): entry is string => typeof entry === 'string' && entry.length > 0,
    ),
  );
}

export function writeCollapsedSubthreads(
  ids: ReadonlySet<string>,
  storage: Pick<Storage, 'setItem' | 'removeItem'> = localStorage,
): void {
  try {
    if (ids.size === 0) storage.removeItem(SUBTHREADS_FOLD_KEY);
    else storage.setItem(SUBTHREADS_FOLD_KEY, JSON.stringify([...ids]));
  } catch {
    // Storage may be unavailable or full; keep the choice in memory for this window.
  }
}

/** Drops collapsed IDs whose threads no longer exist, preserving identity when unchanged. */
export function pruneCollapsedSubthreads(
  current: ReadonlySet<string>,
  liveThreadIds: ReadonlySet<string>,
): ReadonlySet<string> {
  if (current.size === 0) return current;
  let stale = false;
  for (const id of current) {
    if (!liveThreadIds.has(id)) {
      stale = true;
      break;
    }
  }
  if (!stale) return current;
  const next = new Set<string>();
  for (const id of current) {
    if (liveThreadIds.has(id)) next.add(id);
  }
  return next;
}

export function toggleSubthreadCollapsed(
  current: ReadonlySet<string>,
  id: string,
): ReadonlySet<string> {
  const next = new Set(current);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  return next;
}

export function setSubthreadsCollapsed(
  current: ReadonlySet<string>,
  ids: Iterable<string>,
  collapsed: boolean,
): ReadonlySet<string> {
  let changed = false;
  for (const id of ids) {
    if (current.has(id) !== collapsed) {
      changed = true;
      break;
    }
  }
  if (!changed) return current;
  const next = new Set(current);
  for (const id of ids) {
    if (collapsed) next.add(id);
    else next.delete(id);
  }
  return next;
}

function parentLink(thread: Thread): string | null {
  if (thread.parent) return thread.parent;
  if (thread.role?.kind === 'reviewer') return thread.role.author;
  return null;
}

/**
 * Every strict ancestor ID under which `id` nests in the sidebar tree, nearest
 * parent first. Stops on cycles or missing threads.
 */
export function subthreadAncestorIds(byId: ReadonlyMap<string, Thread>, id: string): string[] {
  const ancestors: string[] = [];
  const seen = new Set<string>([id]);
  let cursor = byId.get(id);
  while (cursor) {
    const parentId = parentLink(cursor);
    if (!parentId || seen.has(parentId)) break;
    seen.add(parentId);
    ancestors.push(parentId);
    cursor = byId.get(parentId);
  }
  return ancestors;
}

/** Expands every collapsed ancestor of `id`, returning `current` unchanged when none are collapsed. */
export function expandSubthreadAncestors(
  current: ReadonlySet<string>,
  byId: ReadonlyMap<string, Thread>,
  id: string,
): ReadonlySet<string> {
  if (current.size === 0) return current;
  const ancestors = subthreadAncestorIds(byId, id);
  if (ancestors.length === 0) return current;
  return setSubthreadsCollapsed(current, ancestors, false);
}

/** Total number of visible descendants nested under `branch`. */
export function descendantCount(branch: ThreadBranch, selected: string): number {
  let total = 0;
  for (const child of shownChildren(branch, selected)) {
    total += 1 + descendantCount(child, selected);
  }
  return total;
}

/** Top-level branch IDs that currently have at least one visible child subthread. */
export function topLevelParentIds(
  branches: readonly ThreadBranch[],
  selected: string,
  excludedIds?: ReadonlySet<string>,
): string[] {
  const ids: string[] = [];
  for (const branch of branches) {
    if (excludedIds?.has(branch.thread.id)) continue;
    if (shownChildren(branch, selected).length > 0) ids.push(branch.thread.id);
  }
  return ids;
}

/** All branch IDs (at any depth) that currently have at least one visible child subthread. */
export function visibleParentIds(
  branches: readonly ThreadBranch[],
  selected: string,
  excludedIds?: ReadonlySet<string>,
): string[] {
  const ids: string[] = [];
  const walk = (nodes: readonly ThreadBranch[]) => {
    for (const node of nodes) {
      const children = shownChildren(node, selected);
      if (children.length > 0) {
        if (!excludedIds?.has(node.thread.id)) ids.push(node.thread.id);
        walk(children);
      }
    }
  };
  walk(branches);
  return ids;
}

export interface WarpSubthreadsState {
  hasSubthreads: boolean;
  allCollapsed: boolean;
  topParents: string[];
  allParents: string[];
}

/**
 * Whether a warp has visible non-top-level threads and whether every collapsible
 * top-level parent in it is currently collapsed (so only top-level rows remain visible).
 */
export function warpSubthreadsState(
  branches: readonly ThreadBranch[],
  selected: string,
  collapsedSubthreads: ReadonlySet<string>,
  excludedIds?: ReadonlySet<string>,
): WarpSubthreadsState {
  const topParents = topLevelParentIds(branches, selected, excludedIds);
  if (topParents.length === 0) {
    return { hasSubthreads: false, allCollapsed: false, topParents: [], allParents: [] };
  }
  const allCollapsed = topParents.every((id) => collapsedSubthreads.has(id));
  const allParents = visibleParentIds(branches, selected, excludedIds);
  return { hasSubthreads: true, allCollapsed, topParents, allParents };
}

/**
 * Toggles all non-top-level threads in one warp: when any top-level parent is
 * still expanded, collapses every top-level parent (leaving only top-level rows
 * visible while preserving deeper nodes' individual states); when all top-level
 * parents are already collapsed, expands every parent in the warp.
 */
export function toggleWarpSubthreads(
  current: ReadonlySet<string>,
  branches: readonly ThreadBranch[],
  selected: string,
  excludedIds?: ReadonlySet<string>,
): ReadonlySet<string> {
  const { hasSubthreads, allCollapsed, topParents, allParents } = warpSubthreadsState(
    branches,
    selected,
    current,
    excludedIds,
  );
  if (!hasSubthreads) return current;
  return allCollapsed
    ? setSubthreadsCollapsed(current, allParents, false)
    : setSubthreadsCollapsed(current, topParents, true);
}

/** Whether `element` sits inside a collapsed warp, collapsed subtree, or hidden container within `boundary`. */
export function isElementHiddenInSidebar(element: HTMLElement, boundary: HTMLElement): boolean {
  let node: HTMLElement | null = element;
  while (node && node !== boundary) {
    if (
      node.hidden ||
      node.style.display === 'none' ||
      node.getAttribute('aria-hidden') === 'true' ||
      node.classList.contains('split-away')
    )
      return true;
    if (
      node.classList.contains('delegated-threads') &&
      node.parentElement?.dataset.subthreadsCollapsed === 'true'
    )
      return true;
    if (
      node.classList.contains('thread-family') &&
      node.parentElement?.dataset.collapsed === 'true'
    )
      return true;
    node = node.parentElement;
  }
  return false;
}

/** Visible thread-selection buttons inside `nav`, in visual document order. */
export function visibleSidebarThreadButtons(nav: HTMLElement): HTMLButtonElement[] {
  return [...nav.querySelectorAll<HTMLButtonElement>('button.thread-select')].filter(
    (button) => !button.disabled && !isElementHiddenInSidebar(button, nav),
  );
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    target.tagName === 'INPUT' ||
    target.tagName === 'TEXTAREA' ||
    target.tagName === 'SELECT'
  );
}

/**
 * Keyboard navigation for the sidebar thread list (`nav[aria-label="Threads"]`):
 * Up/Down and j/k step between visible thread rows, skipping hidden rows inside
 * collapsed warps and collapsed subtrees. Left/Right collapses or expands the
 * focused thread's subthreads.
 */
export function handleSidebarKeyDown(nav: HTMLElement, event: KeyboardEvent): void {
  if (
    event.defaultPrevented ||
    event.metaKey ||
    event.ctrlKey ||
    event.altKey ||
    imeKey(event) ||
    isEditableElement(event.target)
  )
    return;

  const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  if (!active || active.closest('[popover]')) return;
  const onNav = active === nav;
  const onThreadSelect = active.matches('button.thread-select');
  if (!onNav && !onThreadSelect) return;

  if ((event.key === 'ArrowLeft' || event.key === 'ArrowRight') && onThreadSelect) {
    if (active.closest('.split-pill')) return;
    const row = active.closest<HTMLElement>('.thread-row[data-thread]');
    if (!row || !nav.contains(row)) return;
    const toggle = row.querySelector<HTMLButtonElement>('.thread-subthreads-toggle');
    if (event.key === 'ArrowRight' && toggle?.getAttribute('aria-expanded') === 'false') {
      event.preventDefault();
      toggle.click();
      return;
    }
    if (event.key === 'ArrowLeft') {
      if (toggle?.getAttribute('aria-expanded') === 'true') {
        event.preventDefault();
        toggle.click();
        return;
      }
      const parentFamily = row
        .closest('.delegated-threads')
        ?.parentElement?.closest<HTMLElement>('.thread-family');
      const parentButton = parentFamily?.querySelector<HTMLButtonElement>(
        ':scope > .thread-row button.thread-select',
      );
      if (parentButton && !isElementHiddenInSidebar(parentButton, nav)) {
        event.preventDefault();
        parentButton.focus();
        parentButton.scrollIntoView?.({ block: 'nearest' });
      }
      return;
    }
    return;
  }

  const step =
    event.key === 'ArrowDown' || (event.key === 'j' && !event.shiftKey)
      ? 1
      : event.key === 'ArrowUp' || (event.key === 'k' && !event.shiftKey)
        ? -1
        : 0;
  if (step === 0) return;

  const buttons = visibleSidebarThreadButtons(nav);
  if (buttons.length === 0) return;

  let current = onThreadSelect ? buttons.indexOf(active as HTMLButtonElement) : -1;
  if (current < 0) {
    current = buttons.findIndex((button) => button.getAttribute('aria-current') === 'page');
  }

  const nextIndex =
    current < 0
      ? step > 0
        ? 0
        : buttons.length - 1
      : Math.max(0, Math.min(buttons.length - 1, current + step));

  const target = buttons[nextIndex];
  if (!target) return;
  event.preventDefault();
  target.focus();
  target.scrollIntoView?.({ block: 'nearest' });
}
