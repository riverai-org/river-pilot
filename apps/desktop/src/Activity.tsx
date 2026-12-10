import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { copyText } from './clipboard';
import { DestinationHeader } from './DestinationHeader';
import { historySummary } from './destinations';
import { openWebUrl, safeWebUrl } from './openLink';
import { workflow } from './api';
import { watchRows } from './rows';
import { Timestamp } from './Timestamp';
import {
  matchingEntries,
  plannedGroups,
  workBounds,
  workDays,
  workEntries,
  workKinds,
  workWarpGroups,
  type WorkDay,
  type WorkKind,
  type WorkThreadGroup,
  workRange,
  workRanges,
  workSummary,
  type WorkReport,
} from './workLog';

const kindNames: Record<WorkKind, { one: string; all: string }> = {
  feature: { one: 'Feature', all: 'Features' },
  bug: { one: 'Bug', all: 'Bugs' },
  investigation: { one: 'Investigation', all: 'Looked into' },
  triage: { one: 'Triage', all: 'Triage' },
  benchmark: { one: 'Benchmark', all: 'Benchmarks' },
  cleanup: { one: 'Cleanup', all: 'Cleanup' },
  'merged PR': { one: 'Merged', all: 'Merges' },
};

/** Opens the thread a result is by: under its day, or heading its thread's results. */
function openOwner(select: (id: string) => void, id: string) {
  select(id);
}

function dayHeading(day: WorkDay) {
  const date = new Date(`${day.date}T00:00:00`);
  const near = day.relative === 'today' ? 'Today' : day.relative && 'Yesterday';
  const dated = date.toLocaleDateString(undefined, {
    day: 'numeric',
    month: 'long',
    ...(date.getFullYear() === new Date().getFullYear() ? {} : { year: 'numeric' }),
  });
  const weekday = date.toLocaleDateString(undefined, { weekday: 'long' });
  return near ? [near, `${weekday} ${dated}`] : [weekday, dated];
}

