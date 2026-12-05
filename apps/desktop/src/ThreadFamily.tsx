import { type CSSProperties, type ReactNode } from 'react';
import { branchContains, delegatedCounts, type ThreadBranch } from './threadTree';

interface Props {
  branch: ThreadBranch;
  selected: string;
  depth?: number;
  className?: string;
  style?: CSSProperties;
  renderRow(
    branch: ThreadBranch,
    depth: number,
    counts: ReturnType<typeof delegatedCounts>,
  ): ReactNode;
}

export function ThreadFamily({
  branch,
  selected,
  depth = 0,
  className = '',
  style,
  renderRow,
}: Props) {
  const children = branch.children.filter(
    (child) => child.thread.delegation !== 'finished' || branchContains(child, selected),
  );
  return (
    <div className={`thread-family ${className}`} data-depth={depth} style={style}>
      {renderRow(branch, depth, delegatedCounts(branch))}
      {children.length > 0 && (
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
              renderRow={renderRow}
            />
          ))}
        </div>
      )}
    </div>
  );
}
