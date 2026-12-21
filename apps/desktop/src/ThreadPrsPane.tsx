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
import { DaemonCapabilities, OpenBrowserTab, OpenThread, ThreadTitles } from './hooks';
import { isExternalBrowserClick } from './keys';
import {
  countPrFilters,
  filterPrEntries,
  formatShortAge,
  hydrateThreadPrUrls,
  isSafeHttpUrl,
  MAX_PR_LIMIT,
  pickDefaultSelectedPr,
  PR_LIMIT_STEP,
  prVisualState,
  refreshLinkedPr,
  refreshThreadPrs,
  unavailablePrEntries,
  useLinkedPr,
  useThreadPrs,
  type MentionedPullRequest,
  type PrStateFilter,
  type PrVisualState,
  type ThreadPrEntry,
} from './mentionedPrs';
import { openLink } from './openLink';
import { PrDescription } from './PrDescription';
import { hasPrDiffstat, PrDiffstat } from './PrDiffstat';
import { followPrIndex, type PrIndex } from './prIndex';
import { pullRequestUrl, usePrPreview } from './prPreviews';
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

function CheckIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3.5 8.5 6.5 11.5 12.5 4.5" />
    </svg>
  );
}

function ClockIcon() {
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
      <circle cx="8" cy="8" r="5.5" />
      <path d="M8 5v3.2l2 1.3" />
    </svg>
  );
}

function AlertIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="8" cy="8" r="5.5" />
      <path d="M8 5.2v3.3M8 11.2h.01" />
    </svg>
  );
}

function BranchIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="11"
      height="11"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="4.5" cy="3.5" r="1.5" />
      <circle cx="4.5" cy="12.5" r="1.5" />
      <circle cx="11.5" cy="5.5" r="1.5" />
      <path d="M4.5 5v6M11.5 7v1a2.5 2.5 0 0 1-2.5 2.5H4.5" />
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
    return entry.hydrating || entry.needsRefresh
      ? { tone: 'unknown', label: 'Checking…' }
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
  if (pr.mergeQueue?.state === 'queued') {
    return {
      tone: 'queued',
      label: pr.mergeQueue.position ? `Queued #${pr.mergeQueue.position}` : 'Queued',
    };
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
  if (pr.checks === 'cancelled') return { tone: 'unknown', label: 'Checks cancelled' };
  return { tone: 'unknown', label: 'Open' };
}

function inspectorStatusPill(
  pr: MentionedPullRequest | undefined,
  unavailable: boolean,
  nowMs: number,
): { tone: string; label: string } {
  if (!pr) {
    return unavailable
      ? { tone: 'unknown', label: 'Unavailable' }
      : { tone: 'unknown', label: 'Checking…' };
  }
  if (pr.state === 'MERGED') {
    const ago = formatShortAge(pr.mergedAt ?? undefined, nowMs);
    return { tone: 'merged', label: ago ? `Merged ${ago}` : 'Merged' };
  }
  if (pr.state === 'CLOSED') {
    const ago = formatShortAge(pr.closedAt ?? undefined, nowMs);
    return { tone: 'closed', label: ago ? `Closed ${ago}` : 'Closed' };
  }
  if (pr.mergeQueue?.state === 'queued') {
    return {
      tone: 'queued',
      label: pr.mergeQueue.position
        ? `In merge queue · #${pr.mergeQueue.position}`
        : 'In merge queue',
    };
  }
  if (pr.isDraft) return { tone: 'draft', label: 'Draft' };
  if (pr.readyToMerge) return { tone: 'passed', label: 'Ready to merge' };
  if (pr.checks === 'failed') {
    const count = pr.checkDetails?.filter((c) => c.state === 'failed').length ?? 0;
    return {
      tone: 'failed',
      label:
        count === 1 ? '1 check failed' : count > 1 ? `${count} checks failed` : 'Checks failed',
    };
  }
  if (pr.checks === 'pending') {
    const count = pr.checkDetails?.filter((c) => c.state === 'pending').length ?? 0;
    return {
      tone: 'pending',
      label:
        count === 1 ? '1 check running' : count > 1 ? `${count} checks running` : 'Checks running',
    };
  }
  if (pr.checks === 'passed') return { tone: 'passed', label: 'Checks passed' };
  if (pr.checks === 'cancelled') return { tone: 'unknown', label: 'Checks cancelled' };
  return { tone: 'unknown', label: 'Open' };
}

