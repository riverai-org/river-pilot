import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { workflow } from './api';
import { DestinationHeader } from './DestinationHeader';
import { pullRequestSummary } from './destinations';
import { formatGap } from './HostChip';
import { shouldIgnoreLinkClick } from './linkActions';
import { openWebUrl, safeWebUrl } from './openLink';
import { PR_GROUPS, prGroup, prSegments, type PrGroup } from './prGroups';
import { followPrIndex, type PrIndex } from './prIndex';
import { gatingChecks, prMergeTokens } from './prMergeTokens';
import { PrMergeState } from './PrMergeState';
import { CopyValue, refreshDetailsNow } from './ThreadHeader';
import { PrIcon, pullRequestStatus } from './ThreadPullRequests';
import { Timestamp } from './Timestamp';
import type { PullRequest } from './types';

/** Rows drawn before "Show more", and how many each press adds. */
export const PR_PAGE = 100;

const keyOf = (pr: PullRequest) => `${pr.threadId} ${pr.url}`;

/** The dot a check's result is drawn with. */
const checkDots: Record<NonNullable<PullRequest['checkDetails']>[number]['state'], string> = {
  passed: 'connected',
  failed: 'failed',
  pending: 'waiting',
  skipped: 'idle',
  cancelled: 'idle',
};

function checksSummary(pr: PullRequest): string {
  const details = pr.checkDetails ?? [];
  const gating = gatingChecks(pr);
  if (gating.some((check) => check.state === 'failed')) return 'failed';
  if (gating.some((check) => check.state === 'pending')) return 'pending';
  if (
    pr.checks === 'passed' &&
    details.some(
      (check) =>
        check.required === false && (check.state === 'failed' || check.state === 'pending'),
    )
  )
    return 'required passed';
  return pr.checks;
}

/**
 * The Pull requests destination: every thread's pull requests, the open ones
 * grouped by what happens next, with the selected one's details beside them.
 */
