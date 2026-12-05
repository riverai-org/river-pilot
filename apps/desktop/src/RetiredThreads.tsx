import { type ReactNode, useState } from 'react';
import { branchContains, type retiredThreadGroups, type threadSegments } from './threadTree';

const PAGE_SIZE = 10;

export function RetiredThreads({
  groups,
  selected,
  children,
}: {
  groups: ReturnType<typeof retiredThreadGroups>;
  selected: string | null;
  children(segments: ReturnType<typeof threadSegments>): ReactNode;
}) {
  const [limits, setLimits] = useState<Record<string, number>>({});
  return groups.map((group) => {
    const selectedIndex = selected
      ? group.segments.findIndex((segment) =>
          segment.branches.some((branch) => branchContains(branch, selected)),
        )
      : -1;
    const limit = Math.max(limits[group.key] ?? PAGE_SIZE, selectedIndex + 1);
    const remaining = group.segments.length - limit;
    return (
      <section key={group.key} aria-label={group.label}>
        <h3 className="retired-group-heading">{group.label}</h3>
        {children(group.segments.slice(0, limit))}
        {remaining > 0 && (
          <button
            type="button"
            className="retired-more"
            aria-label={`Show more threads from ${group.label}`}
            onClick={() => setLimits((current) => ({ ...current, [group.key]: limit + PAGE_SIZE }))}
          >
            <span aria-hidden="true">···</span> More…
            <span className="count">{remaining}</span>
          </button>
        )}
      </section>
    );
  });
}