function reviewSummary(pr: MentionedPullRequest): {
  tone: 'passed' | 'pending' | 'failed' | 'muted';
  kind: 'check' | 'clock' | 'alert';
  text: string;
} {
  const unresolved = pr.unresolvedReviews ?? 0;
  const unresolvedSuffix = unresolved > 0 ? ` · ${unresolved} unresolved` : '';
  if (pr.reviewDecision === 'CHANGES_REQUESTED') {
    return { tone: 'failed', kind: 'alert', text: `Changes requested${unresolvedSuffix}` };
  }
  if (unresolved > 0) {
    if (pr.reviewDecision === 'APPROVED') {
      return { tone: 'pending', kind: 'alert', text: `Approved${unresolvedSuffix}` };
    }
    if (pr.reviewDecision === 'REVIEW_REQUIRED') {
      return { tone: 'pending', kind: 'alert', text: `Review required${unresolvedSuffix}` };
    }
    return {
      tone: 'pending',
      kind: 'alert',
      text: `${unresolved} unresolved ${unresolved === 1 ? 'review' : 'reviews'}`,
    };
  }
  if (pr.reviewDecision === 'APPROVED') {
    return { tone: 'passed', kind: 'check', text: 'Approved' };
  }
  if (pr.reviewDecision === 'REVIEW_REQUIRED') {
    return { tone: 'pending', kind: 'clock', text: 'Review required' };
  }
  return {
    tone: 'muted',
    kind: 'clock',
    text: pr.isDraft ? 'Draft · no review yet' : 'No review required',
  };
}

function mergeBlocker(
  pr: MentionedPullRequest,
): { kind: 'conflict' | 'behind'; label: string; title?: string } | null {
  if (pr.mergeable === 'CONFLICTING' || pr.mergeStateStatus === 'DIRTY') {
    return { kind: 'conflict', label: 'Conflicts' };
  }
  if (pr.mergeStateStatus === 'BEHIND') {
    return { kind: 'behind', label: 'Behind base' };
  }
  if (pr.mergeQueue?.state === 'ejected') {
    return {
      kind: 'conflict',
      label: 'Removed from queue',
      title: pr.mergeQueue.reason ? pr.mergeQueue.reason.replaceAll('_', ' ') : undefined,
    };
  }
  if (pr.error) {
    return { kind: 'conflict', label: 'Status unavailable', title: pr.error };
  }
  return null;
}

function checkStats(pr: MentionedPullRequest) {
  const list = pr.checkDetails ?? [];
  const failed = list.filter((c) => c.state === 'failed');
  const pending = list.filter((c) => c.state === 'pending');
  const passed = list.filter((c) => c.state === 'passed');
  const cancelled = list.filter((c) => c.state === 'cancelled');
  const skipped = list.filter((c) => c.state === 'skipped');
  const active = [...failed, ...pending];
  const rest = list.filter((c) => c.state !== 'failed' && c.state !== 'pending');
  const ordered = [...active, ...rest];
  const restCount = rest.length;
  let summaryText: string;
  let tone: 'passed' | 'pending' | 'failed' | 'muted';
  if (list.length > 0) {
    if (
      passed.length > 0 &&
      failed.length === 0 &&
      pending.length === 0 &&
      cancelled.length === 0 &&
      skipped.length === 0
    ) {
      summaryText = passed.length === 1 ? '1 check passed' : `All ${passed.length} checks passed`;
      tone = 'passed';
    } else {
      const parts: string[] = [];
      if (failed.length) parts.push(`${failed.length} failed`);
      if (pending.length) parts.push(`${pending.length} running`);
      if (cancelled.length) parts.push(`${cancelled.length} cancelled`);
      if (passed.length) parts.push(`${passed.length} passed`);
      if (skipped.length) parts.push(`${skipped.length} skipped`);
      summaryText = parts.join(' · ') || 'No checks reported';
      tone = failed.length
        ? 'failed'
        : pending.length
          ? 'pending'
          : cancelled.length
            ? 'muted'
            : passed.length
              ? 'passed'
              : 'muted';
    }
  } else if (pr.checks === 'passed') {
    summaryText = 'All required checks passed';
    tone = 'passed';
  } else if (pr.checks === 'failed') {
    summaryText = 'Checks failed';
    tone = 'failed';
  } else if (pr.checks === 'pending') {
    summaryText = 'Checks running';
    tone = 'pending';
  } else if (pr.checks === 'cancelled') {
    summaryText = 'Checks cancelled';
    tone = 'muted';
  } else {
    summaryText = 'No checks reported';
    tone = 'muted';
  }
  return {
    list,
    ordered,
    failed,
    pending,
    passed,
    cancelled,
    skipped,
    active,
    restCount,
    summaryText,
    tone,
  };
}