export function PullRequestsPage({
  openThread,
  fail,
}: {
  openThread(id: string): void;
  fail(error: unknown): void;
}) {
  const [now, setNow] = useState(() => Date.now());
  const [index, setIndex] = useState<PrIndex>();
  const [unavailable, setUnavailable] = useState(false);
  const [segment, setSegment] = useState('OPEN');
  const [chosen, setChosen] = useState<string>();
  const [limit, setLimit] = useState(PR_PAGE);
  const [busy, setBusy] = useState<string>();
  const list = useRef<HTMLDivElement>(null);
  useEffect(
    () =>
      followPrIndex(
        (value) => {
          setIndex(value);
          setUnavailable(false);
        },
        (error) => {
          setUnavailable(true);
          fail(error);
        },
        true,
      ),
    [fail],
  );
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);

  const segments = useMemo(() => prSegments(index?.prs ?? []), [index]);
  const shownSegment = segments.some(({ state }) => state === segment) ? segment : 'OPEN';
  /** The segment's pull requests in the order they are listed, with the group each open one is in. */
  const rows = useMemo(() => {
    const prs = (index?.prs ?? []).filter((pr) => pr.state === shownSegment);
    if (shownSegment !== 'OPEN') return prs.map((pr) => ({ pr, group: undefined }));
    const grouped = prs.map((pr) => ({ pr, group: prGroup(pr) }));
    return PR_GROUPS.flatMap(({ id }) => grouped.filter((row) => row.group === id));
  }, [index, shownSegment]);
  const titles = useMemo(
    () => new Map((index?.threads ?? []).map((thread) => [thread.id, thread.title])),
    [index],
  );
  const shown = rows.slice(0, limit);
  const selected = shown.find(({ pr }) => keyOf(pr) === chosen)?.pr ?? shown[0]?.pr;
  const threadTitle = (pr: PullRequest) => titles.get(pr.threadId) ?? 'Unknown thread';

  async function run(operation: string, work: () => Promise<unknown>) {
    setBusy(operation);
    try {
      await work();
    } catch (error) {
      fail(error);
    } finally {
      setBusy(undefined);
    }
  }
  const refresh = () =>
    run('refresh', async () => {
      for (const owner of new Set((index?.prs ?? []).map((pr) => pr.threadId)))
        await workflow(owner, 'refresh_prs', {});
    });
  const detach = (pr: PullRequest) =>
    run('detach', async () => {
      await workflow(pr.threadId, 'detach_pr', { url: pr.url });
      refreshDetailsNow(pr.threadId);
    });

  const open = (url: string) => void openWebUrl(url).catch(fail);

  function key(event: KeyboardEvent<HTMLDivElement>) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const at = shown.findIndex(({ pr }) => pr === selected);
    if (at < 0) return;
    if (event.key === 'Enter') {
      if (event.target instanceof Element && event.target.closest('a, button')) return;
      event.preventDefault();
      openThread(shown[at].pr.threadId);
      return;
    }
    const next = { ArrowDown: at + 1, ArrowUp: at - 1, Home: 0, End: shown.length - 1 }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const target = shown[Math.max(0, Math.min(shown.length - 1, next))].pr;
    setChosen(keyOf(target));
    [...(list.current?.querySelectorAll<HTMLElement>('[data-pr]') ?? [])]
      .find((row) => row.dataset.pr === keyOf(target))
      ?.focus();
  }

  const row = ({ pr, group }: (typeof shown)[number]) => {
    const status = pullRequestStatus(pr, now);
    const tokens = pr.state === 'OPEN' ? prMergeTokens(pr) : [];
    const checked = Date.parse(pr.lastCheckedAt);
    const prUrl = safeWebUrl(pr.url);
    const title = threadTitle(pr);
    return (
      <div
        key={keyOf(pr)}
        className="prs-row"
        role="option"
        data-pr={keyOf(pr)}
        data-group={group}
        aria-selected={pr === selected}
        tabIndex={pr === selected ? 0 : -1}
        onClick={() => setChosen(keyOf(pr))}
        onFocus={(event) => {
          if (event.target === event.currentTarget) setChosen(keyOf(pr));
        }}
        onDoubleClick={() => openThread(pr.threadId)}
      >
        <PrIcon tone={status.tone} stale={status.stale} />
        {prUrl ? (
          <a
            className="prs-number prs-number-link"
            href={prUrl}
            rel="noopener noreferrer"
            tabIndex={pr === selected ? 0 : -1}
            title={`Open PR #${pr.number} on GitHub (${prUrl})`}
            aria-label={`Open PR #${pr.number} on GitHub`}
            onMouseDown={(event) => {
              if (pr !== selected) event.preventDefault();
            }}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              if (event.detail > 1) return;
              open(prUrl);
            }}
            onDoubleClick={(event) => event.stopPropagation()}
          >
            #{pr.number}
          </a>
        ) : (
          <span className="prs-number">#{pr.number}</span>
        )}
        <span className="prs-title" title={pr.title}>
          {pr.title}
        </span>
        {Number.isFinite(checked) && (
          <span className="prs-checked">checked {formatGap(now - checked)} ago</span>
        )}
        <span className="prs-thread" title={title}>
          {title}
        </span>
        <span className="prs-state">
          {tokens.length ? tokens.map((token) => token.label).join(' · ') : status.label}
        </span>
      </div>
    );
  };
  const groups: { id: PrGroup | undefined; name: string }[] =
    shownSegment === 'OPEN' ? PR_GROUPS : [{ id: undefined, name: '' }];

  return (
    <div className="prs-page">
      <div className="prs-head">
        <DestinationHeader name="Pull requests" counts={index && pullRequestSummary(index.prs)} />
        {segments.length > 1 && (
          <div className="segmented" role="group" aria-label="State">
            {segments.map(({ state, name }) => (
              <button
                key={state}
                type="button"
                className={state === shownSegment ? 'active' : undefined}
                aria-pressed={state === shownSegment}
                onClick={() => {
                  setSegment(state);
                  setLimit(PR_PAGE);
                }}
              >
                {name}
              </button>
            ))}
          </div>
        )}
        <button
          type="button"
          disabled={!!busy || !index}
          onClick={() => {
            void refresh();
          }}
        >
          {busy === 'refresh' ? 'Refreshing…' : 'Refresh'}
        </button>
      </div>
      <div className="prs-columns">
        <div
          ref={list}
          className="prs-list"
          role="listbox"
          aria-label="Pull requests"
          onKeyDown={key}
        >
          {!index && (
            <p className="muted" role="status">
              {unavailable ? 'Pull requests are unavailable.' : 'Loading pull requests…'}
            </p>
          )}
          {index && !rows.length && (
            <p className="muted">
              {index.prs.length ? 'No open pull requests.' : 'No pull requests attached yet.'}
            </p>
          )}
          {groups.map(({ id, name }) => {
            const members = shown.filter((each) => each.group === id);
            if (!members.length) return null;
            return (
              <div key={name} className="prs-group" role="group" aria-label={name || undefined}>
                {name && (
                  <h2>
                    {name}
                    <span>{rows.filter((each) => each.group === id).length}</span>
                  </h2>
                )}
                {members.map(row)}
              </div>
            );
          })}
          {rows.length > shown.length && (
            <button type="button" className="prs-more" onClick={() => setLimit(limit + PR_PAGE)}>
              Show {Math.min(PR_PAGE, rows.length - shown.length)} more
            </button>
          )}
        </div>
        {selected && (
          <PullRequestDetail
            pr={selected}
            now={now}
            thread={threadTitle(selected)}
            via={
              selected.via && selected.via !== selected.threadId
                ? {
                    id: selected.via,
                    title: titles.get(selected.via) ?? selected.via,
                    known: titles.has(selected.via),
                  }
                : undefined
            }
            detaching={busy === 'detach'}
            busy={!!busy}
            openThread={openThread}
            detach={detach}
            fail={fail}
          />
        )}
      </div>
    </div>
  );
}

