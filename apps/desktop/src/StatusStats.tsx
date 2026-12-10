import { memo, useEffect, useId, useRef, useState } from 'react';
import { useEscape } from './hooks';
import { openWebUrl, safeWebUrl } from './openLink';
import { PrIcon, pullRequestStatus } from './ThreadPullRequests';
import { ThreadChip } from './ThreadChip';
import { ThreadReference } from './ThreadReference';
import { Truncated } from './Truncated';
import type { StatusStats as Stats } from './types';

export const StatusStats = memo(function StatusStats({
  stats,
  openThread,
  fail,
}: {
  /** Absent until the first status page: every value is blank, in the same row. */
  stats?: Stats;
  openThread(id: string): void;
  fail(error: unknown): void;
}) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);
  const metrics = [
    { id: 'prs-open', label: 'Open PRs', short: 'Open', value: stats?.prs.open },
    { id: 'prs-green', label: 'Green PRs', short: 'Green', value: stats?.prs.green },
    { id: 'waiting', label: 'Waiting', short: 'Waiting', value: stats?.threads.waiting },
    { id: 'running', label: 'Running', short: 'Running', value: stats?.threads.running },
  ] as const;
  return (
    <div className="status-stats" role="group" aria-label="Status totals">
      {metrics.map(({ id, label, short, value }) => (
        <StatDropdown
          key={id}
          stat={id}
          label={label}
          short={short}
          value={value}
          note={id.startsWith('prs-') && stats?.prs.rateLimited ? 'GitHub rate-limited' : undefined}
          details={stats?.details}
          now={now}
          openThread={openThread}
          fail={fail}
        />
      ))}
      <span
        className="status-stat-trigger"
        data-stat="idle"
        role="status"
        aria-label={stats ? `${stats.threads.idle} Idle` : 'Idle'}
      >
        <span className="status-dot idle" aria-hidden="true" />
        <span className="status-stat-value">{stats?.threads.idle}</span>
        <span className="status-stat-label">Idle</span>
      </span>
    </div>
  );
});

function StatDropdown({
  stat,
  label,
  short,
  value,
  note,
  details,
  now,
  openThread,
  fail,
}: {
  stat: 'prs-open' | 'prs-green' | 'waiting' | 'running';
  label: string;
  short: string;
  /** Absent until the first status page. */
  value?: number;
  /** Shown on hover, so the strip's layout never changes for it. */
  note?: string;
  details?: Stats['details'];
  now: number;
  openThread(id: string): void;
  fail(error: unknown): void;
}) {
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const close = () => popover.current?.hidePopover();
  useEscape(expanded, () => {
    close();
    trigger.current?.focus();
  });
  const items = () => [...popover.current!.querySelectorAll<HTMLElement>('a[href], button')];
  const position = () => {
    const rect = trigger.current!.getBoundingClientRect();
    const element = popover.current!;
    const below = rect.bottom < window.innerHeight / 2;
    element.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 368))}px`;
    element.style.top = below ? `${rect.bottom + 4}px` : 'auto';
    element.style.bottom = below ? 'auto' : `${window.innerHeight - rect.top + 4}px`;
  };
  const isPr = stat === 'prs-open' || stat === 'prs-green';
  const prs = isPr ? details?.prs.filter((pr) => stat === 'prs-open' || pr.green) : undefined;
  const threads = !isPr ? details?.[stat] : undefined;
  return (
    <div data-stat={stat}>
      <button
        ref={trigger}
        type="button"
        className="status-stat-trigger"
        popoverTarget={id}
        aria-haspopup="dialog"
        aria-controls={id}
        aria-expanded={expanded}
        aria-label={value === undefined ? label : `${value} ${label}`}
        title={note}
        onClick={(event) => {
          event.preventDefault();
          position();
          if (popover.current!.togglePopover() && event.detail === 0)
            (items()[0] ?? popover.current)!.focus();
        }}
        onKeyDown={(event) => {
          if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
          event.preventDefault();
          position();
          popover.current!.showPopover();
          (items().at(event.key === 'ArrowUp' ? -1 : 0) ?? popover.current)!.focus();
        }}
      >
        {isPr ? (
          <PrIcon tone={stat === 'prs-green' ? 'passed' : 'unknown'} />
        ) : (
          <span className={`status-dot ${stat}`} aria-hidden="true" />
        )}
        <span className="status-stat-value">{value}</span>
        <span className="status-stat-label">{short}</span>
      </button>
      <div
        ref={popover}
        id={id}
        popover="auto"
        tabIndex={-1}
        role="dialog"
        aria-label={label}
        className="thread-pr-popover status-stat-popover"
        onToggle={(event) => setExpanded(event.newState === 'open')}
        onKeyDown={(event) => {
          if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
          const targets = items();
          const current = targets.indexOf(document.activeElement as HTMLElement);
          const index = {
            ArrowDown: current + 1,
            ArrowRight: current + 1,
            ArrowUp: current - 1,
            ArrowLeft: current - 1,
            Home: 0,
            End: targets.length - 1,
          }[event.key];
          if (index === undefined || !targets.length) return;
          event.preventDefault();
          event.stopPropagation();
          targets[(index + targets.length) % targets.length].focus();
        }}
      >
        <header>{label}</header>
        {!details ? (
          <p className="muted">Details unavailable.</p>
        ) : !(isPr ? prs?.length : threads?.length) ? (
          <p className="muted">
            {isPr
              ? stat === 'prs-green'
                ? 'No green pull requests.'
                : 'No open pull requests.'
              : stat === 'waiting'
                ? 'No waiting threads.'
                : 'No running threads.'}
          </p>
        ) : (
          <ul>
            {isPr
              ? prs?.map((pr) => {
                  const status = pullRequestStatus(pr, now);
                  const description = `#${pr.number} · ${pr.title} · ${status.label}`;
                  const prUrl = safeWebUrl(pr.url);
                  const prContent = (
                    <>
                      <PrIcon tone={status.tone} stale={status.stale} />
                      <span className="status-stat-pr-title">
                        <strong>#{pr.number}</strong>
                        <Truncated text={pr.title} />
                        {pr.isDraft && <span>(draft)</span>}
                      </span>
                    </>
                  );
                  return (
                    <li className="status-stat-pr" key={pr.url}>
                      {prUrl ? (
                        <a
                          href={prUrl}
                          rel="noopener noreferrer"
                          className={`thread-pr-link ${status.tone}`}
                          title={description}
                          aria-label={description}
                          onClick={(event) => {
                            event.preventDefault();
                            close();
                            void openWebUrl(prUrl).catch(fail);
                          }}
                        >
                          {prContent}
                        </a>
                      ) : (
                        <div
                          className={`thread-pr-link ${status.tone}`}
                          title={description}
                          aria-label={description}
                        >
                          {prContent}
                        </div>
                      )}
                      <ThreadReference
                        id={pr.owner.id}
                        label={pr.owner.title}
                        presentation={{ label: `@${pr.owner.title}`, title: pr.owner.title }}
                        open={(id) => {
                          close();
                          openThread(id);
                        }}
                      />
                    </li>
                  );
                })
              : threads?.map((thread) => (
                  <li className="status-stat-thread" key={thread.id}>
                    <ThreadChip
                      thread={thread}
                      onClick={() => {
                        close();
                        openThread(thread.id!);
                      }}
                    />
                  </li>
                ))}
          </ul>
        )}
      </div>
    </div>
  );
}
