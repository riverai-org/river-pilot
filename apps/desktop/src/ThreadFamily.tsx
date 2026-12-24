import { Activity, type CSSProperties, type ReactNode } from 'react';
import { descendantCount } from './sidebarCollapse';
import { branchContains, delegatedCounts, shownChildren, type ThreadBranch } from './threadTree';

export interface SubthreadState {
  hasChildren: boolean;
  collapsed: boolean;
  hiddenCount: number;
}

interface Props {
  branch: ThreadBranch;
  selected: string;
  depth?: number;
  foldedBefore?: string[];
  className?: string;
  style?: CSSProperties;
  collapsedSubthreads?: ReadonlySet<string>;
  draggedOut?: string;
  renderRow(
    branch: ThreadBranch,
    depth: number,
    counts: ReturnType<typeof delegatedCounts>,
    subthreads: SubthreadState,
  ): ReactNode;
}

export function ThreadFamily({
  branch,
  selected,
  depth = 0,
  foldedBefore,
  className = '',
  style,
  collapsedSubthreads,
  draggedOut,
  renderRow,
}: Props) {
  const children = shownChildren(branch, selected);
  const hasChildren = children.length > 0;
  const subthreadsCollapsed = hasChildren && Boolean(collapsedSubthreads?.has(branch.thread.id));
  const lifting =
    Boolean(draggedOut) && children.some((child) => branchContains(child, draggedOut!));
  const folded = subthreadsCollapsed && !lifting;
  const hiddenCount = folded ? descendantCount(branch, selected) : 0;
  return (
    <div
      className={`thread-family ${className}`}
      data-depth={depth}
      data-folded-before={foldedBefore && JSON.stringify(foldedBefore)}
      data-subthreads-collapsed={folded ? 'true' : undefined}
      style={style}
    >
      {renderRow(branch, depth, delegatedCounts(branch), {
        hasChildren,
        collapsed: folded,
        hiddenCount,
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
                selected={selected}
                depth={depth + 1}
                collapsedSubthreads={collapsedSubthreads}
                draggedOut={draggedOut}
                renderRow={renderRow}
              />
            ))}
          </div>
        </Activity>
      )}
    </div>
  );
}