function PullRequestDetail({
  pr,
  now,
  thread,
  via,
  busy,
  detaching,
  openThread,
  detach,
  fail,
}: {
  pr: PullRequest;
  now: number;
  thread: string;
  via?: { id: string; title: string; known: boolean };
  busy: boolean;
  detaching: boolean;
  openThread(id: string): void;
  detach(pr: PullRequest): Promise<void>;
  fail(error: unknown): void;
}) {
  const status = pullRequestStatus(pr, now);
  const prUrl = safeWebUrl(pr.url);
  const open = (url: string) => void openWebUrl(url).catch(fail);
  /** The thread that owns the PR: its name above, or Open thread below. */
  const openOwner = () => {
    openThread(pr.threadId);
  };
  const checks = pr.checkDetails ?? [];
  const summary = checksSummary(pr);
  return (
    <aside className="prs-detail" aria-label="Pull request" data-pr={keyOf(pr)}>
      <header>
        <PrIcon tone={status.tone} stale={status.stale} />
        <h2>
          {prUrl ? (
            <a
              className="prs-header-link"
              href={prUrl}
              draggable={false}
              rel="noopener noreferrer"
              title={`Open PR #${pr.number} on GitHub (${prUrl})`}
              onClick={(event) => {
                event.preventDefault();
                if (shouldIgnoreLinkClick(event.nativeEvent)) return;
                open(prUrl);
              }}
            >
              <span className="prs-number">#{pr.number}</span> {pr.title}
            </a>
          ) : (
            <>
              <span className="prs-number">#{pr.number}</span> {pr.title}
            </>
          )}
        </h2>
      </header>
      <dl>
        <dt>Thread</dt>
        <dd>
          <button type="button" className="prs-link" title={thread} onClick={openOwner}>
            {thread}
          </button>
          {via &&
            (via.known ? (
              <>
                <span className="muted"> · via </span>
                <button
                  type="button"
                  className="prs-link"
                  title={via.title}
                  onClick={() => openThread(via.id)}
                >
                  {via.title}
                </button>
              </>
            ) : (
              <span className="muted"> · via {via.title}</span>
            ))}
        </dd>
        <dt>Branch</dt>
        <dd className="prs-branch">
          <CopyValue label="PR branch" value={pr.headRefName} fail={fail} /> → {pr.baseRefName}
        </dd>
        <dt>State</dt>
        <dd>
          {pr.state === 'OPEN' && prMergeTokens(pr).length ? (
            <PrMergeState pr={pr} fail={fail} />
          ) : (
            status.label
          )}
        </dd>
        <dt>Checked</dt>
        <dd>
          <Timestamp at={pr.lastCheckedAt} />
          {status.stale && ' · Stale'}
        </dd>
      </dl>
      <section className="prs-checks" aria-label="Checks">
        <h3>
          Checks
          {summary && <span>{summary}</span>}
        </h3>
        {checks.length ? (
          <ul>
            {checks.map((check, at) => {
              const checkUrl = safeWebUrl(check.link);
              const requirementTitle =
                typeof check.required === 'boolean'
                  ? check.required
                    ? 'Required check'
                    : 'Optional check'
                  : undefined;
              return (
                <li key={`${check.name}:${at}`} data-check={check.state}>
                  <span className={`status-dot ${checkDots[check.state]}`} aria-hidden="true" />
                  {checkUrl ? (
                    <a
                      className="prs-link"
                      href={checkUrl}
                      rel="noopener noreferrer"
                      title={`${check.name}\n${checkUrl}`}
                      onClick={(event) => {
                        event.preventDefault();
                        open(checkUrl);
                      }}
                    >
                      {check.name}
                    </a>
                  ) : (
                    <span title={check.name}>{check.name}</span>
                  )}
                  <span className="prs-check-result" title={requirementTitle}>
                    {check.state}
                  </span>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="muted">No checks are listed by name.</p>
        )}
      </section>
      <div className="prs-actions">
        <button
          type="button"
          disabled={!prUrl}
          title={prUrl}
          onClick={() => {
            if (prUrl) open(prUrl);
          }}
        >
          Open on GitHub
        </button>
        <CopyValue label="PR URL" value={pr.url} fail={fail}>
          Copy URL
        </CopyValue>
        <button type="button" onClick={openOwner}>
          Open thread
        </button>
        <button
          type="button"
          disabled={busy}
          aria-label={`Detach PR #${pr.number}`}
          title="Remove this attachment from River Pilot. The GitHub PR is unchanged."
          onClick={() => {
            void detach(pr);
          }}
        >
          {detaching ? 'Detaching…' : 'Detach'}
        </button>
      </div>
    </aside>
  );
}
