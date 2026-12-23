import {
  useEffect,
  useEffectEvent,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from 'react';
import {
  briefArchived,
  briefUnread,
  setBriefState,
  setBriefStates,
  useBriefState,
  type BriefTarget,
} from './briefState';
import { briefDownloads } from './briefDownload';
import { BriefDownloadButton } from './BriefDownloadButton';
import { FileList, type FileColumn } from './FileList';
import {
  cancelPrefetchSource,
  prefetchBriefs,
  useBriefSearchBodies,
  type PlanIndex,
  type PrefetchCandidate,
} from './planStore';
import { Timestamp } from './Timestamp';
import type { PlanSummary } from './types';
import { warpAccent } from './warpStyle';

export type BriefFilter = 'all' | 'unread' | 'archived';

const EMPTY_SELECTED_KEYS: ReadonlySet<string> = new Set();

/**
 * Gmail-style list of briefs in `index`: clicking a row opens the brief in-place
 * inside the Briefs tab, checkboxes support bulk Archive/Unarchive and Mark
 * read/unread, and inline row icons support Archive, Download, Link to chat,
 * and Open in new tab.
 */
export function BriefList({
  index,
  error,
  retry,
  threadId,
  hidden,
  open,
  openInNewTab,
  referenceBrief,
  fail,
}: {
  index?: PlanIndex;
  error: string;
  retry(): void;
  threadId: string;
  /** Hides the list while an in-place brief is open so filter, search, sort, and scroll survive Back. */
  hidden?: boolean;
  open(brief: PlanSummary, orderedIds: readonly string[]): void;
  openInNewTab?(brief: PlanSummary, orderedIds: readonly string[]): void;
  referenceBrief?(brief: PlanSummary): void;
  fail?(error: unknown): void;
}) {
  const briefStateVersion = useBriefState();
  const searchSource = useId();
  const [all, setAll] = useState(true);
  const [filter, setFilter] = useState<BriefFilter>('all');
  const [lastActiveFilter, setLastActiveFilter] = useState<'all' | 'unread'>('all');
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(() => new Set());
  const [searchQuery, setSearchQuery] = useState('');
  const listRef = useRef<HTMLElement>(null);
  const restoreFocus = () => {
    const root = listRef.current;
    if (!root) return;
    const focusTarget = () => {
      const selectAll = root.querySelector<HTMLInputElement>(
        'input[aria-label="Select all"]:not(:disabled)',
      );
      if (selectAll) {
        selectAll.focus();
        return;
      }
      const activeControl =
        root.querySelector<HTMLElement>(
          '.brief-filters button[aria-pressed="true"], button.brief-archive-toggle[aria-pressed="true"]',
        ) ?? root.querySelector<HTMLElement>('input[type="search"]');
      activeControl?.focus();
    };
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(focusTarget);
    else focusTarget();
  };
  const threads = new Map(index?.threads.map((thread) => [thread.id, thread]));
  const warps = new Map(index?.warps.map((warp) => [warp.id, warp]));
  const warpOf = (brief: PlanSummary) => warps.get(threads.get(brief.threadId)?.warp ?? '');
  const owner = (brief: PlanSummary) => threads.get(brief.threadId)?.title ?? '';
  const targetOf = (brief: PlanSummary): BriefTarget => {
    const host = brief.host ?? threads.get(brief.threadId)?.host;
    return host ? { ...brief, host } : brief;
  };
  const updateState = (brief: PlanSummary, patch: { unread?: boolean; archived?: boolean }) => {
    void setBriefState(targetOf(brief), patch).catch((err) => fail?.(err));
  };
  const scopedBriefs = useMemo(
    () =>
      index?.plans.filter((plan) => plan.kind === 'brief' && (all || plan.threadId === threadId)) ??
      [],
    [index?.plans, all, threadId],
  );
  const scoped = useMemo(() => {
    void briefStateVersion;
    return scopedBriefs.map((brief) => ({
      brief,
      unread: briefUnread(brief),
      archived: briefArchived(brief),
    }));
  }, [scopedBriefs, briefStateVersion]);
  let activeCount = 0;
  let unreadCount = 0;
  let archivedCount = 0;
  for (const item of scoped) {
    if (item.archived) archivedCount++;
    else {
      activeCount++;
      if (item.unread) unreadCount++;
    }
  }
  const rows = useMemo(
    () =>
      scoped.filter((item) => {
        if (filter === 'archived') return item.archived;
        if (item.archived) return false;
        return filter === 'unread' ? item.unread : true;
      }),
    [scoped, filter],
  );
  const searchActive = !hidden && Boolean(searchQuery);
  const { bodies: bodyTextById, recovery: bodyRecovery } = useBriefSearchBodies(
    scopedBriefs,
    searchActive,
  );
  const enqueuedRevisionsRef = useRef<Map<string, string>>(new Map());
  const searchPrefetchActiveRef = useRef(false);
  const lastRecoveryRef = useRef(bodyRecovery);
  const lastScopeRef = useRef('');
  const queueMissingBodies = useEffectEvent((reprioritize: boolean) => {
    const targets: PrefetchCandidate[] = [];
    const enqueued = enqueuedRevisionsRef.current;
    const currentIds = new Set<string>();
    for (const { brief } of rows) {
      currentIds.add(brief.id);
      const indexed = bodyTextById.get(brief.id);
      if (indexed && indexed.revision >= brief.revision) continue;
      const token = `${brief.revision}:${brief.threadId}`;
      if (!reprioritize && enqueued.get(brief.id) === token) continue;
      enqueued.set(brief.id, token);
      targets.push({
        id: brief.id,
        revision: brief.revision,
        threadId: brief.threadId,
        allowLegacyFallback: true,
      });
    }
    for (const id of enqueued.keys()) {
      if (!currentIds.has(id)) enqueued.delete(id);
    }
    if (targets.length > 0) {
      searchPrefetchActiveRef.current = true;
      prefetchBriefs(targets, searchSource);
    }
  });
  useEffect(() => {
    if (!searchActive) {
      enqueuedRevisionsRef.current.clear();
      lastScopeRef.current = '';
      if (searchPrefetchActiveRef.current) {
        searchPrefetchActiveRef.current = false;
        cancelPrefetchSource(searchSource);
      }
      return;
    }
    const scope = `${filter}:${all ? 1 : 0}:${threadId}`;
    const reprioritize = lastScopeRef.current !== '' && lastScopeRef.current !== scope;
    const recovered = lastRecoveryRef.current !== bodyRecovery;
    lastScopeRef.current = scope;
    lastRecoveryRef.current = bodyRecovery;
    if (recovered) enqueuedRevisionsRef.current.clear();
    queueMissingBodies(reprioritize);
  }, [searchActive, rows, bodyRecovery, filter, all, threadId, searchSource]);
  useEffect(
    () => () => {
      enqueuedRevisionsRef.current.clear();
      if (searchPrefetchActiveRef.current) {
        searchPrefetchActiveRef.current = false;
        cancelPrefetchSource(searchSource);
      }
    },
    [searchSource],
  );
  type BriefRow = (typeof scoped)[number];
  // Intersect selection with currently visible rows so switching filters or thread scope
  // can never bulk-mutate hidden briefs.
  const selectedVisibleKeys = useMemo(() => {
    if (selectedIds.size === 0) return EMPTY_SELECTED_KEYS;
    const visible = new Set<string>();
    for (const item of rows) {
      if (selectedIds.has(item.brief.id)) visible.add(item.brief.id);
    }
    return visible;
  }, [rows, selectedIds]);
  const selectFilter = (next: BriefFilter) => {
    if (next !== 'archived') setLastActiveFilter(next);
    setFilter(next);
    setSelectedIds(new Set());
  };
  const toggleRowSelection = ({ brief }: BriefRow) => {
    setSelectedIds((current) => {
      const next = new Set(current);
      if (next.has(brief.id)) next.delete(brief.id);
      else next.add(brief.id);
      return next;
    });
  };
  const toggleAllVisible = (visibleRows: readonly BriefRow[], checked: boolean) => {
    setSelectedIds((current) => {
      const next = new Set(current);
      for (const { brief } of visibleRows) {
        if (checked) next.add(brief.id);
        else next.delete(brief.id);
      }
      return next;
    });
  };
  const bulkUpdate = (
    targets: readonly BriefRow[],
    patch: { unread?: boolean; archived?: boolean },
  ) => {
    const toUpdate: BriefTarget[] = [];
    for (const item of targets) {
      const needsUnread = patch.unread !== undefined && item.unread !== patch.unread;
      const needsArchived = patch.archived !== undefined && item.archived !== patch.archived;
      if (needsUnread || needsArchived) toUpdate.push(targetOf(item.brief));
    }
    if (toUpdate.length > 0) {
      void setBriefStates(toUpdate, patch).catch((err) => fail?.(err));
    }
    setSelectedIds(new Set());
    restoreFocus();
  };
  const columns: FileColumn<BriefRow>[] = [
    {
      id: 'warp',
      label: 'Warp',
      width: '104px',
      value: ({ brief }) => warpOf(brief)?.name,
      cell: ({ brief }) => {
        const warp = warpOf(brief);
        return warp ? (
          <span
            className="warp-tag"
            title={warp.name}
            style={{ '--warp': warpAccent(warp) } as CSSProperties}
          >
            {warp.name}
          </span>
        ) : (
          <span className="muted" title="No warp">
            —
          </span>
        );
      },
    },
    {
      id: 'thread',
      label: 'Thread',
      width: '116px',
      value: ({ brief }) => owner(brief) || undefined,
      cell: ({ brief, unread }) => {
        const name = owner(brief);
        return name ? (
          <span className={`brief-thread${unread ? ' is-unread' : ''}`} title={name}>
            {name}
          </span>
        ) : (
          <span className="muted" title="Unknown thread">
            —
          </span>
        );
      },
    },
    {
      id: 'title',
      label: 'Title',
      value: ({ brief }) => brief.title,
      cell: ({ brief, unread }) => {
        const subtitle = [brief.summary, owner(brief)].filter(Boolean).join('\n');
        return (
          <span className="brief-title-cell" title={subtitle || brief.title}>
            {unread && <span className="brief-unread-dot" aria-hidden="true" />}
            <span className={`brief-title${unread ? ' is-unread' : ''}`}>{brief.title}</span>
          </span>
        );
      },
    },
    {
      id: 'at',
      label: 'Time',
      width: '124px',
      descending: true,
      value: ({ brief }) => {
        const parsed = Date.parse(brief.at);
        return Number.isFinite(parsed) ? parsed : brief.at;
      },
      cell: ({ brief }) => <Timestamp at={brief.at} format="datetime" />,
    },
  ];
  const activeFilters: Array<{ id: 'all' | 'unread'; label: string; count: number }> = [
    { id: 'all', label: 'All', count: activeCount },
    { id: 'unread', label: 'Unread', count: unreadCount },
  ];
  const actionCount = 2 + (referenceBrief ? 1 : 0) + (openInNewTab ? 1 : 0);
  return (
    <section
      ref={listRef}
      className="document-body brief-list"
      aria-label="Briefs list"
      hidden={hidden}
    >
      <header className="index-heading">
        <div>
          <h1>
            <svg className="brief-index-icon" viewBox="0 0 20 20" aria-hidden="true">
              <path d="M5 2h7l3 3v13H5z M8 8h4 M8 11h4 M8 14h2" />
            </svg>
            Briefs
          </h1>
        </div>
      </header>
      {error && (
        <div className="plan-load-error" role="alert">
          <p>Couldn't load the briefs list: {error}</p>
          <button type="button" onClick={retry}>
            Retry
          </button>
        </div>
      )}
      {!!index?.unreachable?.length && (
        <p className="muted" role="status">
          {index.unreachable.map((host) => (
            <span key={host.name} title={host.error}>
              {host.name} unreachable; its briefs are not listed.{' '}
            </span>
          ))}
          <button type="button" onClick={retry}>
            Retry
          </button>
        </p>
      )}
      {!index && !error && <p role="status">Loading briefs…</p>}
      {index && (
        <FileList
          label="Briefs"
          hidden={hidden}
          rows={rows}
          columns={columns}
          preferenceKey="river-pilot-brief-hidden-columns"
          defaultSort="at"
          rowKey={({ brief }) => brief.id}
          rowLabel={({ brief, unread }) => (unread ? `${brief.title} (unread)` : brief.title)}
          rowClassName={({ brief, unread }) => {
            const classes: string[] = [];
            if (unread) classes.push('brief-unread');
            if (selectedVisibleKeys.has(brief.id)) classes.push('brief-selected');
            return classes.length ? classes.join(' ') : undefined;
          }}
          searchText={({ brief }) =>
            [brief.title, brief.summary, owner(brief), warpOf(brief)?.name].join(' ')
          }
          bodySearchLower={({ brief }) => {
            const indexed = bodyTextById.get(brief.id);
            return indexed && indexed.revision >= brief.revision ? indexed.lower : undefined;
          }}
          onQueryChange={setSearchQuery}
          open={({ brief }, ordered, options) => {
            const ids = ordered.map((entry) => entry.brief.id);
            if (options?.newTab && openInNewTab) {
              openInNewTab(brief, ids);
              return;
            }
            open(brief, ids);
          }}
          selection={{
            selectedKeys: selectedVisibleKeys,
            onToggle: toggleRowSelection,
            onToggleAll: toggleAllVisible,
            bar: (visibleSelected) => {
              const hasUnread = visibleSelected.some((item) => item.unread);
              const hasRead = visibleSelected.some((item) => !item.unread);
              return (
                <div
                  className="brief-bulk-actions"
                  role="group"
                  aria-label="Selected brief actions"
                >
                  <span className="brief-bulk-count">{visibleSelected.length} selected</span>
                  <button
                    type="button"
                    className="brief-bulk-button"
                    onClick={() => bulkUpdate(visibleSelected, { archived: filter !== 'archived' })}
                  >
                    {filter === 'archived' ? 'Unarchive' : 'Archive'}
                  </button>
                  {hasUnread && (
                    <button
                      type="button"
                      className="brief-bulk-button"
                      onClick={() => bulkUpdate(visibleSelected, { unread: false })}
                    >
                      Mark read
                    </button>
                  )}
                  {hasRead && (
                    <button
                      type="button"
                      className="brief-bulk-button"
                      onClick={() => bulkUpdate(visibleSelected, { unread: true })}
                    >
                      Mark unread
                    </button>
                  )}
                  <button
                    type="button"
                    className="brief-bulk-clear"
                    aria-label="Clear selection"
                    title="Clear selection"
                    onClick={() => {
                      setSelectedIds(new Set());
                      restoreFocus();
                    }}
                  >
                    Clear
                  </button>
                </div>
              );
            },
          }}
          actionsWidth={`${actionCount * 26 + 8}px`}
          actions={({ brief, archived }, ordered) => (
            <div className="brief-row-actions">
              <button
                type="button"
                className={`brief-row-icon${archived ? ' active' : ''}`}
                aria-label={archived ? `Unarchive ${brief.title}` : `Archive ${brief.title}`}
                title={archived ? 'Unarchive' : 'Archive'}
                onClick={() => updateState(brief, { archived: !archived })}
              >
                <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                  <path
                    d="M2.5 3.5h11v2.4h-11V3.5Zm1 2.4h9v6.6a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1V5.9Z"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.35"
                    strokeLinejoin="round"
                  />
                  <path
                    d={archived ? 'M8 11.4V7.8m0 0-1.6 1.6M8 7.8l1.6 1.6' : 'M6.3 8.8h3.4'}
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.35"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </button>
              <BriefDownloadButton
                className="brief-row-icon"
                label={`Download ${brief.title}`}
                downloads={(anchor) =>
                  briefDownloads(brief, threads.get(brief.threadId), anchor, fail)
                }
              />
              {referenceBrief && (
                <button
                  type="button"
                  className="brief-row-icon"
                  aria-label={`Link ${brief.title} to chat`}
                  title="Link to chat"
                  onClick={() => referenceBrief(brief)}
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                    <path
                      d="M6.6 9.4 9.4 6.6m-4.2.5-1.3 1.3a2.2 2.2 0 1 0 3.1 3.1l1.3-1.3m-.6-5.3L9 3.6a2.2 2.2 0 1 1 3.1 3.1l-1.3 1.3"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.35"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
              )}
              {openInNewTab && (
                <button
                  type="button"
                  className="brief-row-icon"
                  aria-label={`Open ${brief.title} in new tab`}
                  title="Open in new tab"
                  onClick={() =>
                    openInNewTab(
                      brief,
                      ordered.map((entry) => entry.brief.id),
                    )
                  }
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                    <path
                      d="M9.5 2.5h4v4M13.3 2.7 7.8 8.2M12.5 8.8v3.7a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1h3.7"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.35"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
              )}
            </div>
          )}
          toolbar={
            <>
              <div className="brief-filters" role="group" aria-label="Brief filter">
                {activeFilters.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className={filter === item.id ? 'active' : undefined}
                    aria-pressed={filter === item.id}
                    onClick={() => selectFilter(item.id)}
                  >
                    {item.label}
                    {item.count > 0 && <span className="brief-filter-count">{item.count}</span>}
                  </button>
                ))}
              </div>
              <button
                type="button"
                className={`brief-archive-toggle${filter === 'archived' ? ' active' : ''}`}
                aria-pressed={filter === 'archived'}
                onClick={() => selectFilter(filter === 'archived' ? lastActiveFilter : 'archived')}
              >
                Archived
                {archivedCount > 0 && <span className="brief-filter-count">{archivedCount}</span>}
              </button>
              <label className="checkbox">
                <input
                  type="checkbox"
                  checked={all}
                  onChange={() => {
                    setAll(!all);
                    setSelectedIds(new Set());
                  }}
                />
                All threads
              </label>
            </>
          }
          empty={
            filter === 'unread'
              ? 'No unread briefs.'
              : filter === 'archived'
                ? 'No archived briefs.'
                : all
                  ? 'No briefs yet.'
                  : 'This thread has no briefs.'
          }
        />
      )}
    </section>
  );
}
