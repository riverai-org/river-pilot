import { Activity, type CSSProperties, memo, type ReactNode, useCallback } from 'react';
import { descendantCount } from './sidebarCollapse';
import {
  cachedDelegatedCounts,
  hasFinishedDescendant,
  type SidebarSelectionStore,
  useActivitySafeStore,
  type ValueStore,
} from './sidebarSelectors';
import { branchContains, delegatedCounts, shownChildren, type ThreadBranch } from './threadTree';

export interface SubthreadState {
  hasChildren: boolean;
  collapsed: boolean;
  hiddenCount: number;
  /** Non-empty only when this branch holds a finished descendant containing the selected thread. */
  effectiveSelected?: string;
}

interface Props {
  branch: ThreadBranch;
  selected?: string;
  selectionStore?: SidebarSelectionStore;
  depth?: number;
  foldedBefore?: string[];
  className?: string;
  style?: CSSProperties;
  collapsedSubthreads?: ReadonlySet<string>;
  collapsedSubthreadsStore?: ValueStore<ReadonlySet<string>>;
  draggedOut?: string;
  renderRow(
    branch: ThreadBranch,
    depth: number,
    counts: ReturnType<typeof delegatedCounts>,
    subthreads: SubthreadState,
  ): ReactNode;
}

const noopStore = { subscribe: () => () => {} };

function sameStringArray(a: readonly string[] | undefined, b: readonly string[] | undefined) {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function sameThreadFamilyProps(prev: Props, next: Props): boolean {
  if (
    prev.branch !== next.branch ||
    prev.selected !== next.selected ||
    prev.selectionStore !== next.selectionStore ||
    prev.depth !== next.depth ||
    prev.className !== next.className ||
    prev.style !== next.style ||
    prev.collapsedSubthreadsStore !== next.collapsedSubthreadsStore ||
    prev.renderRow !== next.renderRow ||
    !sameStringArray(prev.foldedBefore, next.foldedBefore)
  ) {
    return false;
  }
  const hasChildren = next.branch.children.length > 0;
  if (prev.collapsedSubthreads !== next.collapsedSubthreads && hasChildren) return false;
  if (prev.draggedOut !== next.draggedOut && hasChildren) return false;
  return true;
}

export const ThreadFamily = memo(function ThreadFamily({
  branch,
  selected = '',
  selectionStore,
  depth = 0,
  foldedBefore,
  className = '',
  style,
  collapsedSubthreads,
  collapsedSubthreadsStore,
  draggedOut,
  renderRow,
}: Props) {
  const getEffectiveSelected = useCallback(() => {
    if (!selectionStore) return selected;
    if (!hasFinishedDescendant(branch)) return '';
    const current = selectionStore.get().selected;
    return current && branchContains(branch, current) ? current : '';
  }, [selectionStore, selected, branch]);
  const effectiveSelected = useActivitySafeStore(selectionStore ?? noopStore, getEffectiveSelected);
  const children = shownChildren(branch, effectiveSelected);
  const hasChildren = children.length > 0;
  const branchId = branch.thread.id;
  const getSubthreadsCollapsed = useCallback(() => {
    if (!hasChildren) return false;
    const set = collapsedSubthreadsStore ? collapsedSubthreadsStore.get() : collapsedSubthreads;
    return Boolean(set?.has(branchId));
  }, [hasChildren, collapsedSubthreadsStore, collapsedSubthreads, branchId]);
  const subthreadsCollapsed = useActivitySafeStore(
    collapsedSubthreadsStore ?? noopStore,
    getSubthreadsCollapsed,
  );
  const lifting =
    Boolean(draggedOut) && children.some((child) => branchContains(child, draggedOut!));
  const folded = subthreadsCollapsed && !lifting;
  const hiddenCount = folded ? descendantCount(branch, effectiveSelected) : 0;
  return (
    <div
      className={`thread-family ${className}`}
      data-depth={depth}
      data-folded-before={foldedBefore && JSON.stringify(foldedBefore)}
      data-subthreads-collapsed={folded ? 'true' : undefined}
      style={style}
    >
      {renderRow(branch, depth, cachedDelegatedCounts(branch), {
        hasChildren,
        collapsed: folded,
        hiddenCount,
        effectiveSelected,
      })}
      {hasChildren && (
        <Activity mode={folded ? 'hidden' : 'visible'}>
          <div
            className="delegated-threads"
            role="group"
            aria-label={`Delegated threads for ${branch.thread.title}`}
          >
            {children.map((child) => (
              <ThreadFamily
                key={child.thread.id}
                branch={child}
                selected={selectionStore ? undefined : selected}
                selectionStore={selectionStore}
                depth={depth + 1}
                collapsedSubthreads={collapsedSubthreads}
                collapsedSubthreadsStore={collapsedSubthreadsStore}
                draggedOut={draggedOut}
                renderRow={renderRow}
              />
            ))}
          </div>
        </Activity>
      )}
    </div>
  );
}, sameThreadFamilyProps);
