import {
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
} from 'react';
import { workflow } from './api';
import { copyText } from './clipboard';
import { RepoUrls, useListedRepositories } from './githubRepositories';
import { DaemonCapabilities, OpenBrowserTab } from './hooks';
import { isExternalBrowserClick } from './keys';
import {
  countPrFilters,
  filterPrEntries,
  formatShortAge,
  hydrateThreadPrUrls,
  isSafeHttpUrl,
  MAX_PR_LIMIT,
  PR_LIMIT_STEP,
  prVisualState,
  refreshThreadPrs,
  useThreadPrs,
  type MentionedPullRequest,
  type PrStateFilter,
  type PrVisualState,
  type ThreadPrEntry,
} from './mentionedPrs';
import { openLink } from './openLink';
import { prMergeTokens } from './prMergeTokens';
import { CopyValue, refreshDetailsNow } from './ThreadHeader';
import { showToast } from './Toast';
import type { Thread, ThreadDetails } from './types';
import './thread-prs.css';

function PrStateGlyph({ state }: { state: PrVisualState }) {
  return (
    <span className={`thread-prs-ico ${state}`} aria-hidden="true">
      {state === 'merged' ? (
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <circle cx="4.5" cy="3.5" r="1.75" />
          <circle cx="4.5" cy="12.5" r="1.75" />
          <circle cx="11.5" cy="11.5" r="1.75" />
          <path d="M4.5 5.25v5.5M4.5 5.5c0 3 2.5 5 5.25 5.8" />
        </svg>
      ) : state === 'closed' ? (
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <circle cx="4.5" cy="3.5" r="1.75" />
          <circle cx="4.5" cy="12.5" r="1.75" />
          <circle cx="11.5" cy="12.5" r="1.75" />
          <path d="M4.5 5.25v5.5M11.5 7.5v3.25M9.5 2.5l4 4M13.5 2.5l-4 4" />
        </svg>
      ) : state === 'draft' ? (
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <circle cx="4.5" cy="3.5" r="1.75" />
          <circle cx="4.5" cy="12.5" r="1.75" />
          <circle cx="11.5" cy="12.5" r="1.75" />
          <path d="M4.5 5.25v5.5M11.5 3.5v.01M11.5 6.5v.01M11.5 9v.01" />
        </svg>
      ) : (
        <svg
          viewBox="0 0 16 16"
          width="14"
          height="14"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <circle cx="4.5" cy="3.5" r="1.75" />
          <circle cx="4.5" cy="12.5" r="1.75" />
          <circle cx="11.5" cy="12.5" r="1.75" />
          <path d="M4.5 5.25v5.5M11.5 10.75V6a2 2 0 0 0-2-2H8M9.5 2.5 8 4l1.5 1.5" />
        </svg>
      )}
    </span>
  );
}

function ExternalIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M6.5 3.5H3.75A1.25 1.25 0 0 0 2.5 4.75v7.5A1.25 1.25 0 0 0 3.75 13.5h7.5a1.25 1.25 0 0 0 1.25-1.25V9.5M9.5 2.5h4v4M13.25 2.75 7.5 8.5" />
    </svg>
  );
}

function JumpIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3 5.5h7.5a2.5 2.5 0 0 1 0 5H6.5M5.5 3 3 5.5 5.5 8" />
    </svg>
  );
}

function CopyIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      aria-hidden="true"
    >
      <rect x="5" y="5" width="8" height="8" rx="1.5" />
      <path d="M3 11V3.5A1.5 1.5 0 0 1 4.5 2H11" strokeLinecap="round" />
    </svg>
  );
}

function RefreshIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M13 8a5 5 0 1 1-1.3-3.4M13 2.5v2.6h-2.6" />
    </svg>
  );
}

