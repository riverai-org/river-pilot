import { useContext, type CSSProperties } from 'react';
import { briefArchived, useBriefState } from './briefState';
import { KeyConfig, label as keyLabel } from './keys';
import { ShareTrigger } from './SharePopover';
import { Timestamp } from './Timestamp';
import type { Artifact, PlanSummary, Thread, Warp } from './types';
import { warpAccent } from './warpStyle';
import { workspacePath } from './workspace';

const placementRank: Record<Thread['placement'], number> = {
  active: 0,
  backlog: 1,
  retired: 2,
};

function isHelperRole(thread: Thread): boolean {
  return thread.role?.kind === 'reviewer' || thread.role?.kind === 'memory';
}

/**
 * Resolves the captain (coordinating thread) of `warpId` from structured thread
 * relationships alone: walks the owner's active in-warp `reportsTo`/`parent`
 * authority chain to its root, otherwise ranks in-warp roots by active direct
 * reports/children and standing role. Returns `undefined` when multiple threads
 * share a warp with no structural leadership signal.
 */
export function findWarpCaptain(
  warpId: string,
  owner: Thread,
  threads: readonly Thread[],
): Thread | undefined {
  const nonDeleted = threads.filter(
    (thread) => thread.warp === warpId && !thread.deleted && !isHelperRole(thread),
  );
  if (nonDeleted.length === 0) return undefined;
  const nonRetired = nonDeleted.filter((thread) => thread.placement !== 'retired');
  const pool = nonRetired.length > 0 ? nonRetired : nonDeleted;
  const byId = new Map(pool.map((thread) => [thread.id, thread]));

  // Walk up the owner's in-warp authority chain (`reportsTo`, then `parent`) with cycle detection.
  if (byId.has(owner.id)) {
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
    const standingDiff =
      Number(Boolean(b.delegate || b.persistent)) - Number(Boolean(a.delegate || a.persistent));
    if (standingDiff !== 0) return standingDiff;
    return a.position - b.position || a.id.localeCompare(b.id);
  });
  const top = ranked[0];
  if (!top) return undefined;
  if (pool.length > 1 && !hasLeadershipSignal(top)) return undefined;
  return top;
}

export type BriefBarDocument = Pick<
  Artifact | PlanSummary,
  'id' | 'threadId' | 'host' | 'title' | 'at' | 'revision' | 'unread' | 'archived'
>;

export interface BriefBarProps {
  /** Brief metadata from the loaded artifact or its summary; absent only for an unindexed cold link. */
  brief?: BriefBarDocument;
  owner?: Thread;
  warp?: Warp;
  warpCaptain?: Thread;
  /** Shown only when reading in-place inside the main Briefs tab to return to the inbox list. */
  onBack?(): void;
  /** Shown on specific standalone brief tabs to switch to the main Briefs tab. */
  onOpenBriefsTab?(): void;
  previous?: PlanSummary;
  next?: PlanSummary;
  position?: { index: number; total: number };
  onStep?(target: PlanSummary): void;
  onOpenOwner?(): void;
  onOpenWarpCaptain?(): void;
  onFind?(): void;
  onReference?(): void;
  onToggleArchive?(archived: boolean): void;
  /** Shown when reading in-place inside the Briefs tab to move the brief into its own tab. */
  onMoveToNewTab?(): void;
  /** Receives the element, left of the icons, that the brief's view toggle portals into. */
  viewSlot?(element: HTMLDivElement | null): void;
}

/**
 * Gmail-style icon toolbar above an open brief: returns to the Briefs list
 * (in-place) or jumps to the main Briefs tab (standalone tab), steps through
 * neighboring briefs (main Briefs tab only), jumps chat to the generating
 * thread or warp captain without closing the brief, links the brief to chat,
 * archives/unarchives, or moves an in-place brief to its own workspace tab.
 */
