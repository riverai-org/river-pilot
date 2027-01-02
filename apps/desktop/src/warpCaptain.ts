import type { Thread } from './types';

const placementRank: Record<Thread['placement'], number> = {
  active: 0,
  backlog: 1,
  retired: 2,
};

function isHelperRole(thread: Thread): boolean {
  return thread.role?.kind === 'reviewer' || thread.role?.kind === 'memory';
}

/** A brief follows its owner's chain first. A whole warp needs an active root
 * with structural evidence, even if there is only one thread. */
export function findWarpCaptain(
  warpId: string,
  owner: Thread | undefined,
  threads: readonly Thread[],
): Thread | undefined {
  const nonDeleted = threads.filter(
    (thread) => thread.warp === warpId && !thread.deleted && !isHelperRole(thread),
  );
  if (nonDeleted.length === 0) return undefined;
  const nonRetired = nonDeleted.filter((thread) => thread.placement !== 'retired');
  const pool = nonRetired.length > 0 ? nonRetired : nonDeleted;
  const byId = new Map(pool.map((thread) => [thread.id, thread]));
  if (!owner && byId.size !== pool.length) return undefined;

  // Walk up the owner's in-warp authority chain (`reportsTo`, then `parent`) with cycle detection.
  if (owner && byId.has(owner.id)) {
    let current = owner;
    const visited = new Set<string>([owner.id]);
    let climbed = false;
    while (true) {
      const nextId =
        current.reportsTo && byId.has(current.reportsTo)
          ? current.reportsTo
          : current.parent && byId.has(current.parent)
            ? current.parent
            : undefined;
      if (!nextId || visited.has(nextId)) break;
      visited.add(nextId);
      current = byId.get(nextId)!;
      climbed = true;
    }
    if (climbed) return current;
  }

  const reportCounts = new Map<string, number>();
  const childCounts = new Map<string, number>();
  for (const thread of pool) {
    if (thread.reportsTo && thread.reportsTo !== thread.id && byId.has(thread.reportsTo)) {
      reportCounts.set(thread.reportsTo, (reportCounts.get(thread.reportsTo) ?? 0) + 1);
    }
    if (thread.parent && thread.parent !== thread.id && byId.has(thread.parent)) {
      childCounts.set(thread.parent, (childCounts.get(thread.parent) ?? 0) + 1);
    }
  }
  const hasInWarpSuperior = (thread: Thread) =>
    Boolean(
      (thread.reportsTo && thread.reportsTo !== thread.id && byId.has(thread.reportsTo)) ||
      (thread.parent && thread.parent !== thread.id && byId.has(thread.parent)),
    );
  const hasLeadershipSignal = (thread: Thread) =>
    (reportCounts.get(thread.id) ?? 0) > 0 ||
    (childCounts.get(thread.id) ?? 0) > 0 ||
    Boolean(thread.delegate || thread.persistent);

  const ranked = [...pool].sort((a, b) => {
    const placementDiff = placementRank[a.placement] - placementRank[b.placement];
    if (placementDiff !== 0) return placementDiff;
    const rootDiff = Number(hasInWarpSuperior(a)) - Number(hasInWarpSuperior(b));
    if (rootDiff !== 0) return rootDiff;
    const signalDiff = Number(hasLeadershipSignal(b)) - Number(hasLeadershipSignal(a));
    if (signalDiff !== 0) return signalDiff;
    const totalA = (reportCounts.get(a.id) ?? 0) + (childCounts.get(a.id) ?? 0);
    const totalB = (reportCounts.get(b.id) ?? 0) + (childCounts.get(b.id) ?? 0);
    if (totalB !== totalA) return totalB - totalA;
    const reportsDiff = (reportCounts.get(b.id) ?? 0) - (reportCounts.get(a.id) ?? 0);
    if (reportsDiff !== 0) return reportsDiff;
    const delegateDiff = Number(Boolean(b.delegate)) - Number(Boolean(a.delegate));
    if (delegateDiff !== 0) return delegateDiff;
    const standingDiff = Number(Boolean(b.persistent)) - Number(Boolean(a.persistent));
    if (standingDiff !== 0) return standingDiff;
    return a.position - b.position || a.id.localeCompare(b.id);
  });
  const top = ranked[0];
  if (!top) return undefined;
  if (
    !owner &&
    (top.placement !== 'active' ||
      hasInWarpSuperior(top) ||
      pool.some((t) => t.delegate && !hasInWarpSuperior(t)))
  )
    return undefined;
  if ((!owner || pool.length > 1) && !hasLeadershipSignal(top)) return undefined;
  return top;
}
