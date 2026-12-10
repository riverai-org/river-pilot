import { useEffect, useRef, useState } from 'react';
import { workflow } from './api';
import { openWebUrl, safeWebUrl } from './openLink';
import { followPrIndex, type PrIndex } from './prIndex';
import { CopyValue, refreshDetailsNow } from './ThreadHeader';
import { Timestamp } from './Timestamp';
import type { PullRequest, ThreadDetails } from './types';

export function pullRequestVia(pr: PullRequest, threads: { id: string; title: string }[]) {
  if (!pr.via) return '';
  return `via ${threads.find((thread) => thread.id === pr.via)?.title ?? pr.via}`;
}

export function visiblePullRequests(prs: PullRequest[], hideClosed: boolean, threadId?: string) {
  return prs.filter(
    (pr) => (!threadId || pr.threadId === threadId) && (!hideClosed || pr.state === 'OPEN'),
  );
}

export function PullRequests({
  id,
  details,
  threads,
  fail,
}: {
  id: string;
  details?: ThreadDetails;
  threads: { id: string; title: string }[];
  fail(error: unknown): void;
}) {
  const [now, setNow] = useState(() => Date.now());
  const [all, setAll] = useState(false);
  const [index, setIndex] = useState<PrIndex>();
  const [indexError, setIndexError] = useState('');
  const [hideClosed, setHideClosed] = useState(
    localStorage.getItem(`river-pilot-hide-closed-${id}`) !== 'false',
  );
  useEffect(() => {
    if (!all) return;
    return followPrIndex(
      (value) => {
        setIndex(value);
        setIndexError('');
      },
      (error) => setIndexError(String(error)),
      !hideClosed,
    );
  }, [all, hideClosed]);
  const [attaching, setAttaching] = useState(false);
  const attachButton = useRef<HTMLButtonElement>(null);
  const [url, setUrl] = useState('');
  const [loading, setLoading] = useState<{ operation: string; url?: string }>();
  const [candidates, setCandidates] = useState<PullRequest[]>([]);
  useEffect(() => {
    void workflow(id, 'refresh_prs', { automatic: true }).catch(fail);
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, [id, fail]);
  async function act(operation: string, input: { url?: string } = {}, owner = id) {
    setLoading({ operation, url: input.url });
    try {
      if (operation === 'refresh_prs' && all && index) {
        const owners = [...new Set(index.prs.map((pr) => pr.threadId))];
        for (const owner of owners) await workflow(owner, operation, input);
        refreshDetailsNow(id);
        return;
      }
      const value = await workflow(owner, operation, input);
      if (operation !== 'discover_prs') refreshDetailsNow(owner);
      return value;
    } catch (error) {
      fail(error);
    } finally {
      setLoading(undefined);
    }
  }
  async function attach(url: string) {
    if (await act('attach_pr', { url })) {
      setUrl('');
      setCandidates([]);
      setAttaching(false);
      attachButton.current?.focus();
    }
  }
  const visible = visiblePullRequests(
    all ? (index?.prs ?? []) : (details?.prs ?? []),
    hideClosed,
    all ? undefined : id,
  );
  return (
    <div className="document-body pr-list">
      <header className="index-heading">
        <div>
          <h1>PRs</h1>
          <p>
            {all ? 'Pull requests across all threads.' : 'Pull requests attached to this thread.'}
          </p>
        </div>
        <button
          ref={attachButton}
          type="button"
          className="attach-pr-button"
          aria-expanded={attaching}
          onClick={() => {
            setAttaching(!attaching);
          }}
        >
          Attach existing PR…
        </button>
      </header>
      <div className="index-filters">
        <label className="checkbox">
          <input type="checkbox" checked={all} onChange={(event) => setAll(event.target.checked)} />
          All threads
        </label>
        <label className="checkbox">
          <input
            type="checkbox"
            checked={hideClosed}
            onChange={(event) => {
              setHideClosed(event.target.checked);
              localStorage.setItem(`river-pilot-hide-closed-${id}`, String(event.target.checked));
            }}
          />
          Hide closed PRs
        </label>
        <span className="index-counts">
          {visible.length} {visible.length === 1 ? 'pull request' : 'pull requests'}
        </span>
        <button
          type="button"
          disabled={!!loading || (all && !index)}
          onClick={() => {
            void act('refresh_prs');
          }}
        >
          {loading?.operation === 'refresh_prs' ? 'Refreshing PRs…' : 'Refresh PRs'}
        </button>
      </div>
      {all && indexError && <p role="alert">{indexError}</p>}
      {all && !index && !indexError && <p role="status">Loading pull requests…</p>}
      {details?.journal.some((entry) => entry.kind === 'commit') && (
        <details className="recorded-commits">
          <summary>Recent recorded commits</summary>
          {details.journal
            .filter((entry) => entry.kind === 'commit')
            .map((entry) => (
              <div key={entry.id}>
                <CopyValue label="commit SHA" value={String(entry.data.oid)} fail={fail}>
                  {String(entry.data.oid).slice(0, 8)}
                </CopyValue>
                <span>{String(entry.data.subject)}</span>
                <Timestamp at={entry.at} />
              </div>
            ))}
        </details>
      )}
      {attaching && (
        <>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void attach(url);
            }}
          >
            <label>
              Attach existing PR{all && details ? ` to ${details.thread.title}` : ''}
              <input
                autoFocus
                required
                aria-label="PR URL"
                placeholder="https://github.com/owner/repo/pull/123"
                value={url}
                onChange={(e) => setUrl(e.target.value)}
              />
            </label>
            <div className="row">
              <button disabled={!!loading}>
                {loading?.operation === 'attach_pr' ? 'Attaching…' : 'Attach PR'}
              </button>
              <button
                type="button"
                disabled={!!loading}
                onClick={() => {
                  void act('discover_prs').then((value) => {
                    if (value) setCandidates(value as PullRequest[]);
                  });
                }}
              >
                Find branch PRs
              </button>
            </div>
          </form>
          {candidates.map((p) => (
            <button
              key={p.url}
              type="button"
              disabled={!!loading}
              onClick={() => {
                void attach(p.url);
              }}
            >
              Attach #{p.number} · {p.title}
            </button>
          ))}
        </>
      )}
      {!visible.length && (!all || index) && (
        <p className="muted">
          {hideClosed ? 'No open pull requests in this view.' : 'No pull requests attached yet.'}
        </p>
      )}
      {visible.map((p) => {
        const prUrl = safeWebUrl(p.url);
        return (
          <section className="pr-row" key={`${p.threadId} ${p.url}`}>
            {(all || p.via) && (
              <div className="pr-owner">
                {all &&
                  (index?.threads.find((thread) => thread.id === p.threadId)?.title ??
                    'Unknown thread')}
                {all && p.via && ' · '}
                {pullRequestVia(p, all ? (index?.threads ?? threads) : threads)}
              </div>
            )}
            {prUrl ? (
              <a
                className="pr-title"
                href={prUrl}
                rel="noopener noreferrer"
                title={prUrl}
                onClick={(event) => {
                  event.preventDefault();
                  void openWebUrl(prUrl).catch(fail);
                }}
              >
                #{p.number} {p.title} ↗
              </a>
            ) : (
              <span className="pr-title">
                #{p.number} {p.title}
              </span>
            )}
            <div>
              {p.isDraft ? 'Draft · ' : ''}
              {p.state.toLowerCase()} · Checks {p.checks} · {p.reviewDecision || 'No review'} ·{' '}
              {p.mergeQueue?.state === 'queued' ? 'queued to merge' : p.mergeable}
              {p.state === 'OPEN' && p.mergeQueue?.state !== 'queued' && p.autoMerge
                ? ' · auto-merge armed'
                : ''}
            </div>
            <div className="row">
              <CopyValue label="PR URL" value={p.url} fail={fail}>
                Copy URL
              </CopyValue>
              <button
                type="button"
                disabled={!!loading}
                aria-label={`Detach PR #${p.number}`}
                title="Remove this attachment from River Pilot. The GitHub PR is unchanged."
                onClick={() => {
                  void act('detach_pr', { url: p.url }, p.threadId);
                }}
              >
                {loading?.operation === 'detach_pr' && loading.url === p.url
                  ? 'Detaching…'
                  : 'Detach'}
              </button>
            </div>
            <p>
              <CopyValue label="PR branch" value={p.headRefName} fail={fail} /> → {p.baseRefName}
            </p>
            <small>
              Checked <Timestamp at={p.lastCheckedAt} />
              {now - Date.parse(p.lastCheckedAt) > 120_000 ? ' · Stale' : ''}
            </small>
            {p.error && <p role="alert">Refresh failed; showing last observation. {p.error}</p>}
          </section>
        );
      })}
    </div>
  );
}
