import {
  createContext,
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { followPrIndex } from './prIndex';
import { useEscape } from './hooks';
import { openWebUrl, safeWebUrl } from './openLink';
import type { PullRequest } from './types';

const PrContext = createContext<{
  threads: Map<string, PullRequest[]>;
  now: number;
  unavailable: boolean;
  fail(error: unknown): void;
} | null>(null);

export function SidebarPullRequests({
  children,
  fail,
}: {
  children: ReactNode;
  fail(error: unknown): void;
}) {
  const [prs, setPrs] = useState<PullRequest[]>([]);
  const [now, setNow] = useState(Date.now);
  const [unavailable, setUnavailable] = useState(false);
  useEffect(() => {
    const stop = followPrIndex(
      (index) => {
        setPrs((previous) =>
          JSON.stringify(previous) === JSON.stringify(index.prs) ? previous : index.prs,
        );
        setUnavailable(false);
      },
      (error) => {
        setUnavailable(true);
        fail(error);
      },
    );
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => {
      clearInterval(timer);
      stop();
    };
  }, [fail]);
  const threads = useMemo(() => {
    const result = new Map<string, PullRequest[]>();
    for (const pr of prs
      .filter((pr) => pr.state === 'OPEN')
      .sort((a, b) => a.url.localeCompare(b.url))) {
      const group = result.get(pr.threadId) ?? [];
      group.push(pr);
      result.set(pr.threadId, group);
    }
    return result;
  }, [prs]);
  const value = useMemo(
    () => ({ threads, now, unavailable, fail }),
    [threads, now, unavailable, fail],
  );
  return <PrContext value={value}>{children}</PrContext>;
}

export function ThreadPullRequests({ threadId }: { threadId: string }) {
  const context = useContext(PrContext);
  const id = useId();
  const popover = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const prs = context?.threads.get(threadId);
  useEscape(expanded, () => popover.current?.hidePopover());
  if (!context) throw new Error('ThreadPullRequests requires SidebarPullRequests');
  if (!prs?.length) {
    if (expanded) setExpanded(false);
    return null;
  }
  const statuses = prs.map((pr) => pullRequestStatus(pr, context.now, context.unavailable));
  const tone = statuses.some((status) => status.tone === 'failed')
    ? 'failed'
    : statuses.some((status) => status.tone === 'passed')
      ? 'passed'
      : statuses.some((status) => status.tone === 'pending')
        ? 'pending'
        : 'unknown';
  const stale = statuses.some((status) => status.stale);
  const summary = `${prs.length} open pull request${prs.length === 1 ? '' : 's'}`;
  const trigger = stale ? `${summary} · status stale` : summary;
  const link = (pr: PullRequest) => {
    const status = pullRequestStatus(pr, context.now, context.unavailable);
    const prUrl = safeWebUrl(pr.url);
    const repository = prUrl ? new URL(prUrl).pathname.split('/').slice(1, 3).join('/') : '';
    const label = repository ? `${repository}#${pr.number}` : `#${pr.number}`;
    const description = `${label} · ${pr.title} · ${status.label}`;
    const content = (
      <>
        <PrIcon tone={status.tone} stale={status.stale} />
        <span className="thread-pr-description">
          <strong>{label}</strong>
          <span>{pr.title}</span>
          <small>{status.label}</small>
        </span>
      </>
    );
    if (!prUrl) {
      return (
        <div
          key={pr.url}
          className={`thread-pr-link ${status.tone}`}
          title={description}
          aria-label={description}
        >
          {content}
        </div>
      );
    }
    return (
      <a
        key={pr.url}
        href={prUrl}
        rel="noopener noreferrer"
        className={`thread-pr-link ${status.tone}`}
        title={description}
        aria-label={description}
        onClick={(event) => {
          event.preventDefault();
          popover.current?.hidePopover();
          void openWebUrl(prUrl).catch(context.fail);
        }}
      >
        {content}
      </a>
    );
  };
  return (
    <div
      className="thread-prs"
      role="group"
      aria-label="Attached pull requests"
      onContextMenu={(event) => event.stopPropagation()}
    >
      <button
        type="button"
        className="thread-pr-more"
        popoverTarget={id}
        aria-expanded={expanded}
        aria-label={trigger}
        title={trigger}
        onClick={(event) => {
          const rect = event.currentTarget.getBoundingClientRect();
          const element = popover.current!;
          const below = rect.bottom < window.innerHeight / 2;
          element.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 328))}px`;
          element.style.top = below ? `${rect.bottom + 6}px` : 'auto';
          element.style.bottom = below ? 'auto' : `${window.innerHeight - rect.top + 6}px`;
        }}
      >
        <PrIcon tone={tone} count={prs.length} stale={stale} />
      </button>
      <div
        id={id}
        ref={popover}
        popover="auto"
        onToggle={(event) => setExpanded(event.newState === 'open')}
        className="thread-pr-popover"
        role="dialog"
        aria-label="Attached pull requests"
      >
        <header>{summary}</header>
        {prs.map(link)}
      </div>
    </div>
  );
}

export function PrIcon({
  tone,
  count = 1,
  stale = false,
}: {
  tone: string;
  count?: number;
  stale?: boolean;
}) {
  return (
    <span className={`thread-pr-icon ${tone}${stale ? ' stale' : ''}`}>
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true" fill="currentColor">
        {/* The GitHub mark: the `mark-github` Octicon (https://github.com/primer/octicons), */}
        {/* as Bootstrap Icons' `github` (https://github.com/twbs/icons) writes its path. */}
        {/* SPDX-SnippetBegin */}
        {/* SPDX-SnippetCopyrightText: GitHub Inc. */}
        {/* SPDX-SnippetCopyrightText: Copyright (c) 2019-2024 The Bootstrap Authors */}
        {/* SPDX-License-Identifier: MIT */}
        <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.65 7.65 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z" />
        {/* SPDX-SnippetEnd */}
      </svg>
      <span className="thread-pr-dot" aria-hidden="true" />
      {count > 1 && (
        <span className="thread-pr-count" aria-hidden="true">
          {count > 99 ? '99+' : count}
        </span>
      )}
    </span>
  );
}

/**
 * The PR's tone from its last observation, and whether that observation is
 * stale: unavailable, failed or more than 2 minutes old. A stale PR keeps its
 * tone; `stale` marks it.
 */
export function pullRequestStatus(
  pr: PullRequest,
  now: number,
  unavailable = false,
): { tone: string; label: string; stale: boolean } {
  if (pr.state === 'MERGED') return { tone: 'merged', label: 'Merged', stale: false };
  const observed = observedStatus(pr);
  if (
    unavailable ||
    pr.error ||
    !Number.isFinite(Date.parse(pr.lastCheckedAt)) ||
    now - Date.parse(pr.lastCheckedAt) > 120_000
  )
    return {
      tone: observed.tone,
      label: `Last seen: ${observed.label} · Stale · last observation unavailable or more than 2 minutes old`,
      stale: true,
    };
  return { ...observed, stale: false };
}

function observedStatus(pr: PullRequest): { tone: string; label: string } {
  if (pr.state === 'CLOSED') return { tone: 'closed', label: 'Closed without merging' };
  if (pr.state !== 'OPEN') return { tone: 'unknown', label: 'Status unknown' };
  if (pr.isDraft) return { tone: 'unknown', label: `Draft · checks ${pr.checks}` };
  if (pr.checks === 'failed') return { tone: 'failed', label: 'Checks failed' };
  if (pr.checks === 'passed') return { tone: 'passed', label: 'Checks passed' };
  if (pr.checks === 'pending') return { tone: 'pending', label: 'Checks pending' };
  if (pr.checks === 'cancelled') return { tone: 'unknown', label: 'Checks cancelled' };
  return { tone: 'unknown', label: 'No check results' };
}
