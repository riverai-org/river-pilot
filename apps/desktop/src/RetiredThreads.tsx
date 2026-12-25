import { memo, type ReactNode, useCallback, useState } from 'react';
import { type SidebarSelectionStore, useActivitySafeStore } from './sidebarSelectors';
import { branchContains, type retiredThreadGroups, type threadSegments } from './threadTree';

const PAGE_SIZE = 10;
const noopStore = { subscribe: () => () => {} };

export const RetiredThreads = memo(function RetiredThreads({
  groups,
  selected,
  selectionStore,
  children,
}: {
  groups: ReturnType<typeof retiredThreadGroups>;
  selected?: string | null;
  selectionStore?: SidebarSelectionStore;
  children(segments: ReturnType<typeof threadSegments>): ReactNode;
}) {
  const [limits, setLimits] = useState<Record<string, number>>({});
  const getRetiredSelected = useCallback(() => {
    const current = selectionStore ? selectionStore.get().selected : (selected ?? '');
    if (!current) return '';
    for (const group of groups) {
      for (const segment of group.segments) {
        if (segment.branches.some((branch) => branchContains(branch, current))) return current;
      }
    }
    return '';
  }, [selectionStore, selected, groups]);
  const retiredSelected = useActivitySafeStore(selectionStore ?? noopStore, getRetiredSelected);
  return groups.map((group) => {
    const selectedIndex = retiredSelected
      ? group.segments.findIndex((segment) =>
          segment.branches.some((branch) => branchContains(branch, retiredSelected)),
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
});