export function Activity({
  select,
  threadId,
  edit,
  dates,
  setDates,
  page = false,
}: {
  select(id: string): void;
  /** Shown as the History destination: every thread's work under the page's own header. */
  page?: boolean;
  dates: { from: string; to: string };
  setDates(dates: { from: string; to: string }): void;
  threadId?: string;
  edit?(id: string): void;
}) {
  const [allThreads, setAllThreads] = useState(false);
  const filterThreadId = allThreads ? undefined : threadId;
  const [custom, setCustom] = useState(false);
  const preset = custom
    ? 'custom'
    : (workRanges.find(([range]) => {
        const value = workRange(range);
        return value.from === dates.from && value.to === dates.to;
      })?.[0] ?? 'custom');
  const [report, setReport] = useState<WorkReport>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(true);
  const [copied, setCopied] = useState(false);
  const [query, setQuery] = useState('');
  const [kind, setKind] = useState<WorkKind>();
  useEffect(() => {
    let active = true;
    let request = 0;
    const load = async (refresh = false) => {
      if (!refresh) {
        setReport(undefined);
        setCopied(false);
      }
      const version = ++request;
      setBusy(true);
      setError('');
      try {
        const next = await workflow<WorkReport>('', 'activity', workBounds(dates.from, dates.to));
        if (active && request === version) setReport(next);
      } catch (error) {
        if (active && request === version) {
          setReport(undefined);
          setError(String(error));
        }
      } finally {
        if (active && request === version) setBusy(false);
      }
    };
    void load();
    const stop = watchRows(['milestones', 'milestone_revisions', 'prs'], undefined, () =>
      load(true),
    );
    return () => {
      active = false;
      stop();
    };
  }, [dates.from, dates.to]);
  const entries = useMemo(
    () => (report ? workEntries(report, filterThreadId) : []),
    [report, filterThreadId],
  );
  // The preview and the clipboard read this one string.
  const summary = useMemo(
    () => (report ? workSummary(report, filterThreadId) : ''),
    [report, filterThreadId],
  );
  const kinds = workKinds(entries);
  const shownKind = kind && kinds.includes(kind) ? kind : undefined;
  const shown = report ? matchingEntries(report, entries, { query, kind: shownKind }) : [];
  const days = workDays(shown);
  const planned = report ? plannedGroups(report, filterThreadId) : [];
  const count = entries.length;
  const plannedCount = planned.reduce((sum, group) => sum + group.entries.length, 0);
  const threads = new Map(report?.threads.map((thread) => [thread.id, thread]));
  const warps = new Map(report?.warps.map((warp) => [warp.id, warp.name]));
  return (
    <section className="work-log" aria-label="Work log">
      {page && (
        <DestinationHeader name="History" counts={report && historySummary(count, plannedCount)} />
      )}
      <header className="work-log-heading">
        {!page && <h1>{threadId ? 'Work log' : 'All work'}</h1>}
        {report && !page && (
          <span className="work-counts">
            {shown.length === count ? count : `${shown.length} of ${count}`} results ·{' '}
            {plannedCount} planned
          </span>
        )}
        <div className="range-presets" aria-label="Work log range">
          {workRanges.map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={preset === value}
              onClick={() => {
                setCustom(false);
                setDates(workRange(value));
              }}
            >
              {label}
            </button>
          ))}
          <button
            type="button"
            aria-pressed={preset === 'custom'}
            onClick={() => {
              setCustom(true);
            }}
          >
            Custom
          </button>
        </div>
        <button
          type="button"
          disabled={!report}
          onClick={() => {
            if (report)
              void copyText(summary)
                .then(() => setCopied(true))
                .catch((error) => setError(String(error)));
          }}
        >
          {copied ? 'Copied' : 'Copy for summary'}
        </button>
      </header>
      {preset === 'custom' ? (
        <div className="work-dates">
          <label>
            From
            <input
              type="date"
              aria-label="Work log from"
              value={dates.from}
              onChange={(e) => setDates({ ...dates, from: e.target.value })}
            />
          </label>
          <label>
            Through
            <input
              type="date"
              aria-label="Work log through"
              value={dates.to}
              onChange={(e) => setDates({ ...dates, to: e.target.value })}
            />
          </label>
        </div>
      ) : (
        <p className="work-range-label">
          {new Date(`${dates.from}T00:00:00`).toLocaleDateString(undefined, {
            month: 'short',
            day: 'numeric',
          })}{' '}
          –{' '}
          {new Date(`${dates.to}T00:00:00`).toLocaleDateString(undefined, {
            month: 'short',
            day: 'numeric',
            year: 'numeric',
          })}
        </p>
      )}
      {error && <p role="alert">{error}</p>}
      {busy && !report ? (
        <p className="muted" role="status">
          Loading work log…
        </p>
      ) : (
        report && (
          <div className="work-columns">
            <div className="work-results">
              <div className="work-filters">
                <input
                  type="search"
                  aria-label="Search results"
                  placeholder="Search results and threads"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                {kinds.length > 1 && (
                  <div className="segmented" role="group" aria-label="Kind of result">
                    <button
                      type="button"
                      className={shownKind ? '' : 'active'}
                      aria-pressed={!shownKind}
                      onClick={() => {
                        setKind(undefined);
                      }}
                    >
                      All
                    </button>
                    {kinds.map((value) => (
                      <button
                        key={value}
                        type="button"
                        className={shownKind === value ? 'active' : ''}
                        aria-pressed={shownKind === value}
                        onClick={() => {
                          setKind(value);
                        }}
                      >
                        {kindNames[value].all}
                      </button>
                    ))}
                  </div>
                )}
                <label className="checkbox work-all-threads">
                  <input
                    type="checkbox"
                    checked={allThreads || !threadId}
                    disabled={!threadId}
                    onChange={(event) => {
                      setAllThreads(event.target.checked);
                      setCopied(false);
                    }}
                  />
                  All threads
                </label>
              </div>
              {!count ? (
                <p className="work-empty">
                  No completed work recorded in this range. Results and linked PR merges appear
                  here, not plan revisions or tool runs.
                </p>
              ) : (
                !shown.length && <p className="work-empty">No results match.</p>
              )}
              {days.map((day) => {
                const [name, date] = dayHeading(day);
                return (
                  <section className="work-day" key={day.date}>
                    <h2>
                      {name} <span>{date}</span>
                    </h2>
                    <div className="work-day-entries">
                      {day.entries.map((entry) => {
                        const owner = threads.get(entry.threadId);
                        const warp = owner?.warp && warps.get(owner.warp);
                        const prUrl = entry.pr ? safeWebUrl(entry.pr.url) : undefined;
                        return (
                          <details className="work-entry" key={entry.id}>
                            <summary>
                              <Timestamp at={entry.at} format="time" />
                              <span className="work-kind" data-kind={entry.kind}>
                                {kindNames[entry.kind].one}
                              </span>
                              <span className="work-entry-title">
                                {entry.title}
                                {entry.currentState && entry.currentState !== 'completed' && (
                                  <small>Now {entry.currentState}</small>
                                )}
                                {!filterThreadId && (
                                  <span className="work-entry-owner">
                                    <button
                                      type="button"
                                      className="work-owner"
                                      onClick={(event) => {
                                        event.preventDefault();
                                        event.stopPropagation();
                                        openOwner(select, entry.threadId);
                                      }}
                                    >
                                      {owner?.title ?? entry.threadId}
                                    </button>
                                    {warp && <span>{warp}</span>}
                                  </span>
                                )}
                              </span>
                              {entry.pr &&
                                (prUrl ? (
                                  <a
                                    className="work-pr"
                                    href={prUrl}
                                    rel="noopener noreferrer"
                                    title={`Open PR #${entry.pr.number} on GitHub (${prUrl})`}
                                    onClick={(event) => {
                                      event.preventDefault();
                                      event.stopPropagation();
                                      void openWebUrl(prUrl).catch((error) =>
                                        setError(String(error)),
                                      );
                                    }}
                                  >
                                    #{entry.pr.number} merged
                                  </a>
                                ) : (
                                  <span className="work-pr">#{entry.pr.number} merged</span>
                                ))}
                            </summary>
                            <div className="work-evidence">
                              <ul>
                                {entry.evidence.map((evidence) => {
                                  const evidenceUrl = safeWebUrl(evidence);
                                  return (
                                    <li key={evidence}>
                                      {evidenceUrl ? (
                                        <a
                                          className="work-evidence-link"
                                          href={evidenceUrl}
                                          rel="noopener noreferrer"
                                          title={evidenceUrl}
                                          onClick={(event) => {
                                            event.preventDefault();
                                            void openWebUrl(evidenceUrl).catch((error) =>
                                              setError(String(error)),
                                            );
                                          }}
                                        >
                                          {evidence}
                                        </a>
                                      ) : (
                                        evidence
                                      )}
                                    </li>
                                  );
                                })}
                              </ul>
                              {edit &&
                                entry.threadId === threadId &&
                                entry.kind !== 'merged PR' && (
                                  <button
                                    type="button"
                                    onClick={() => {
                                      edit(entry.id);
                                    }}
                                  >
                                    Edit result
                                  </button>
                                )}
                            </div>
                          </details>
                        );
                      })}
                    </div>
                  </section>
                );
              })}
            </div>
            <aside className="work-aside">
              <details className="work-planned" open={!threadId}>
                <summary>Up next · {plannedCount}</summary>
                <p className="muted">Current plans, not limited to the selected dates.</p>
                {planned.length ? (
                  <WorkSections
                    report={report}
                    groups={planned}
                    grouped={!filterThreadId}
                    select={select}
                  >
                    {(entries) =>
                      entries.map((result) => (
                        <div key={result.id} className="planned-result">
                          <span className="work-kind">{kindNames[result.kind].one}</span>
                          <strong>{result.title}</strong>
                        </div>
                      ))
                    }
                  </WorkSections>
                ) : (
                  <p className="work-empty">No planned results recorded.</p>
                )}
              </details>
              <section className="work-preview" aria-label="Summary preview">
                <h2>
                  What Copy for summary copies <span>Markdown</span>
                </h2>
                <pre>{summary}</pre>
              </section>
              <p className="work-coverage">{report.coverage}</p>
            </aside>
          </div>
        )
      )}
    </section>
  );
}

function WorkSections<T>({
  report,
  groups,
  grouped,
  select,
  children,
}: {
  report: WorkReport;
  groups: WorkThreadGroup<T>[];
  grouped: boolean;
  select(id: string): void;
  children(entries: T[]): ReactNode;
}) {
  return workWarpGroups(report, groups).map((warp) => (
    <section className="work-warp" key={warp.id ?? 'unwarped'}>
      {grouped && <h3 className="work-warp-heading">{warp.title}</h3>}
      {warp.threads.map((group) => (
        <section className="work-group" key={group.id}>
          <button type="button" className="work-owner" onClick={() => openOwner(select, group.id)}>
            {group.thread?.title ?? group.id}
          </button>
          {children(group.entries)}
        </section>
      ))}
    </section>
  ));
}