export function BriefBar({
  brief,
  owner,
  warp,
  warpCaptain,
  onBack,
  onOpenBriefsTab,
  previous,
  next,
  position,
  onStep,
  onOpenOwner,
  onOpenWarpCaptain,
  onFind,
  onReference,
  onToggleArchive,
  onMoveToNewTab,
  viewSlot,
}: BriefBarProps) {
  useBriefState();
  const keys = useContext(KeyConfig);
  const findShortcut = keyLabel(keys, 'find_in_chat');
  const archived = brief ? briefArchived(brief) : false;
  const hasMeta = Boolean(warp || (owner && onOpenOwner) || brief?.at);
  return (
    <div className="brief-bar" role="toolbar" aria-label="Brief controls">
      <div className="brief-bar-nav">
        {onBack && (
          <button
            type="button"
            className="brief-bar-icon"
            aria-label="Back to briefs"
            title="Back to briefs"
            onClick={onBack}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M12.5 8H3.8m0 0 3.7-3.7M3.8 8l3.7 3.7"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
        )}
        {!onBack && onOpenBriefsTab && (
          <button
            type="button"
            className="brief-bar-icon"
            aria-label="Go to Briefs"
            title="Go to Briefs"
            onClick={onOpenBriefsTab}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M2.5 4h11M2.5 8h11M2.5 12h7.5"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
              />
            </svg>
          </button>
        )}
        {onStep && position && position.total > 1 && (
          <div className="brief-bar-pager" role="group" aria-label="Browse briefs">
            <button
              type="button"
              className="brief-bar-icon"
              aria-label="Previous brief"
              disabled={!previous}
              title={previous ? `Previous brief ([): ${previous.title}` : 'No newer brief'}
              onClick={() => previous && onStep(previous)}
            >
              <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                <path
                  d="M10 3 5 8l5 5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
            <span className="brief-bar-position" aria-live="polite">
              {position.index + 1} / {position.total}
            </span>
            <button
              type="button"
              className="brief-bar-icon"
              aria-label="Next brief"
              disabled={!next}
              title={next ? `Next brief (]): ${next.title}` : 'No older brief'}
              onClick={() => next && onStep(next)}
            >
              <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                <path
                  d="m6 3 5 5-5 5"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </button>
          </div>
        )}
      </div>
      {brief?.title && (
        <span className="brief-bar-title" title={brief.title}>
          {brief.title}
        </span>
      )}
      {hasMeta && (
        <div className="brief-bar-meta">
          {warp &&
            (warpCaptain && onOpenWarpCaptain ? (
              <button
                type="button"
                className="warp-tag brief-bar-warp"
                title={`Open ${warp.name} captain: ${warpCaptain.title}`}
                aria-label={`Open ${warp.name} captain: ${warpCaptain.title}`}
                style={{ '--warp': warpAccent(warp) } as CSSProperties}
                onClick={onOpenWarpCaptain}
              >
                <span>{warp.name}</span>
              </button>
            ) : (
              <span
                className="warp-tag"
                title={warp.name}
                style={{ '--warp': warpAccent(warp) } as CSSProperties}
              >
                {warp.name}
              </span>
            ))}
          {owner && onOpenOwner && (
            <button
              type="button"
              className="brief-bar-owner"
              title={`Open thread in chat: ${owner.title}`}
              onClick={onOpenOwner}
            >
              <span>{owner.title}</span>
              <span aria-hidden="true">↗</span>
            </button>
          )}
          {owner && onOpenOwner && brief?.at && (
            <span className="brief-bar-sep" aria-hidden="true">
              ·
            </span>
          )}
          {brief?.at && (
            <span className="brief-bar-time">
              <Timestamp at={brief.at} format="datetime" />
            </span>
          )}
        </div>
      )}
      <div className="brief-bar-actions">
        <div className="brief-bar-view" ref={viewSlot} />
        {onFind && (
          <button
            type="button"
            className="brief-bar-icon"
            aria-label="Find in brief"
            title={findShortcut ? `Find in brief (${findShortcut})` : 'Find in brief'}
            onClick={onFind}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <circle cx="7" cy="7" r="4.25" fill="none" stroke="currentColor" strokeWidth="1.4" />
              <path
                d="m10.3 10.3 3.2 3.2"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
              />
            </svg>
          </button>
        )}
        {onReference && (
          <button
            type="button"
            className="brief-bar-icon"
            aria-label="Link to chat"
            title="Link to chat"
            onClick={onReference}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M6.6 9.4 9.4 6.6m-4.2.5-1.3 1.3a2.2 2.2 0 1 0 3.1 3.1l1.3-1.3m-.6-5.3L9 3.6a2.2 2.2 0 1 1 3.1 3.1l-1.3 1.3"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
        )}
        {brief && (
          <ShareTrigger
            host={brief.host ?? owner?.host}
            threadId={brief.threadId}
            threadFlags={owner?.flags}
            disabledReason={
              brief.threadId && !owner ? 'Waiting for thread details before sharing' : undefined
            }
            targetKind="brief"
            targetRef={brief.id}
            cwd={owner ? workspacePath(owner) : undefined}
            title={brief.title}
            buttonClassName="brief-bar-icon"
          />
        )}
        {brief && onToggleArchive && (
          <button
            type="button"
            className={`brief-bar-icon${archived ? ' active' : ''}`}
            aria-label={archived ? 'Unarchive' : 'Archive'}
            title={archived ? 'Unarchive' : 'Archive'}
            onClick={() => onToggleArchive(!archived)}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M2.5 3.5h11v2.4h-11V3.5Zm1 2.4h9v6.6a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1V5.9Z"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinejoin="round"
              />
              <path
                d={archived ? 'M8 11.4V7.8m0 0-1.6 1.6M8 7.8l1.6 1.6' : 'M6.3 8.8h3.4'}
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
        )}
        {onMoveToNewTab && (
          <button
            type="button"
            className="brief-bar-icon"
            aria-label="Move to new tab"
            title="Move to new tab"
            onClick={onMoveToNewTab}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M9.5 2.5h4v4M13.3 2.7 7.8 8.2M12.5 8.8v3.7a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1h3.7"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </svg>
          </button>
        )}
      </div>
    </div>
  );
}