function repoSlug(url: string | undefined): string {
  if (!url) return '';
  return url
    .replace(/^https:\/\/github\.com\//i, '')
    .replace(/\/+$/, '')
    .toLowerCase();
}

function rowPill(entry: ThreadPrEntry, nowMs: number): { tone: string; label: string } {
  const pr = entry.pr;
  if (!pr) {
    return entry.hydrating
      ? { tone: 'unknown', label: 'Loading…' }
      : entry.unavailable
        ? { tone: 'unknown', label: 'Status unavailable' }
        : { tone: 'unknown', label: 'Mentioned' };
  }
  if (pr.state === 'MERGED') {
    const ago = formatShortAge(pr.mergedAt ?? undefined, nowMs);
    return { tone: 'merged', label: ago ? `Merged ${ago}` : 'Merged' };
  }
  if (pr.state === 'CLOSED') {
    const ago = formatShortAge(pr.closedAt ?? undefined, nowMs);
    return { tone: 'closed', label: ago ? `Closed ${ago}` : 'Closed' };
  }
  if (pr.isDraft) return { tone: 'draft', label: 'Draft' };
  if (pr.checks === 'failed') {
    const count = pr.checkDetails?.filter((c) => c.state === 'failed').length ?? 0;
    return { tone: 'failed', label: count ? `${count} failed` : 'Checks failed' };
  }
  if (pr.checks === 'pending') {
    const count = pr.checkDetails?.filter((c) => c.state === 'pending').length ?? 0;
    return { tone: 'pending', label: count ? `${count} pending` : 'Checks pending' };
  }
  if (pr.checks === 'passed') return { tone: 'passed', label: 'Checks passed' };
  return { tone: 'unknown', label: 'Open' };
}

function stateSummary(pr: MentionedPullRequest, nowMs: number): string {
  if (pr.state === 'MERGED') {
    const ago = formatShortAge(pr.mergedAt ?? undefined, nowMs);
    return ago ? `Merged ${ago}` : 'Merged';
  }
  if (pr.state === 'CLOSED') {
    const ago = formatShortAge(pr.closedAt ?? undefined, nowMs);
    return ago ? `Closed ${ago}` : 'Closed without merging';
  }
  const tokens = prMergeTokens(pr).map((token) => token.label);
  if (tokens.length) return tokens.join(' · ');
  return pr.isDraft ? 'Draft' : 'Open';
}

/**
 * Thread PRs side panel: displays all PRs owned by (`attach_pr`) and recently mentioned in
 * the active thread, with inline inspection, multi-mention jump, viewport-scoped lazy
 * hydration, and safe GitHub click-through.
 */
export function ThreadPrsPane({
  thread,
  details,
  active,
  onJumpToMention,
  fail,
}: {
  thread: Thread;
  details?: ThreadDetails;
  active: boolean;
  onJumpToMention?(threadId: string, itemId: string): void;
  fail(error: unknown): void;
}) {
  const capabilities = useContext(DaemonCapabilities);
  const openBrowserTab = useContext(OpenBrowserTab);
  const repoUrls = useContext(RepoUrls);
  const canHydrate = capabilities.includes('pr_preview');
  const canListRepos = capabilities.includes('github_repositories');
  const [nowMs, setNowMs] = useState(Date.now);
  const [filter, setFilter] = useState<PrStateFilter>('all');
  const [selectedUrl, setSelectedUrl] = useState<string>();
  const [mentionState, setMentionState] = useState<{ url: string; index: number }>({
    url: '',
    index: 0,
  });
  const [detachingUrl, setDetachingUrl] = useState<string>();
  const paneRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNowMs(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, [active]);

  // Exclude `lastCheckedAt` so routine background owned-PR polls never churn transcript scans.
  const ownedSig = (details?.prs ?? []).map((p) => `${p.url}:${p.state}:${p.checks}`).join('|');
  const ownedRepoUrls = useMemo(() => {
    const urls = details?.referencePrs ?? (details?.prs ?? []).map((p) => p.url);
    return urls.map((url) => url.replace(/\/pull\/\d+.*$/, ''));
  }, [details?.referencePrs, details?.prs]);
  const knownRepoUrl = repoUrls[thread.id];
  const listedRepos = useListedRepositories(
    [knownRepoUrl, ...ownedRepoUrls],
    canListRepos && active && !thread.provisional,
  );
  const signal = `${thread.status} ${thread.rev} ${ownedSig}`;
  const state = useThreadPrs(thread.id, active && !thread.provisional, signal, listedRepos);
  const data = state.data;

  const counts = useMemo(() => countPrFilters(data), [data]);
  const owned = useMemo(() => filterPrEntries(data?.owned ?? [], filter), [data, filter]);
  const mentioned = useMemo(() => filterPrEntries(data?.mentioned ?? [], filter), [data, filter]);
  const allVisible = useMemo(() => [...owned, ...mentioned], [owned, mentioned]);

  const selected = useMemo(
    () =>
      allVisible.find((entry) => entry.url.toLowerCase() === selectedUrl?.toLowerCase()) ??
      allVisible[0],
    [allVisible, selectedUrl],
  );

  // Viewport-bounded lazy hydration: hydrate only rows currently intersecting the scroll pane.
  const pendingHydrationKey = useMemo(
    () =>
      mentioned
        .filter((e) => !e.pr || e.needsRefresh)
        .map((e) => e.url)
        .join('\n'),
    [mentioned],
  );

  useEffect(() => {
    if (!active || !canHydrate || !pendingHydrationKey) return;
    const pendingUrls = pendingHydrationKey.split('\n');
    if (typeof IntersectionObserver === 'undefined') {
      void hydrateThreadPrUrls(thread.id, pendingUrls, false);
      return;
    }
    const pendingSet = new Set(pendingUrls.map((u) => u.toLowerCase()));
    const observer = new IntersectionObserver(
      (entries) => {
        const visibleUrls: string[] = [];
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const url = entry.target.getAttribute('data-pr-url');
          if (url && pendingSet.has(url.toLowerCase())) {
            visibleUrls.push(url);
            observer.unobserve(entry.target);
          }
        }
        if (visibleUrls.length) {
          void hydrateThreadPrUrls(thread.id, visibleUrls, false);
        }
      },
      { root: paneRef.current, rootMargin: '80px 0px' },
    );
    const nodes =
      listRef.current?.querySelectorAll<HTMLElement>('.thread-prs-row-wrap[data-pr-url]') ?? [];
    for (const node of nodes) {
      const url = node.getAttribute('data-pr-url');
      if (url && pendingSet.has(url.toLowerCase())) observer.observe(node);
    }
    return () => observer.disconnect();
  }, [active, canHydrate, thread.id, pendingHydrationKey, filter, allVisible.length]);

  const mentionIdx =
    selected && mentionState.url === selected.url
      ? Math.min(mentionState.index, Math.max(0, selected.mentions.length - 1))
      : 0;
  const setMentionIdx = (updater: (current: number) => number) => {
    if (!selected) return;
    setMentionState((prev) => {
      const current = prev.url === selected.url ? prev.index : 0;
      return { url: selected.url, index: updater(current) };
    });
  };

  const workspaceSlug = repoSlug(data?.repoUrl);

  const openExternal = (url: string, event?: MouseEvent | KeyboardEvent) => {
    if (!isSafeHttpUrl(url)) return;
    const externalBrowser =
      event && 'metaKey' in event ? isExternalBrowserClick(event.nativeEvent) : false;
    void openLink(url, {
      openBrowserTab,
      externalBrowser,
    }).catch(fail);
  };

  const handleRefresh = () => {
    if (data?.owned.length) {
      void workflow(thread.id, 'refresh_prs', {})
        .then(() => refreshDetailsNow(thread.id))
        .catch(fail);
    }
    refreshThreadPrs(thread.id, {
      limit: state.limit,
      forceHydrate: canHydrate,
      hydrate: canHydrate,
      listed: listedRepos,
    });
  };

  const handleDetach = async (entry: ThreadPrEntry) => {
    if (!entry.owned || detachingUrl) return;
    setDetachingUrl(entry.url);
    try {
      await workflow(thread.id, 'detach_pr', { url: entry.url });
      refreshDetailsNow(thread.id);
      refreshThreadPrs(thread.id, { limit: state.limit, hydrate: false, listed: listedRepos });
    } catch (error) {
      fail(error);
    } finally {
      setDetachingUrl(undefined);
    }
  };

  const handleListKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    // Never hijack Enter/j when focus is on a sibling action button.
    if ((event.target as Element | null)?.closest('button')) return;
    const idx = selected
      ? allVisible.findIndex((item) => item.url.toLowerCase() === selected.url.toLowerCase())
      : -1;
    if (idx < 0) return;

    if (event.key === 'Enter') {
      event.preventDefault();
      openExternal(allVisible[idx].url, event);
      return;
    }
    if ((event.key === 'j' || event.key === 'J') && onJumpToMention) {
      const target = allVisible[idx].mentions[0];
      if (target) {
        event.preventDefault();
        onJumpToMention(thread.id, target.itemId);
      }
      return;
    }
    const nextIdx = {
      ArrowDown: idx + 1,
      ArrowUp: idx - 1,
      Home: 0,
      End: allVisible.length - 1,
    }[event.key];
    if (nextIdx === undefined) return;
    event.preventDefault();
    const clamped = Math.max(0, Math.min(allVisible.length - 1, nextIdx));
    const next = allVisible[clamped];
    setSelectedUrl(next.url);
    const el = listRef.current?.querySelector<HTMLElement>(
      `[role="option"][data-pr-url="${CSS.escape(next.url)}"]`,
    );
    el?.focus();
  };

  if (state.loading && !data) {
    return (
      <div className="thread-prs-pane">
        <p className="muted" role="status">
          Loading pull requests…
        </p>
      </div>
    );
  }

  if (state.failed && !data) {
    return (
      <div className="thread-prs-pane">
        <p className="muted" role="status">
          Pull requests for this thread could not be loaded.
        </p>
        <button type="button" className="thread-prs-more" onClick={handleRefresh}>
          Retry
        </button>
      </div>
    );
  }

  const totalCount = (data?.owned.length ?? 0) + (data?.mentioned.length ?? 0);
  if (totalCount === 0 && !data?.hasMore) {
    return (
      <div className="thread-prs-pane">
        <p className="muted" role="status">
          No pull requests owned or mentioned in this thread yet.
        </p>
      </div>
    );
  }

  const activeMention = selected?.mentions[mentionIdx] ?? selected?.mentions[0];
  const selectedRepoSlug = selected ? `${selected.owner}/${selected.repo}`.toLowerCase() : '';
  const selectedCrossRepo = Boolean(selectedRepoSlug && selectedRepoSlug !== workspaceSlug);
  const selectedPr = selected?.pr;
  const selectedChecks = selectedPr?.checkDetails ?? [];

  const renderRow = (entry: ThreadPrEntry) => {
    const visual = prVisualState(entry);
    const pill = rowPill(entry, nowMs);
    const entrySlug = `${entry.owner}/${entry.repo}`.toLowerCase();
    const crossRepo = Boolean(entrySlug && entrySlug !== workspaceSlug);
    const isSelected = selected?.url.toLowerCase() === entry.url.toLowerCase();
    const latestMention = entry.mentions[0];
    const mentionedAgo = formatShortAge(entry.lastMentionedAt, nowMs);

    return (
      <div
        key={entry.url}
        data-pr-url={entry.url}
        className={`thread-prs-row-wrap${isSelected ? ' selected' : ''}`}
      >
        <div
          role="option"
          aria-selected={isSelected}
          tabIndex={isSelected ? 0 : -1}
          data-pr-url={entry.url}
          className="thread-prs-row"
          onClick={(event) => {
            if (isExternalBrowserClick(event.nativeEvent)) {
              openExternal(entry.url, event);
              return;
            }
            setSelectedUrl(entry.url);
          }}
          onFocus={() => setSelectedUrl(entry.url)}
        >
          <PrStateGlyph state={visual} />
          <div className="thread-prs-row-main">
            <div className="thread-prs-row-top">
              {crossRepo && (
                <span className="thread-prs-repo">
                  {entry.owner}/{entry.repo}
                </span>
              )}
              <span className="thread-prs-num">#{entry.number}</span>
              <span className={`thread-prs-title${entry.pr?.title ? '' : ' muted'}`}>
                {entry.pr?.title ?? (entry.hydrating ? 'Loading title…' : entry.url)}
              </span>
            </div>
            <div className="thread-prs-row-meta">
              <span className={`thread-prs-pill ${pill.tone}`}>{pill.label}</span>
              {entry.owned && entry.pr?.reviewDecision === 'REVIEW_REQUIRED' && (
                <span>Awaiting review</span>
              )}
              {entry.owned && entry.pr?.reviewDecision === 'APPROVED' && <span>Approved</span>}
              {!entry.owned && mentionedAgo && <span>mentioned {mentionedAgo}</span>}
            </div>
          </div>
        </div>
        <div className="thread-prs-row-acts">
          {latestMention && onJumpToMention && (
            <button
              type="button"
              className="thread-prs-mini"
              aria-label={`Jump to mention of PR #${entry.number}`}
              title="Jump to mention in transcript"
              onClick={() => onJumpToMention(thread.id, latestMention.itemId)}
            >
              <JumpIcon />
            </button>
          )}
          {isSafeHttpUrl(entry.url) && (
            <button
              type="button"
              className="thread-prs-mini"
              aria-label={`Open PR #${entry.number} on GitHub`}
              title="Open on GitHub"
              onClick={(event) => openExternal(entry.url, event)}
            >
              <ExternalIcon />
            </button>
          )}
        </div>
      </div>
    );
  };

  return (
    <div ref={paneRef} className="thread-prs-pane" aria-label="Thread pull requests">
      {selected && (
        <section className="thread-prs-inspector" aria-label="Selected pull request">
          <div className="thread-prs-eyebrow">
            {selected.owned ? (
              <span className="thread-prs-owned-badge">Owned by this thread</span>
            ) : (
              <span>Mentioned in thread · not owned</span>
            )}
            {selected.cachedAt && <span>checked {formatShortAge(selected.cachedAt, nowMs)}</span>}
          </div>

          <div className="thread-prs-insp-head">
            <PrStateGlyph state={prVisualState(selected)} />
            <h2 className="thread-prs-insp-title">
              {isSafeHttpUrl(selected.url) ? (
                <a
                  href={selected.url}
                  onClick={(event) => {
                    event.preventDefault();
                    openExternal(selected.url, event);
                  }}
                >
                  <span className="thread-prs-insp-num">
                    {selectedCrossRepo
                      ? `${selected.owner}/${selected.repo}#${selected.number}`
                      : `#${selected.number}`}
                  </span>
                  {selectedPr?.title ??
                    (selected.hydrating ? 'Loading pull request…' : 'Pull request')}
                </a>
              ) : (
                <>
                  <span className="thread-prs-insp-num">#{selected.number}</span>
                  {selectedPr?.title ?? 'Pull request'}
                </>
              )}
            </h2>
          </div>

          {selectedPr && (
            <dl className="thread-prs-dl">
              {selectedPr.headRefName && (
                <>
                  <dt>Branch</dt>
                  <dd className="thread-prs-branch">
                    <CopyValue label="PR branch" value={selectedPr.headRefName} fail={fail} />
                    <span>→ {selectedPr.baseRefName}</span>
                  </dd>
                </>
              )}
              <dt>State</dt>
              <dd>{stateSummary(selectedPr, nowMs)}</dd>
            </dl>
          )}

          {selectedPr && (
            <div className="thread-prs-checks" aria-label="Checks">
              <div className="thread-prs-checks-head">
                <span>Checks</span>
                <span className={`thread-prs-checks-summary ${selectedPr.checks}`}>
                  {selectedPr.checks || 'none'}
                </span>
              </div>
              {selectedChecks.length > 0 ? (
                <ul className="thread-prs-checks-list">
                  {selectedChecks.slice(0, 8).map((check, i) => (
                    <li key={`${check.name}:${i}`} className="thread-prs-check-row">
                      <span className="thread-prs-check-name">
                        <span
                          className={`thread-prs-check-dot ${check.state}`}
                          aria-hidden="true"
                        />
                        {isSafeHttpUrl(check.link) ? (
                          <a
                            href={check.link}
                            className="thread-prs-check-link"
                            onClick={(event) => {
                              event.preventDefault();
                              openExternal(check.link, event);
                            }}
                          >
                            {check.name}
                          </a>
                        ) : (
                          <span>{check.name}</span>
                        )}
                      </span>
                      <span className={`thread-prs-check-state ${check.state}`}>{check.state}</span>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="thread-prs-note">
                  {selectedPr.checks === 'passed'
                    ? 'All required checks passed.'
                    : selectedPr.checks === 'none'
                      ? 'No checks reported.'
                      : 'No named check details available.'}
                </p>
              )}
            </div>
          )}

          {selected.note && <p className="thread-prs-note">{selected.note}</p>}
          {selected.unavailable && !selectedPr && (
            <p className="thread-prs-note">Status unavailable right now.</p>
          )}

          {activeMention && (
            <div className="thread-prs-mention-box">
              <div className="thread-prs-mention-meta">
                <span>
                  {activeMention.at
                    ? `Mentioned ${formatShortAge(activeMention.at, nowMs)}`
                    : 'Mentioned in thread'}
                </span>
                {selected.mentions.length > 1 && (
                  <span className="thread-prs-mention-nav">
                    <span>
                      {selected.mentionCount} mentions · {mentionIdx + 1}/{selected.mentions.length}
                    </span>
                    <button
                      type="button"
                      aria-label="Newer mention"
                      disabled={mentionIdx <= 0}
                      onClick={() => setMentionIdx((i) => Math.max(0, i - 1))}
                    >
                      ‹
                    </button>
                    <button
                      type="button"
                      aria-label="Older mention"
                      disabled={mentionIdx >= selected.mentions.length - 1}
                      onClick={() =>
                        setMentionIdx((i) => Math.min(selected.mentions.length - 1, i + 1))
                      }
                    >
                      ›
                    </button>
                  </span>
                )}
              </div>
              {activeMention.snippet && (
                <p className="thread-prs-mention-text">“{activeMention.snippet}”</p>
              )}
            </div>
          )}

          <div className="thread-prs-actions">
            {isSafeHttpUrl(selected.url) && (
              <button
                type="button"
                className="thread-prs-btn primary"
                onClick={(event) => openExternal(selected.url, event)}
              >
                <ExternalIcon /> GitHub
              </button>
            )}
            {activeMention && onJumpToMention && (
              <button
                type="button"
                className="thread-prs-btn"
                onClick={() => onJumpToMention(thread.id, activeMention.itemId)}
              >
                <JumpIcon /> Jump to mention
              </button>
            )}
            <button
              type="button"
              className="thread-prs-btn"
              onClick={(event) => {
                const target = event.currentTarget;
                void copyText(selected.url)
                  .then(() => showToast('Copied PR URL', target))
                  .catch(fail);
              }}
            >
              <CopyIcon /> Copy
            </button>
            {selected.owned && (
              <button
                type="button"
                className="thread-prs-btn detach"
                disabled={detachingUrl === selected.url}
                title="Remove this attachment from River Pilot. The GitHub PR is unchanged."
                onClick={() => void handleDetach(selected)}
              >
                {detachingUrl === selected.url ? 'Detaching…' : 'Detach'}
              </button>
            )}
          </div>
        </section>
      )}

      <div className="thread-prs-toolbar">
        <div className="thread-prs-segs" role="group" aria-label="Filter pull requests by state">
          {(
            [
              ['all', 'All'],
              ['open', 'Open'],
              ['merged', 'Merged'],
              ['closed', 'Closed'],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={`thread-prs-seg${filter === id ? ' active' : ''}`}
              aria-pressed={filter === id}
              onClick={() => setFilter(id)}
            >
              {label} {counts[id]}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="thread-prs-refresh"
          aria-label="Refresh pull request statuses"
          title="Refresh pull request statuses"
          disabled={state.refreshing}
          onClick={handleRefresh}
        >
          <RefreshIcon />
        </button>
      </div>

      {allVisible.length > 0 ? (
        <div
          ref={listRef}
          className="thread-prs-list"
          role="listbox"
          aria-label="Pull requests in this thread"
          onKeyDown={handleListKeyDown}
        >
          {owned.length > 0 && (
            <div className="thread-prs-group" role="group" aria-label="Owned by this thread">
              <h3 className="thread-prs-group-head">
                <span>Owned by this thread</span>
                <span>{owned.length}</span>
              </h3>
              {owned.map(renderRow)}
            </div>
          )}

          {mentioned.length > 0 && (
            <div className="thread-prs-group" role="group" aria-label="Mentioned recently">
              <h3 className="thread-prs-group-head">
                <span>Mentioned recently</span>
                <span>
                  {data?.hasMore && filter === 'all'
                    ? `${mentioned.length} of ${data.totalMentioned}`
                    : mentioned.length}
                </span>
              </h3>
              {mentioned.map(renderRow)}
            </div>
          )}
        </div>
      ) : (
        <p className="muted" role="status">
          {filter === 'all'
            ? data?.hasMore
              ? 'Older mentions are available below.'
              : 'No pull requests in this thread.'
            : `No ${filter} pull requests in this thread.`}
        </p>
      )}

      {data?.hasMore && state.limit < MAX_PR_LIMIT && (
        <button
          type="button"
          className="thread-prs-more"
          onClick={() =>
            refreshThreadPrs(thread.id, {
              limit: Math.min(MAX_PR_LIMIT, state.limit + PR_LIMIT_STEP),
              hydrate: false,
              listed: listedRepos,
            })
          }
        >
          Show {Math.min(PR_LIMIT_STEP, Math.max(1, data.totalMentioned - data.mentioned.length))}{' '}
          older…
        </button>
      )}
    </div>
  );
}