function sameUrl(a: string, b: string): boolean {
  return a.toLowerCase() === b.toLowerCase();
}

/** A linked PR the thread's list does not hold. */
function unlistedEntry(url: string): ThreadPrEntry {
  const [owner, repo, , number] = new URL(pullRequestUrl(url) ?? url).pathname.slice(1).split('/');
  return {
    url,
    owner,
    repo,
    number: Number(number),
    owned: false,
    mentionCount: 0,
    mentions: [],
    needsRefresh: false,
  };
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
  request,
  openDocument,
  onJumpToMention,
  fail,
}: {
  thread: Thread;
  details?: ThreadDetails;
  active: boolean;
  /** The PR a link in the chat asked for; each click has its own `id`. */
  request?: { url: string; id: number };
  openDocument?(path: string): void;
  onJumpToMention?(threadId: string, itemId: string): void;
  fail(error: unknown): void;
}) {
  const capabilities = useContext(DaemonCapabilities);
  const openBrowserTab = useContext(OpenBrowserTab);
  const openThread = useContext(OpenThread);
  const threadTitles = useContext(ThreadTitles);
  const repoUrls = useContext(RepoUrls);
  const canHydrate = capabilities.includes('pr_preview');
  const canListRepos = capabilities.includes('github_repositories');
  const [nowMs, setNowMs] = useState(Date.now);
  const [filter, setFilter] = useState<PrStateFilter>('all');
  const [selectedUrl, setSelectedUrl] = useState<string>();
  const [focusedUrl, setFocusedUrl] = useState<string>();
  const [checksExpandedByUrl, setChecksExpandedByUrl] = useState<Record<string, boolean>>({});
  const [mentionsExpandedByUrl, setMentionsExpandedByUrl] = useState<Record<string, boolean>>({});
  const [prIndex, setPrIndex] = useState<PrIndex>();
  const [detachingUrl, setDetachingUrl] = useState<string>();
  const [showUnavailable, setShowUnavailable] = useState(false);
  // A link's PR is the one shown, whatever was filtered or selected, until another is picked.
  const [shownRequest, setShownRequest] = useState<number>();
  if (request && request.id !== shownRequest) {
    setShownRequest(request.id);
    setFilter('all');
    setSelectedUrl(request.url);
    setFocusedUrl(request.url);
  }
  const paneRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNowMs(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, [active]);

  useEffect(() => {
    if (!active || thread.provisional) return;
    return followPrIndex(
      (index) => setPrIndex(index),
      () => {},
      false,
    );
  }, [active, thread.provisional]);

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
  const unavailable = useMemo(() => unavailablePrEntries(data), [data]);
  const hydratingCount = useMemo(
    () =>
      [...(data?.owned ?? []), ...(data?.mentioned ?? [])].filter(
        (entry) => !entry.pr && !entry.unavailable && (entry.hydrating || entry.needsRefresh),
      ).length,
    [data],
  );

  // The list may not hold a link's PR yet, or at all: it is still loading, the PR's row has not
  // been read, or it is older than the mentions listed. It is read by itself then, through
  // the thread's host, shows from the link's own preview until that answers, and never as another PR.
  const requestedUrl = request && selectedUrl === request.url ? request.url : undefined;
  const listed = requestedUrl
    ? [...(data?.owned ?? []), ...(data?.mentioned ?? [])].find((entry) =>
        sameUrl(entry.url, requestedUrl),
      )
    : undefined;
  const unlistedUrl = listed?.pr ? undefined : requestedUrl;
  const read = useLinkedPr(thread.id, unlistedUrl);
  const preview = usePrPreview(unlistedUrl);
  const linkedPr = read.pr ?? preview.pr;
  const linkedNote = read.pr ? read.note : preview.note;
  useEffect(() => {
    if (active && canHydrate && unlistedUrl) refreshLinkedPr(thread.id, unlistedUrl);
  }, [active, canHydrate, thread.id, unlistedUrl, nowMs]);
  const linked = useMemo(
    () =>
      unlistedUrl
        ? {
            ...(listed ?? unlistedEntry(unlistedUrl)),
            owned: !!listed?.owned || !!details?.prs.some((pr) => sameUrl(pr.url, unlistedUrl)),
            pr: linkedPr,
            cachedAt: linkedPr?.lastCheckedAt ?? undefined,
            note: linkedNote,
          }
        : undefined,
    [unlistedUrl, listed, details?.prs, linkedPr, linkedNote],
  );
  // The card is at the top of the pane, which may be scrolled down its list.
  useEffect(() => {
    if (request) paneRef.current?.scrollTo?.({ top: 0 });
  }, [request]);

  const selected = useMemo(
    () => linked ?? pickDefaultSelectedPr(allVisible, selectedUrl),
    [linked, allVisible, selectedUrl],
  );
  // Active keyboard row in the listbox: tracks focused row across both verified and pending
  // entries so Arrow/Enter/j always act on the focused row and the listbox stays reachable
  // even while every row is still hydrating.
  const activeRow = useMemo(() => {
    if (!allVisible.length) return undefined;
    const candidate = focusedUrl ?? selected?.url;
    if (candidate) {
      const lower = candidate.toLowerCase();
      const match = allVisible.find((item) => item.url.toLowerCase() === lower);
      if (match) return match;
    }
    return allVisible[0];
  }, [allVisible, focusedUrl, selected?.url]);

  // Viewport-bounded lazy hydration: hydrate rows intersecting the scroll pane under `all`,
  // and keep pending mentions hydrating even when a state filter hides un-hydrated rows.
  const pendingHydrationKey = useMemo(
    () =>
      (data?.mentioned ?? [])
        .filter((e) => !e.unavailable && (!e.pr || e.needsRefresh))
        .map((e) => e.url)
        .join('\n'),
    [data?.mentioned],
  );

  useEffect(() => {
    if (!active || !canHydrate || !pendingHydrationKey) return;
    const pendingUrls = pendingHydrationKey.split('\n');
    if (typeof IntersectionObserver === 'undefined' || filter !== 'all') {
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
    if (canHydrate && unlistedUrl) refreshLinkedPr(thread.id, unlistedUrl, true);
    if ((data?.totalOwned ?? data?.owned.length ?? 0) > 0) {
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
    const focusedOptionUrl = (event.target as Element | null)
      ?.closest<HTMLElement>('[role="option"][data-pr-url]')
      ?.getAttribute('data-pr-url');
    const anchorUrl = focusedOptionUrl ?? activeRow?.url;
    const idx = anchorUrl
      ? allVisible.findIndex((item) => item.url.toLowerCase() === anchorUrl.toLowerCase())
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
    setFocusedUrl(next.url);
    if (next.pr) setSelectedUrl(next.url);
    const el = listRef.current?.querySelector<HTMLElement>(
      `[role="option"][data-pr-url="${CSS.escape(next.url)}"]`,
    );
    el?.focus();
  };

  if (state.loading && !data && !linked) {
    return (
      <div className="thread-prs-pane">
        <p className="muted" role="status">
          Loading pull requests…
        </p>
      </div>
    );
  }

  if (state.failed && !data && !linked) {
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
  const hasMoreAny = Boolean(data?.hasMore || data?.hasMoreOwned);
  if (totalCount === 0 && !hasMoreAny && !linked) {
    return (
      <div className="thread-prs-pane">
        <div className="thread-prs-toolbar">
          <span className="thread-prs-toolbar-status" role="status">
            No pull requests owned or mentioned in this thread yet.
          </span>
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
      </div>
    );
  }

  const totalOwned = data?.totalOwned ?? data?.owned.length ?? 0;
  const hasMoreOwned = Boolean(data?.hasMoreOwned && totalOwned > (data?.owned.length ?? 0));
  const selectedRepoSlug = selected ? `${selected.owner}/${selected.repo}`.toLowerCase() : '';
  const selectedCrossRepo = Boolean(selectedRepoSlug && selectedRepoSlug !== workspaceSlug);
  const selectedPr = selected?.pr;
  const selectedChecks = selectedPr?.checkDetails ?? [];
  const showSelectedChecks = Boolean(
    selectedPr && (selectedPr.state === 'OPEN' || selectedChecks.length > 0),
  );
  const selectedStatusPill = inspectorStatusPill(
    selectedPr,
    Boolean(read.unavailable || !canHydrate),
    nowMs,
  );
  const otherOwner = (() => {
    if (!selected || selected.owned || !prIndex) return undefined;
    const match = prIndex.prs.find(
      (pr) => sameUrl(pr.url, selected.url) && pr.threadId && pr.threadId !== thread.id,
    );
    if (!match) return undefined;
    const title =
      threadTitles[match.threadId] || prIndex.threads.find((t) => t.id === match.threadId)?.title;
    return title ? { id: match.threadId, title } : undefined;
  })();
  const selectedChecksExpanded = selected ? Boolean(checksExpandedByUrl[selected.url]) : false;
  const selectedMentionsExpanded = selected ? Boolean(mentionsExpandedByUrl[selected.url]) : false;
  const latestSelectedMention = selected?.mentions[0];
  const olderSelectedMentions = selected ? selected.mentions.slice(1) : [];
  const selectedReview = selectedPr ? reviewSummary(selectedPr) : undefined;
  const selectedBlocker = selectedPr ? mergeBlocker(selectedPr) : null;
  const selectedCheckStats = selectedPr ? checkStats(selectedPr) : undefined;

  const renderRow = (entry: ThreadPrEntry) => {
    const visual = prVisualState(entry);
    const pill = rowPill(entry, nowMs);
    const entrySlug = `${entry.owner}/${entry.repo}`.toLowerCase();
    const crossRepo = Boolean(entrySlug && entrySlug !== workspaceSlug);
    const isSelected = selected?.url.toLowerCase() === entry.url.toLowerCase();
    const isTabStop = activeRow?.url.toLowerCase() === entry.url.toLowerCase();
    const latestMention = entry.mentions[0];
    const mentionedAgo = formatShortAge(entry.lastMentionedAt, nowMs);
    const titleText = entry.pr?.title ?? 'Checking status…';

    return (
      <div
        key={entry.url}
        data-pr-url={entry.url}
        className={`thread-prs-row-wrap${isSelected ? ' selected' : ''}${entry.pr ? '' : ' pending'}`}
      >
        <div
          role="option"
          aria-selected={isSelected}
          tabIndex={isTabStop ? 0 : -1}
          data-pr-url={entry.url}
          className="thread-prs-row"
          onClick={(event) => {
            if (isExternalBrowserClick(event.nativeEvent)) {
              openExternal(entry.url, event);
              return;
            }
            setFocusedUrl(entry.url);
            if (entry.pr) setSelectedUrl(entry.url);
          }}
          onFocus={() => {
            setFocusedUrl(entry.url);
            if (entry.pr) setSelectedUrl(entry.url);
          }}
        >
          <PrStateGlyph state={visual} />
          <div className="thread-prs-row-main">
            <div className="thread-prs-row-top">
              <span className="thread-prs-num">#{entry.number}</span>
              <span
                className={`thread-prs-title${entry.pr?.title ? '' : ' muted'}`}
                title={entry.pr?.title}
              >
                {titleText}
              </span>
            </div>
            <div className="thread-prs-row-meta">
              <span className={`thread-prs-pill ${pill.tone}`}>{pill.label}</span>
              {entry.pr?.state === 'OPEN' && entry.pr.reviewDecision === 'REVIEW_REQUIRED' && (
                <span>Awaiting review</span>
              )}
              {entry.pr?.state === 'OPEN' && entry.pr.reviewDecision === 'CHANGES_REQUESTED' && (
                <span className="thread-prs-meta-warn">Changes requested</span>
              )}
              {entry.pr?.state === 'OPEN' && entry.pr.reviewDecision === 'APPROVED' && (
                <span className="thread-prs-meta-ok">Approved</span>
              )}
              {crossRepo && (
                <span className="thread-prs-repo" title={`${entry.owner}/${entry.repo}`}>
                  {entry.owner}/{entry.repo}
                </span>
              )}
              {!entry.owned && mentionedAgo && <span>mentioned {mentionedAgo}</span>}
              {entry.pr && hasPrDiffstat(entry.pr) && (
                <>
                  <span className="thread-prs-meta-sep" aria-hidden="true">
                    ·
                  </span>
                  <PrDiffstat
                    additions={entry.pr.additions}
                    deletions={entry.pr.deletions}
                    changedFiles={entry.pr.changedFiles}
                    compact
                    shortFiles
                    className="thread-prs-diffstat"
                  />
                </>
              )}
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
      {selected && (selectedPr || linked) && (
        <section className="thread-prs-inspector" aria-label="Selected pull request">
          <div className="thread-prs-eyebrow">
            <span className={`thread-prs-status-pill ${selectedStatusPill.tone}`}>
              {selectedStatusPill.label}
            </span>
            <span className="thread-prs-eyebrow-meta">
              {otherOwner && (
                <>
                  {openThread ? (
                    <button
                      type="button"
                      className="thread-prs-other-thread"
                      title={`Owned by thread: ${otherOwner.title}`}
                      onClick={() => openThread(otherOwner.id)}
                    >
                      From {otherOwner.title}
                    </button>
                  ) : (
                    <span
                      className="thread-prs-other-thread"
                      title={`Owned by thread: ${otherOwner.title}`}
                    >
                      From {otherOwner.title}
                    </span>
                  )}
                  {selected.cachedAt && <span aria-hidden="true">·</span>}
                </>
              )}
              {selected.cachedAt && <span>checked {formatShortAge(selected.cachedAt, nowMs)}</span>}
            </span>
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
                  {selectedPr?.title || 'Pull request'}
                </a>
              ) : (
                <>
                  <span className="thread-prs-insp-num">#{selected.number}</span>
                  {selectedPr?.title || 'Pull request'}
                </>
              )}
            </h2>
          </div>

          {!selectedPr && (
            <p className="thread-prs-note" role="status">
              {read.unavailable || !canHydrate
                ? 'Its status is unavailable right now.'
                : 'Checking status…'}
            </p>
          )}

          {(selectedPr?.headRefName || hasPrDiffstat(selectedPr)) && (
            <div className="thread-prs-branch-line">
              {selectedPr?.headRefName && (
                <span className="thread-prs-branch-ref">
                  <BranchIcon />
                  <CopyValue label="PR branch" value={selectedPr.headRefName} fail={fail} />
                  {selectedPr.baseRefName && <span>→ {selectedPr.baseRefName}</span>}
                </span>
              )}
              {selectedPr && (
                <PrDiffstat
                  additions={selectedPr.additions}
                  deletions={selectedPr.deletions}
                  changedFiles={selectedPr.changedFiles}
                  showFiles
                  className="thread-prs-insp-diffstat"
                />
              )}
            </div>
          )}

          {selectedPr &&
            (selectedPr.state === 'OPEN' || showSelectedChecks) &&
            selectedCheckStats && (
              <div className="prs-gate-card" aria-label="Review and checks">
                {selectedPr.state === 'OPEN' && selectedReview && (
                  <div className="prs-gate-row">
                    <span className={`prs-gate-left prs-tone-${selectedReview.tone}`}>
                      {selectedReview.kind === 'check' ? (
                        <CheckIcon />
                      ) : selectedReview.kind === 'alert' ? (
                        <AlertIcon />
                      ) : (
                        <ClockIcon />
                      )}
                      <span>{selectedReview.text}</span>
                    </span>
                    {selectedBlocker && (
                      <span className="prs-gate-right">
                        <span
                          className={`prs-blocker-tag ${selectedBlocker.kind}`}
                          title={selectedBlocker.title}
                        >
                          {selectedBlocker.label}
                        </span>
                      </span>
                    )}
                  </div>
                )}

                {showSelectedChecks &&
                  (() => {
                    const hasNamedChecks = selectedCheckStats.list.length > 0;
                    const allGreen = hasNamedChecks && selectedCheckStats.active.length === 0;
                    const canToggle =
                      hasNamedChecks && (allGreen || selectedCheckStats.restCount > 0);
                    const visibleChecks = selectedChecksExpanded
                      ? selectedCheckStats.ordered.slice(0, 8)
                      : allGreen
                        ? []
                        : selectedCheckStats.active.slice(0, 8);
                    const toggleLabel = !canToggle
                      ? ''
                      : selectedChecksExpanded
                        ? 'Hide'
                        : allGreen
                          ? 'Details'
                          : selectedCheckStats.passed.length === selectedCheckStats.restCount
                            ? `+${selectedCheckStats.passed.length} passed`
                            : `+${selectedCheckStats.restCount} more`;

                    return (
                      <div className="prs-gate-checks-section">
                        {canToggle ? (
                          <button
                            type="button"
                            className="prs-gate-row-btn"
                            aria-expanded={selectedChecksExpanded}
                            onClick={() =>
                              setChecksExpandedByUrl((prev) => ({
                                ...prev,
                                [selected.url]: !prev[selected.url],
                              }))
                            }
                          >
                            <span className="prs-gate-left">
                              <span
                                className={`prs-check-dot ${selectedCheckStats.tone}`}
                                aria-hidden="true"
                              />
                              <span className={`prs-tone-${selectedCheckStats.tone}`}>
                                {selectedCheckStats.summaryText}
                              </span>
                            </span>
                            <span className="prs-gate-right">
                              <span>{toggleLabel}</span>
                              <span className="prs-chevron" aria-hidden="true">
                                {selectedChecksExpanded ? '▾' : '▸'}
                              </span>
                            </span>
                          </button>
                        ) : (
                          <div className="prs-gate-row">
                            <span className="prs-gate-left">
                              <span
                                className={`prs-check-dot ${selectedCheckStats.tone}`}
                                aria-hidden="true"
                              />
                              <span className={`prs-tone-${selectedCheckStats.tone}`}>
                                {selectedCheckStats.summaryText}
                              </span>
                            </span>
                          </div>
                        )}

                        {visibleChecks.length > 0 && (
                          <ul className="prs-checks-sublist" aria-label="Checks">
                            {visibleChecks.map((check, i) => (
                              <li key={`${check.name}:${i}`} className="prs-check-item">
                                <span className="prs-check-item-name">
                                  <span
                                    className={`prs-check-dot ${check.state}`}
                                    aria-hidden="true"
                                  />
                                  {isSafeHttpUrl(check.link) ? (
                                    <a
                                      href={check.link}
                                      className="prs-check-link"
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
                                <span className={`prs-check-state ${check.state}`}>
                                  {check.state === 'pending' ? 'running' : check.state}
                                </span>
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                    );
                  })()}
              </div>
            )}

          {selectedPr && (
            <PrDescription
              key={selected.url}
              body={selectedPr.body}
              cwd={selectedCrossRepo ? undefined : thread.cwd}
              threadId={thread.id}
              openDocument={openDocument}
            />
          )}

          {selected.note && <p className="thread-prs-note">{selected.note}</p>}

          {latestSelectedMention && (
            <div className="prs-mentions-card" aria-label="Mentions in thread">
              <div className="prs-mentions-top">
                <button
                  type="button"
                  className="prs-mentions-jump"
                  disabled={!onJumpToMention}
                  title={
                    latestSelectedMention.snippet
                      ? `Jump to latest mention: ${latestSelectedMention.snippet}`
                      : 'Jump to latest mention in transcript'
                  }
                  onClick={() => onJumpToMention?.(thread.id, latestSelectedMention.itemId)}
                >
                  <span className="prs-mentions-blurb">
                    <JumpIcon />
                    <span className="prs-mentions-blurb-text">
                      {latestSelectedMention.snippet
                        ? `“${latestSelectedMention.snippet}”`
                        : 'Jump to mention'}
                    </span>
                  </span>
                  {latestSelectedMention.at && (
                    <span className="prs-mentions-meta">
                      {formatShortAge(latestSelectedMention.at, nowMs)}
                    </span>
                  )}
                </button>
                {olderSelectedMentions.length > 0 && (
                  <button
                    type="button"
                    className="prs-mentions-more"
                    aria-expanded={selectedMentionsExpanded}
                    title={
                      selectedMentionsExpanded
                        ? 'Hide older mentions'
                        : `Show ${olderSelectedMentions.length} older ${olderSelectedMentions.length === 1 ? 'mention' : 'mentions'}`
                    }
                    onClick={() =>
                      setMentionsExpandedByUrl((prev) => ({
                        ...prev,
                        [selected.url]: !prev[selected.url],
                      }))
                    }
                  >
                    <span>
                      {selectedMentionsExpanded ? 'Hide' : `+${olderSelectedMentions.length} more`}
                    </span>
                    <span className="prs-chevron" aria-hidden="true">
                      {selectedMentionsExpanded ? '▾' : '▸'}
                    </span>
                  </button>
                )}
              </div>
              {olderSelectedMentions.length > 0 && selectedMentionsExpanded && (
                <ul className="prs-mentions-list">
                  {olderSelectedMentions.map((mention) => (
                    <li key={mention.itemId} className="prs-mentions-item">
                      <button
                        type="button"
                        className="prs-mentions-item-btn"
                        disabled={!onJumpToMention}
                        title="Jump to this message in chat"
                        onClick={() => onJumpToMention?.(thread.id, mention.itemId)}
                      >
                        <span className="prs-mentions-item-left">
                          <JumpIcon />
                          <span>
                            {mention.snippet ? `“${mention.snippet}”` : 'Mentioned in thread'}
                          </span>
                        </span>
                        {mention.at && (
                          <span className="prs-mentions-item-age">
                            {formatShortAge(mention.at, nowMs)}
                          </span>
                        )}
                      </button>
                    </li>
                  ))}
                </ul>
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
        {counts.all > 0 ? (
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
        ) : (
          <span className="thread-prs-toolbar-status" role="status">
            {hydratingCount > 0
              ? `Checking ${hydratingCount} pull ${hydratingCount === 1 ? 'request' : 'requests'}…`
              : data?.isPersistent && hasMoreAny
                ? 'No open or recent pull requests'
                : 'Pull requests'}
          </span>
        )}
        <div className="thread-prs-toolbar-right">
          {counts.all > 0 && hydratingCount > 0 && (
            <span className="thread-prs-checking" aria-live="polite">
              Checking {hydratingCount}…
            </span>
          )}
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
                <span className="thread-prs-group-count">
                  {hasMoreOwned && filter === 'all'
                    ? `${owned.length} recent of ${totalOwned}`
                    : owned.length}
                </span>
              </h3>
              {owned.map(renderRow)}
            </div>
          )}

          {mentioned.length > 0 && (
            <div className="thread-prs-group" role="group" aria-label="Mentioned recently">
              <h3 className="thread-prs-group-head">
                <span>Mentioned recently</span>
                <span className="thread-prs-group-count">
                  {data?.hasMore && filter === 'all'
                    ? `${mentioned.length} of ${data.totalMentioned}`
                    : mentioned.length}
                </span>
              </h3>
              {mentioned.map(renderRow)}
            </div>
          )}
        </div>
      ) : !data ? (
        <p className="muted" role="status">
          {state.failed
            ? 'Pull requests for this thread could not be loaded.'
            : 'Loading pull requests…'}
        </p>
      ) : unavailable.length === 0 && !linked ? (
        <p className="muted" role="status">
          {filter === 'all'
            ? hasMoreAny
              ? data?.isPersistent
                ? 'No open or recent pull requests.'
                : 'Older mentions are available below.'
              : 'No pull requests in this thread.'
            : `No ${filter} pull requests in this thread.`}
        </p>
      ) : null}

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

      {hasMoreOwned && (
        <button
          type="button"
          className="thread-prs-more"
          onClick={() =>
            refreshThreadPrs(thread.id, {
              showAllOwned: true,
              hydrate: false,
              listed: listedRepos,
            })
          }
        >
          Show all {totalOwned} owned PRs…
        </button>
      )}

      {unavailable.length > 0 && (
        <div className="thread-prs-unavailable">
          <div className="thread-prs-unavailable-bar">
            <button
              type="button"
              className="thread-prs-unavailable-toggle"
              aria-expanded={showUnavailable}
              onClick={() => setShowUnavailable((open) => !open)}
            >
              <span aria-hidden="true">{showUnavailable ? '▾' : '▸'}</span>
              <span>{unavailable.length} unavailable right now</span>
            </button>
            {canHydrate && (
              <button
                type="button"
                className="thread-prs-unavailable-retry"
                onClick={() =>
                  void hydrateThreadPrUrls(
                    thread.id,
                    unavailable.map((e) => e.url),
                    true,
                  )
                }
              >
                Retry
              </button>
            )}
          </div>
          {showUnavailable && (
            <ul className="thread-prs-unavailable-list">
              {unavailable.map((entry) => {
                const entrySlug = `${entry.owner}/${entry.repo}`.toLowerCase();
                const crossRepo = Boolean(entrySlug && entrySlug !== workspaceSlug);
                const latestMention = entry.mentions[0];
                const mentionedAgo = formatShortAge(entry.lastMentionedAt, nowMs);
                return (
                  <li key={entry.url} className="thread-prs-unavailable-row">
                    <span className="thread-prs-unavailable-ref">
                      {crossRepo
                        ? `${entry.owner}/${entry.repo}#${entry.number}`
                        : `#${entry.number}`}
                    </span>
                    {mentionedAgo && (
                      <span className="thread-prs-unavailable-age">{mentionedAgo}</span>
                    )}
                    <span className="thread-prs-unavailable-acts">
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
                    </span>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}
