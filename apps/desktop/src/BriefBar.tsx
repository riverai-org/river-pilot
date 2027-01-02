import type { CSSProperties } from 'react';
import type { MenuAction } from './ActionMenu';
import { BriefDownloadButton } from './BriefDownloadButton';
import { briefArchived, useBriefState } from './briefState';
import { ShareTrigger } from './SharePopover';
import { Timestamp } from './Timestamp';
import type { Artifact, PlanSummary, Thread, Warp } from './types';
import { warpAccent } from './warpStyle';
import { workspacePath } from './workspace';

export { findWarpCaptain } from './warpCaptain';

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
  onReference?(): void;
  /** The ways to save the brief to a file this computer's user chooses; `anchor` is the button. */
  downloads?(anchor: HTMLElement | null): MenuAction[];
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
 * downloads it, archives/unarchives, or moves an in-place brief to its own
 * workspace tab.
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
  onReference,
  downloads,
  onToggleArchive,
  onMoveToNewTab,
  viewSlot,
}: BriefBarProps) {
  useBriefState();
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
        {brief && downloads && (
          <BriefDownloadButton className="brief-bar-icon" downloads={downloads} />
        )}
        {brief && (
          <ShareTrigger
            host={brief.host ?? owner?.host}
            threadId={brief.threadId}
            threadFlags={owner?.flags}
            disabledReason={
              owner?.deleted
                ? 'Deleted threads cannot be shared'
                : brief.threadId && !owner
                  ? 'Waiting for thread details before sharing'
                  : undefined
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
